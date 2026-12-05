//! The router half of the forwarder over real loopback sockets: what the
//! TCP stations receive and from whom, whose frames reach the vehicle, what
//! happens to a station that stops draining, the dialled endpoints, and that
//! `stop` leaves nothing behind.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use corvus_core::forwarder::*;
use serde_json::Value as Json;

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A short MAVLink 2 frame under `sysid`, with `seq`, like the frozen ones.
fn frame(seq: u8, sysid: u8) -> Vec<u8> {
    vec![0xFD, 3, 0, 0, seq, sysid, 1, 0, 0, 0, 1, 2, 3, 0, 0]
}

fn free_tcp_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn udp_sink() -> UdpSocket {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(150))).unwrap();
    sock
}

fn collector() -> (Arc<Mutex<Vec<String>>>, Logger) {
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = {
        let lines = Arc::clone(&lines);
        Arc::new(move |level: &str, text: &str| lines.lock().unwrap().push(format!("{level}: {text}"))) as Logger
    };
    (lines, sink)
}

fn injector() -> (Arc<Mutex<Vec<String>>>, Inject) {
    let injected: Arc<Mutex<Vec<String>>> = Arc::default();
    let inject = {
        let injected = Arc::clone(&injected);
        Arc::new(move |frame: &[u8]| {
            injected.lock().unwrap().push(to_hex(frame));
            true
        }) as Inject
    };
    (injected, inject)
}

