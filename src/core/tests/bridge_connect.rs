//! How a link finds its vehicle: over a stream whose reads end inside a
//! frame, beside messages this build does not know, and beside a second
//! aircraft on the same port.

use std::io::Write;
use std::net::{TcpListener, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use corvus_core::bridge::{Bridge, BridgeConfig};
use corvus_core::link::plain::defs::Wire;
use corvus_core::link::plain::frame::{encode, Proto};
use corvus_core::link::plain::{Message, Value};
use corvus_core::store::VehicleStateStore;

fn int(v: i64) -> Value {
    Value::Int(i128::from(v))
}

fn frame(system: u8, seq: u8, msg: &Message) -> Vec<u8> {
    encode(Proto::V2, seq, system, 1, msg, None).unwrap()
}

fn heartbeat(system: u8, seq: u8) -> Vec<u8> {
    let msg = Message::named("HEARTBEAT", Wire::V2)
        .unwrap()
        .with("type", int(2))
        .with("autopilot", int(12))
        .with("base_mode", int(81))
        .with("custom_mode", int(196_608))
        .with("system_status", int(4))
        .with("mavlink_version", int(3));
    frame(system, seq, &msg)
}

fn position(system: u8, seq: u8) -> Vec<u8> {
    let msg = Message::named("GLOBAL_POSITION_INT", Wire::V2)
        .unwrap()
        .with("lat", int(481_234_567))
        .with("lon", int(117_654_321))
        .with("alt", int(520_500))
        .with("relative_alt", int(30_250));
    frame(system, seq, &msg)
}

/// A thread that runs until it is dropped.
struct Worker(Arc<AtomicBool>, Option<JoinHandle<()>>);

impl Worker {
    fn new(run: impl FnOnce(&AtomicBool) + Send + 'static) -> Worker {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        Worker(stop, Some(std::thread::spawn(move || run(&flag))))
    }

    /// A vehicle on UDP: a heartbeat and a position every `every_ms`.
    fn vehicle(port: u16, system: u8, every_ms: u64) -> Worker {
        Worker::new(move |stop| {
            let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            let mut seq = 0u8;
            while !stop.load(Ordering::SeqCst) {
                for bytes in [heartbeat(system, seq), position(system, seq.wrapping_add(1))] {
                    let _ = sock.send_to(&bytes, ("127.0.0.1", port));
                }
                seq = seq.wrapping_add(2);
                std::thread::sleep(Duration::from_millis(every_ms));
            }
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        let _ = self.1.take().unwrap().join();
    }
}

fn free_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn station(name: &str, connection: &str) -> (Bridge, Arc<VehicleStateStore>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("corvus-connect-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    let bridge = Bridge::new(Arc::clone(&store), BridgeConfig::new(connection, dir.join("logs")));
    (bridge, store, dir)
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn connected(store: &VehicleStateStore) -> bool {
    store.get("connected").is_some_and(|v| v == true)
}

#[test]
fn a_vehicle_that_already_streams_is_found_on_the_first_try_whatever_a_read_ends_in() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let dials = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&dials);
    let vehicle = Worker::new(move |stop| {
        let mut peer = None;
        let mut round = 0u32;
        while !stop.load(Ordering::SeqCst) {
            if let Ok((s, _)) = listener.accept() {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = s.set_nodelay(true);
                peer = Some(s);
            }
            if let Some(s) = &mut peer {
                // Every frame in two halves, and one message no dialect has.
                let mut unknown = position(1, 0);
                unknown[7] = 0xff;
                unknown[8] = 0x7f;
                let mut frames = vec![position(1, round as u8), unknown];
                if round % 40 == 39 {
                    frames.push(heartbeat(1, round as u8));
                }
                for f in frames {
                    let (a, b) = f.split_at(f.len() / 2);
                    let _ = s.write_all(a);
                    std::thread::sleep(Duration::from_millis(8));
                    let _ = s.write_all(b);
                    std::thread::sleep(Duration::from_millis(4));
                }
                round += 1;
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    });
    let (bridge, store, dir) = station("split", &format!("tcp:127.0.0.1:{port}"));
    bridge.start();
    wait_for("the vehicle", Duration::from_secs(9), || connected(&store));
    assert_eq!(dials.load(Ordering::SeqCst), 1, "one attempt is enough");
    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_reconnect_looks_for_the_aircraft_it_flew_and_says_so_when_another_takes_its_place() {
    let port = free_port();
    let (bridge, store, dir) = station("flown", &format!("udp:127.0.0.1:{port}"));
    let first = Worker::vehicle(port, 1, 1000);
    bridge.start();
    wait_for("vehicle 1", Duration::from_secs(10), || connected(&store));
    bridge.stop();
    // The second aircraft is heard twenty times as often, so it comes first.
    let _second = Worker::vehicle(port, 2, 50);
    bridge.start();
    wait_for("a vehicle", Duration::from_secs(10), || connected(&store));
    assert_eq!(bridge.target().0, 1, "the one flown before the link dropped");
    bridge.stop();
    drop(first);
    bridge.start();
    wait_for("the other vehicle", Duration::from_secs(15), || connected(&store));
    assert_eq!(bridge.target().0, 2);
    wait_for("the warning", Duration::from_secs(3), || {
        store.get("warnings").is_some_and(|w| {
            let text = w.to_string();
            text.contains("lost vehicle 1") && text.contains("vehicle 2")
        })
    });
    bridge.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn another_connection_starts_without_the_last_aircrafts_place() {
    let (a, b) = (free_port(), free_port());
    let (bridge, store, dir) = station("place", &format!("udp:127.0.0.1:{a}"));
    let first = Worker::vehicle(a, 1, 200);
    bridge.start();
    let placed = |s: &VehicleStateStore| s.get("altitude_amsl").and_then(|v| v.as_f64()) == Some(520.5);
    wait_for("a position", Duration::from_secs(10), || placed(&store));
    // The same aircraft after a dropout keeps its last place.
    bridge.stop();
    assert!(placed(&store));
    drop(first);
    bridge.switch_connection(&format!("udp:127.0.0.1:{b}")).unwrap();
    assert!(!placed(&store), "nothing is known about what flies there");
    bridge.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_a_camera_says_of_itself_is_not_the_aircraft() {
    let port = free_port();
    let vehicle = Worker::new(move |stop| {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let attitude = |roll: f64| {
            Message::named("ATTITUDE", Wire::V2)
                .unwrap()
                .with("roll", Value::Float(roll))
        };
        let mut seq = 0u8;
        while !stop.load(Ordering::SeqCst) {
            let camera = encode(Proto::V2, seq, 1, 100, &attitude(1.5), None).unwrap();
            let own = frame(1, seq.wrapping_add(1), &attitude(0.1));
            for bytes in [heartbeat(1, seq.wrapping_add(2)), own, camera] {
                let _ = sock.send_to(&bytes, ("127.0.0.1", port));
            }
            seq = seq.wrapping_add(3);
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    let (bridge, store, dir) = station("camera", &format!("udp:127.0.0.1:{port}"));
    bridge.start();
    let roll = || store.get("roll").and_then(|v| v.as_f64()).unwrap_or(0.0);
    wait_for("the attitude", Duration::from_secs(8), || roll() != 0.0);
    for _ in 0..50 {
        assert_eq!(roll(), 5.7, "0.1 rad, never the camera's 85.9 degrees");
        std::thread::sleep(Duration::from_millis(10));
    }
    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_disconnect_ends_the_dialling_and_nothing_is_said_on_the_link_after_it() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (bridge, _store, dir) = station("late", &format!("tcp:127.0.0.1:{port}"));
    bridge.start();
    std::thread::sleep(Duration::from_millis(300));
    // The far end comes up between two tries, while the operator disconnects.
    let far = Worker::new(move |stop| {
        std::thread::sleep(Duration::from_millis(100));
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        listener.set_nonblocking(true).unwrap();
        while !stop.load(Ordering::SeqCst) {
            assert!(listener.accept().is_err(), "dialled after the disconnect");
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let began = Instant::now();
    bridge.stop();
    assert!(began.elapsed() < Duration::from_millis(500), "{:?}", began.elapsed());
    std::thread::sleep(Duration::from_millis(1000));
    drop(far);
    let _ = std::fs::remove_dir_all(&dir);
}