/// Whole frames off a station's socket: waits for the first bytes, then
/// reads until the stream is quiet.
fn read_frames(stream: &mut TcpStream) -> Vec<Vec<u8>> {
    stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let mut pending = Vec::new();
    let mut chunk = [0u8; 16384];
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if !pending.is_empty() && start.elapsed() > Duration::from_secs(3) {
            break;
        }
        if pending.is_empty() && start.elapsed() > Duration::from_secs(2) {
            break;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => pending.extend_from_slice(&chunk[..n]),
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if !pending.is_empty() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let (frames, _) = split_frames(&pending);
    frames.iter().map(|f| f.to_vec()).collect()
}

fn routing_u64(fwd: &Forwarder, key: &str) -> u64 {
    fwd.routing()[key].as_u64().unwrap_or(0)
}

/// Waits until `key` in `routing()` reaches `at_least`.
fn wait_routing(fwd: &Forwarder, key: &str, at_least: u64) {
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        if routing_u64(fwd, key) >= at_least {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("routing.{key} never reached {at_least}: {:?}", fwd.routing());
}

/// Waits until `check` on `routing()` says so.
fn wait_routing_while(fwd: &Forwarder, check: impl Fn(&Json) -> bool) {
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        if check(&fwd.routing()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("routing never got there: {:?}", fwd.routing());
}

fn forwarder(cfg: ForwarderConfig, inject: Option<Inject>, logger: Logger) -> Forwarder {
    let fwd = Forwarder::new(cfg, inject, None, logger);
    assert!(fwd.start());
    fwd
}

fn tcp_address(fwd: &Forwarder) -> (String, u16) {
    let r = fwd.routing();
    (
        r["tcp_listen_host"].as_str().unwrap().to_string(),
        r["tcp_listen_port"].as_u64().unwrap() as u16,
    )
}

#[test]
fn tcp_stations_receive_the_feed_each_other_and_corvus_but_never_own() {
    let sink = udp_sink();
    let sink_port = sink.local_addr().unwrap().port();
    let (injected, inject) = injector();
    let (_lines, logger) = collector();
    let fwd = forwarder(
        ForwarderConfig {
            port: sink_port,
            listen_port: 0,
            tcp_listen_port: free_tcp_port(),
            allow_commands: true,
            ..ForwarderConfig::default()
        },
        Some(inject),
        logger,
    );
    let (host, bound) = tcp_address(&fwd);
    let mut a = TcpStream::connect((host.as_str(), bound)).unwrap();
    let mut b = TcpStream::connect((host.as_str(), bound)).unwrap();
    wait_routing_while(&fwd, |r| r["tcp_peers"].as_array().is_some_and(|p| p.len() == 2));

    // The vehicle's frame reaches the UDP target as it always did, and every
    // TCP station as well.
    let vehicle = frame(1, 1);
    fwd.feed(&vehicle);
    assert_eq!(read_frames(&mut a), vec![vehicle.clone()]);
    assert_eq!(read_frames(&mut b), vec![vehicle.clone()]);
    let mut buf = vec![0u8; 2048];
    let (n, _) = sink.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n], &vehicle[..], "the UDP mirror is unchanged");

    // A station's frame reaches the other stations and, when commanding is
    // allowed, the vehicle: never the station it came from.
    let first = frame(7, 42);
    a.write_all(&first).unwrap();
    assert_eq!(read_frames(&mut b), vec![first.clone()]);
    assert!(read_frames(&mut a).is_empty(), "never back to the source");
    wait_routing(&fwd, "tcp_frames_received", 1);
    assert_eq!(*injected.lock().unwrap(), vec![to_hex(&first)]);

    let second = frame(8, 43);
    b.write_all(&second).unwrap();
    assert_eq!(read_frames(&mut a), vec![second.clone()]);
    assert!(read_frames(&mut b).is_empty());
    assert_eq!(
        *injected.lock().unwrap(),
        vec![to_hex(&first), to_hex(&second)],
        "both stations command the vehicle when allowed"
    );

    // Corvus' own transmission reaches every station, byte identical.
    let own = frame(9, 254);
    fwd.feed_own(&own);
    assert_eq!(read_frames(&mut a), vec![own.clone()]);
    assert_eq!(read_frames(&mut b), vec![own]);
    wait_routing(&fwd, "own_frames_mirrored", 1);

    fwd.stop();
}

#[test]
fn a_tcp_station_does_not_command_the_vehicle_when_commanding_is_off() {
    let (injected, inject) = injector();
    let (lines, logger) = collector();
    let fwd = forwarder(
        ForwarderConfig {
            listen_port: 0,
            tcp_listen_port: free_tcp_port(),
            ..ForwarderConfig::default()
        },
        Some(inject),
        logger,
    );
    let (host, bound) = tcp_address(&fwd);
    let mut station = TcpStream::connect((host.as_str(), bound)).unwrap();
    wait_routing_while(&fwd, |r| r["tcp_peers"].as_array().is_some_and(|p| !p.is_empty()));

    station.write_all(&frame(7, 42)).unwrap();
    assert!(read_frames(&mut station).is_empty(), "nothing comes back to the source");
    assert!(injected.lock().unwrap().is_empty(), "commanding is off");
    wait_routing(&fwd, "tcp_commands_refused", 1);
    let lines = lines.lock().unwrap().clone();
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("warning: refusing to forward commands from 127.0.0.1:")),
        "the refusal says so: {lines:?}"
    );

    fwd.stop();
}

#[test]
fn a_tcp_station_transmitting_as_254_is_never_routed_or_injected() {
    let (injected, inject) = injector();
    let (lines, logger) = collector();
    let fwd = forwarder(
        ForwarderConfig {
            listen_port: 0,
            tcp_listen_port: free_tcp_port(),
            allow_commands: true,
            ..ForwarderConfig::default()
        },
        Some(inject),
        logger,
    );
    let (host, bound) = tcp_address(&fwd);
    let mut a = TcpStream::connect((host.as_str(), bound)).unwrap();
    let mut b = TcpStream::connect((host.as_str(), bound)).unwrap();
    wait_routing_while(&fwd, |r| r["tcp_peers"].as_array().is_some_and(|p| p.len() == 2));

    // Commanding is on, yet a frame under Corvus' own id 254 is neither put
    // on the uplink nor handed to the other station, and the conflict is
    // latched and named once.
    let own = frame(7, 254);
    a.write_all(&own).unwrap();
    wait_routing(&fwd, "tcp_frames_received", 1);
    assert!(read_frames(&mut b).is_empty(), "254 is not routed to the other station");
    assert!(injected.lock().unwrap().is_empty(), "254 is never injected");
    assert_eq!(
        fwd.status()["sysid_conflict"],
        serde_json::json!(true),
        "the conflict latches"
    );
    let conflict_lines = || {
        lines
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("system 254"))
            .count()
    };
    assert_eq!(
        conflict_lines(),
        1,
        "the conflict is named once: {:?}",
        lines.lock().unwrap()
    );

    // The latch is only a latch: the same station's frame under its own id
    // flows again, and a second 254 frame does not log another warning.
    let good = frame(8, 42);
    a.write_all(&good).unwrap();
    assert_eq!(read_frames(&mut b), vec![good.clone()]);
    assert_eq!(*injected.lock().unwrap(), vec![to_hex(&good)]);
    a.write_all(&own).unwrap();
    wait_routing(&fwd, "tcp_frames_received", 3);
    assert_eq!(conflict_lines(), 1, "the latch keeps the warning to one line");
    assert!(read_frames(&mut b).is_empty(), "still not routed");

    fwd.stop();
}

#[test]
fn an_outbound_tcp_endpoint_is_dialled_and_redialled() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    server.set_nonblocking(true).unwrap();
    let (injected, inject) = injector();
    let (lines, logger) = collector();
    let fwd = forwarder(
        ForwarderConfig {
            listen_port: 0,
            endpoints: vec![format!("tcp:127.0.0.1:{port}")],
            allow_commands: true,
            ..ForwarderConfig::default()
        },
        Some(inject),
        logger,
    );

    let accept = || -> Option<TcpStream> {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Ok((stream, _)) = server.accept() {
                return Some(stream);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    };
    let mut station = accept().expect("the endpoint is dialled at start");
    let text = format!("127.0.0.1:{port}");
    wait_routing_while(&fwd, |r| {
        r["tcp_peers"].as_array().is_some_and(|p| p.iter().any(|a| a == &text))
    });
    assert!(
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains(&format!("connected to tcp {text}"))),
        "the dial says so"
    );

    // The routed feed reaches the dialled endpoint, and its own frames go to
    // the vehicle: it is a configured endpoint.
    let vehicle = frame(1, 1);
    fwd.feed(&vehicle);
    assert_eq!(read_frames(&mut station), vec![vehicle]);
    let command = frame(3, 42);
    station.write_all(&command).unwrap();
    wait_routing(&fwd, "tcp_frames_received", 1);
    assert_eq!(*injected.lock().unwrap(), vec![to_hex(&command)]);

    // A closed endpoint is redialled with the bridge's backoff.
    drop(station);
    let mut again = accept().expect("the endpoint is redialled");
    let later = frame(2, 1);
    fwd.feed(&later);
    assert_eq!(read_frames(&mut again), vec![later]);

    fwd.stop();
}

/// The burst has to be bigger than everything the kernel will absorb for a
/// station that never reads: the router's send buffer autotunes up to the
/// host's `tcp_wmem` maximum (4 MiB on this machine, 16 MiB and more on
/// others), and only once that is full does a write block long enough to
/// hit the write timeout that drops the station. The maximum is read, not
/// assumed; where it cannot be read the usual 4 MiB shapes the default.
fn drop_burst_frames(rcv_buf: usize) -> usize {
    const FRAME: usize = 263;
    let mut frames = (4 * 1024 * 1024 + rcv_buf) / FRAME + 4_000;
    if let Ok(text) = std::fs::read_to_string("/proc/sys/net/ipv4/tcp_wmem") {
        if let Some(max) = text.split_whitespace().nth(2).and_then(|v| v.parse::<usize>().ok()) {
            frames = frames.max((max + rcv_buf) / FRAME + 4_000);
        }
    }
    frames
}

#[test]
fn a_station_that_never_drains_costs_the_others_nothing() {
    use socket2::{Domain, Protocol, SockRef, Socket, Type};

    let (_lines, logger) = collector();
    let fwd = forwarder(
        ForwarderConfig {
            listen_port: 0,
            tcp_listen_port: free_tcp_port(),
            ..ForwarderConfig::default()
        },
        None,
        logger,
    );
    let (host, bound) = tcp_address(&fwd);
    let addr = SocketAddr::new(host.parse().unwrap(), bound);
    // The wedged station: a receive buffer too small to matter, never read.
    // An explicit size also turns the kernel's autotuning off on Linux, so it fills.
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    socket.connect(&addr.into()).unwrap();
    let mut wedged = TcpStream::from(socket);
    let mut healthy = TcpStream::connect(addr).unwrap();
    wait_routing_while(&fwd, |r| r["tcp_peers"].as_array().is_some_and(|p| p.len() == 2));
    let rcv = SockRef::from(&wedged);
    let _ = rcv.set_recv_buffer_size(4096);
    let rcv_buf = rcv.recv_buffer_size().unwrap();
    #[cfg(target_os = "linux")]
    assert!(rcv_buf < 64 * 1024, "the wedged buffer stays small ({rcv_buf})");

    // A burst far bigger than one station's queue, paced so the draining
    // station's writer always keeps up. The wedged station reads nothing:
    // the kernel's send buffer autotunes up to 4 MiB, so the burst is larger
    // than that plus the station's receive buffer; the wedged writer's write
    // times out and the router drops it, and the draining station still loses nothing.
    let big = |seq: u8| {
        let mut f = vec![0xFD, 251, 0, 0, seq, 42, 1, 0, 0, 0];
        f.extend(std::iter::repeat_n(7, 251));
        f.extend([0, 0]);
        f
    };
    let drained: Arc<Mutex<Vec<u8>>> = Arc::default();
    let frames_total = drop_burst_frames(rcv_buf);
    let pump = {
        let mut healthy = healthy.try_clone().unwrap();
        let drained = Arc::clone(&drained);
        std::thread::spawn(move || {
            healthy.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
            let mut chunk = [0u8; 16384];
            let start = Instant::now();
            let mut last = Instant::now();
            while start.elapsed() < Duration::from_secs(20 + (frames_total / 5_000) as u64) {
                if last.elapsed() > Duration::from_millis(1500) {
                    break;
                }
                match healthy.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        drained.lock().unwrap().extend_from_slice(&chunk[..n]);
                        last = Instant::now();
                    }
                    Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                    Err(_) => break,
                }
            }
        })
    };
    for seq in 0..frames_total {
        fwd.feed(&big((seq % 256) as u8));
        if seq % 25 == 24 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    // The wedged station is dropped once its write times out: it is no
    // longer a peer, and the socket tells it so.
    let text = wedged.local_addr().unwrap().to_string();
    {
        let end = Instant::now() + Duration::from_secs(12);
        loop {
            let gone = fwd.routing()["tcp_peers"]
                .as_array()
                .is_some_and(|p| !p.iter().any(|a| a == &text));
            if gone {
                break;
            }
            assert!(
                Instant::now() < end,
                "the wedged station was never dropped: {:?}",
                fwd.routing()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    wedged.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let mut buf = [0u8; 8192];
        match wedged.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                assert!(Instant::now() < end, "the dropped socket was never closed");
            }
            Err(_) => break,
        }
    }

    // The draining station lost nothing and the router still routes.
    pump.join().unwrap();
    let bytes = drained.lock().unwrap().clone();
    let (frames, _) = split_frames(&bytes);
    assert_eq!(frames.len(), frames_total, "the draining station loses nothing");
    let still = big(250);
    fwd.feed(&still);
    let mut tail = read_frames(&mut healthy);
    assert_eq!(tail.pop(), Some(still), "the router was never stalled");

    fwd.stop();
}

#[test]
fn stop_releases_the_stations_and_the_router_drops_without_hanging() {
    let (_lines, logger) = collector();
    let fwd = forwarder(
        ForwarderConfig {
            listen_port: 0,
            tcp_listen_port: free_tcp_port(),
            ..ForwarderConfig::default()
        },
        None,
        logger,
    );
    let (host, bound) = tcp_address(&fwd);
    let mut station = TcpStream::connect((host.as_str(), bound)).unwrap();
    wait_routing_while(&fwd, |r| r["tcp_peers"].as_array().is_some_and(|p| !p.is_empty()));
    fwd.feed(&frame(1, 1));
    assert!(!read_frames(&mut station).is_empty());

    let started = Instant::now();
    fwd.stop();
    assert_eq!(fwd.routing()["tcp_running"], false, "the router is off");
    // The station's socket is closed: it sees the end of the stream.
    station.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        let mut buf = [0u8; 16];
        match station.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                assert!(Instant::now() < end, "the socket was never closed");
            }
            Err(_) => break,
        }
    }
    // Dropping runs stop again; idempotent and fast means nothing is left.
    drop(fwd);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "stop and drop took {:?}",
        started.elapsed()
    );
}

#[test]
fn a_busy_tcp_port_falls_back_to_a_free_one_and_says_so() {
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = busy.local_addr().unwrap().port();
    let (_lines, logger) = collector();
    let fwd = forwarder(
        ForwarderConfig {
            listen_port: 0,
            tcp_listen_port: taken,
            ..ForwarderConfig::default()
        },
        None,
        logger,
    );
    let r = fwd.routing();
    assert_eq!(r["tcp_running"], true);
    assert_eq!(r["tcp_listen_port_requested"], u64::from(taken));
    let used = r["tcp_listen_port"].as_u64().unwrap();
    assert_ne!(used, u64::from(taken), "the busy port is not listened on");
    assert_ne!(used, 0, "a free one is");
    assert!(
        r["tcp_notice"].as_str().unwrap().contains("busy"),
        "the fallback is said: {}",
        r["tcp_notice"]
    );
    // The fallback port actually accepts a station.
    let mut station = TcpStream::connect(("127.0.0.1", used as u16)).unwrap();
    wait_routing_while(&fwd, |r| r["tcp_peers"].as_array().is_some_and(|p| !p.is_empty()));
    fwd.feed(&frame(1, 1));
    assert!(!read_frames(&mut station).is_empty());
    fwd.stop();
}

#[test]
fn routing_names_exactly_its_contract() {
    let (_lines, logger) = collector();
    let fwd = Forwarder::new(
        ForwarderConfig {
            listen_port: 0,
            tcp_listen_port: 0,
            ..ForwarderConfig::default()
        },
        None,
        None,
        logger,
    );
    let off = fwd.routing();
    let mut keys: Vec<&str> = off.as_object().unwrap().keys().map(|k| k.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "own_frames_mirrored",
            "tcp_commands_refused",
            "tcp_error",
            "tcp_frames_received",
            "tcp_frames_sent",
            "tcp_listen_host",
            "tcp_listen_port",
            "tcp_listen_port_requested",
            "tcp_notice",
            "tcp_peers",
            "tcp_running",
        ]
    );
    assert_eq!(off["tcp_running"], false, "the router is off by default");
    assert_eq!(off["tcp_listen_host"], "127.0.0.1");
    assert_eq!(off["tcp_listen_port"], 0);
    assert_eq!(off["tcp_listen_port_requested"], 0);
    assert_eq!(off["tcp_peers"], serde_json::json!([]));
    assert_eq!(off["tcp_frames_sent"], 0);
    assert_eq!(off["tcp_frames_received"], 0);
    assert_eq!(off["tcp_commands_refused"], 0);
    assert_eq!(off["own_frames_mirrored"], 0);
    assert_eq!(off["tcp_error"], "");
    assert_eq!(off["tcp_notice"], "");
}
