//! The bridge against a simulated vehicle over a real UDP socket: it finds
//! the vehicle, fills the store, writes a tlog, arms with an ACK confirmed
//! command, shows the vehicle's words on the console and shuts down clean.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use corvus_core::bridge::{Bridge, BridgeConfig};
use corvus_core::link::plain::connection::{open, Options};
use corvus_core::link::plain::defs::Wire;
use corvus_core::link::plain::{Message, Value};
use corvus_core::store::VehicleStateStore;

fn free_port() -> u16 {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.local_addr().unwrap().port()
}

struct Vehicle {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    armed: Arc<AtomicBool>,
    commands: Arc<Mutex<Vec<i64>>>,
    received: Arc<Mutex<Vec<String>>>,
}

impl Vehicle {
    fn start(port: u16) -> Vehicle {
        let stop = Arc::new(AtomicBool::new(false));
        let armed = Arc::new(AtomicBool::new(false));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let (s, a, c, seen) = (
            Arc::clone(&stop),
            Arc::clone(&armed),
            Arc::clone(&commands),
            Arc::clone(&received),
        );
        let thread = std::thread::spawn(move || {
            let opts = Options {
                source_system: 1,
                source_component: 1,
                input: false,
                ..Options::default()
            };
            let conn = open(&format!("udpout:127.0.0.1:{port}"), &opts).unwrap();
            let int = |v: i64| Value::Int(i128::from(v));
            let mut last = Instant::now() - Duration::from_secs(1);
            let mut tick = 0;
            while !s.load(Ordering::SeqCst) {
                if last.elapsed() >= Duration::from_millis(200) {
                    last = Instant::now();
                    tick += 1;
                    let base = if a.load(Ordering::SeqCst) { 81 | 128 } else { 81 };
                    let hb = Message::named("HEARTBEAT", Wire::V2)
                        .unwrap()
                        .with("type", int(2))
                        .with("autopilot", int(12))
                        .with("base_mode", int(base))
                        .with("custom_mode", int(196_608))
                        .with("system_status", int(4))
                        .with("mavlink_version", int(3));
                    let _ = conn.send(&hb);
                    let pos = Message::named("GLOBAL_POSITION_INT", Wire::V2)
                        .unwrap()
                        .with("lat", int(481_234_567))
                        .with("lon", int(117_654_321))
                        .with("alt", int(520_500))
                        .with("relative_alt", int(30_250))
                        .with("hdg", int(18_050));
                    let _ = conn.send(&pos);
                    if tick == 2 {
                        let mut text = b"Takeoff detected".to_vec();
                        text.resize(50, 0);
                        let st = Message::named("STATUSTEXT", Wire::V2)
                            .unwrap()
                            .with("severity", int(6))
                            .with("text", Value::Bytes(text));
                        let _ = conn.send(&st);
                    }
                }
                let Ok(frames) = conn.recv(Duration::from_millis(50)) else {
                    break;
                };
                for r in frames {
                    let Ok(msg) = r.message else { continue };
                    seen.lock().unwrap().push(msg.name().to_string());
                    match msg.name() {
                        "PARAM_REQUEST_LIST" => {
                            for (i, (name, value)) in
                                [("BAT1_N_CELLS", 4.0f64), ("MPC_XY_VEL_MAX", 12.0)].iter().enumerate()
                            {
                                let mut id = name.as_bytes().to_vec();
                                id.resize(16, 0);
                                let pv = Message::named("PARAM_VALUE", Wire::V2)
                                    .unwrap()
                                    .with("param_id", Value::Bytes(id))
                                    .with("param_value", Value::Float(*value))
                                    .with("param_type", int(9))
                                    .with("param_count", int(2))
                                    .with("param_index", int(i as i64));
                                let _ = conn.send(&pv);
                            }
                        }
                        "MISSION_COUNT" => {
                            let request = Message::named("MISSION_REQUEST_INT", Wire::V2)
                                .unwrap()
                                .with("target_system", int(254))
                                .with("target_component", int(190))
                                .with("seq", int(0));
                            let _ = conn.send(&request);
                        }
                        "MISSION_ITEM_INT" => {
                            let seq = msg.get("seq").and_then(Value::as_i64).unwrap();
                            let command = msg.get("command").and_then(Value::as_i64);
                            let pitch = msg.get("param1").and_then(Value::as_f64);
                            // The betas of PX4 v1.18 on a multicopter: MAV_MISSION_INVALID_PARAM1.
                            let refused = command == Some(22) && pitch != Some(0.0);
                            let reply = if refused {
                                Message::named("MISSION_ACK", Wire::V2)
                                    .unwrap()
                                    .with("target_system", int(254))
                                    .with("target_component", int(190))
                                    .with("type", int(6))
                            } else if seq + 1 < 2 {
                                Message::named("MISSION_REQUEST_INT", Wire::V2)
                                    .unwrap()
                                    .with("target_system", int(254))
                                    .with("target_component", int(190))
                                    .with("seq", int(seq + 1))
                            } else {
                                Message::named("MISSION_ACK", Wire::V2)
                                    .unwrap()
                                    .with("target_system", int(254))
                                    .with("target_component", int(190))
                                    .with("type", int(0))
                            };
                            let _ = conn.send(&reply);
                        }
                        _ => {}
                    }
                    if msg.name() != "COMMAND_LONG" {
                        continue;
                    }
                    let command = msg.get("command").and_then(Value::as_i64).unwrap();
                    c.lock().unwrap().push(command);
                    if command == 400 {
                        a.store(msg.get("param1").and_then(Value::as_f64) == Some(1.0), Ordering::SeqCst);
                    }
                    let ack = Message::named("COMMAND_ACK", Wire::V2)
                        .unwrap()
                        .with("command", int(command))
                        .with("result", int(0));
                    let _ = conn.send(&ack);
                }
            }
        });
        Vehicle {
            stop,
            thread: Some(thread),
            armed,
            commands,
            received,
        }
    }
}

impl Drop for Vehicle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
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

#[test]
fn the_bridge_flies_a_simulated_vehicle_over_udp() {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-bridge-udp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    let bridge = Bridge::new(
        Arc::clone(&store),
        BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs")),
    );
    let console = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&console);
    bridge.add_console_listener(move |name, text, _| sink.lock().unwrap().push(format!("{name}: {text}")));
    bridge.start();
    let vehicle = Vehicle::start(port);

    wait_for("the vehicle", Duration::from_secs(15), || {
        store.get("connected").is_some_and(|v| v == true) && store.get("mode").is_some_and(|v| v == "POSCTL")
    });
    assert_eq!(store.get("vehicle_type").unwrap(), "QUADROTOR");
    assert_eq!(store.get("autopilot").unwrap(), "PX4");
    assert_eq!(store.get("link_status").unwrap(), "connected");
    assert_eq!(bridge.target(), (1, 1));
    assert!(bridge.is_connected());

    wait_for("a position", Duration::from_secs(5), || {
        store.get("altitude_agl").is_some_and(|v| v.as_f64() == Some(30.2))
    });
    assert_eq!(store.get("heading").unwrap().as_f64(), Some(180.5));
    assert_eq!(bridge.controlled_system(), Some(1));
    let listed = bridge.fleet_tracker().systems(None);
    assert_eq!(listed.len(), 1, "the vehicle is on the list");
    assert_eq!(listed[0]["sysid"], 1);
    assert_eq!(listed[0]["type"], "QUADROTOR");
    assert_eq!(listed[0]["stack"], "px4");
    assert_eq!(listed[0]["stale"], false);

    wait_for("the vehicle's words", Duration::from_secs(5), || {
        console
            .lock()
            .unwrap()
            .iter()
            .any(|l| l == "STATUSTEXT: Takeoff detected")
    });

    let tlog = bridge.tlog_path().expect("a tlog is open");
    assert!(bridge.arm(true), "arm is ACK confirmed");
    assert!(vehicle.armed.load(Ordering::SeqCst));
    wait_for("armed in the store", Duration::from_secs(5), || {
        store.get("armed").is_some_and(|v| v == true)
    });
    assert!(vehicle.commands.lock().unwrap().contains(&400));
    assert!(bridge.arm(false));
    wait_for("disarmed", Duration::from_secs(5), || {
        store.get("armed").is_some_and(|v| v == false)
    });

    assert!(bridge.tlog_path().is_some(), "a disarm rolls the tlog without a gap");
    let started = Instant::now();
    bridge.stop();
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "stop took {:?}",
        started.elapsed()
    );
    assert_eq!(store.get("connected").unwrap(), false);
    assert_eq!(store.get("link_status").unwrap(), "disconnected");
    let data = std::fs::read(&tlog).unwrap();
    assert!(data.starts_with(b"#CORVUS-TLOG "), "the metadata line leads the file");
    assert!(data.len() > 200, "frames follow it ({} bytes)", data.len());
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_bridge_can_be_stopped_and_started_again() {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-bridge-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    let bridge = Bridge::new(
        Arc::clone(&store),
        BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs")),
    );
    let vehicle = Vehicle::start(port);
    bridge.start();
    bridge.start();
    wait_for("the vehicle", Duration::from_secs(15), || {
        store.get("connected").is_some_and(|v| v == true)
    });
    bridge.stop();
    bridge.stop();
    assert_eq!(store.get("connected").unwrap(), false);
    bridge.start();
    wait_for("the vehicle again", Duration::from_secs(15), || {
        store.get("connected").is_some_and(|v| v == true)
    });
    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The version is asked for again a few seconds after a vehicle that did not
/// name one, as PX4 v1.18 on the simulator does not. That second question once
/// went out holding the state the sender needed, and the link stood still.
#[test]
fn a_vehicle_without_a_version_keeps_its_link_after_the_second_question() {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-bridge-version-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    // Not dropped when the test fails: its threads could not be joined then.
    let bridge = std::mem::ManuallyDrop::new(Arc::new(Bridge::new(
        Arc::clone(&store),
        BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs")),
    )));
    bridge.start();
    let vehicle = Vehicle::start(port);
    let asked = || {
        let received = vehicle.received.lock().unwrap();
        received.iter().filter(|n| *n == "AUTOPILOT_VERSION_REQUEST").count()
    };
    wait_for("the second question", Duration::from_secs(30), || asked() >= 2);
    // On a thread of its own, so a link that stands still fails and does not hang.
    let (tx, rx) = std::sync::mpsc::channel();
    let own = Arc::clone(&bridge);
    std::thread::spawn(move || tx.send((own.target(), own.arm(true))));
    let answer = rx.recv_timeout(Duration::from_secs(20)).expect("the link stands still");
    assert_eq!(answer, ((1, 1), true));
    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_other_protocols_run_on_the_same_link() {
    use corvus_core::protocol::missions::PlanItem;

    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-bridge-protocols-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    let bridge = Bridge::new(
        Arc::clone(&store),
        BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs")),
    );
    bridge.start();
    let vehicle = Vehicle::start(port);
    wait_for("the vehicle", Duration::from_secs(15), || {
        store.get("connected").is_some_and(|v| v == true)
    });

    assert!(bridge.request_param_list());
    wait_for("the parameters", Duration::from_secs(10), || bridge.params().len() == 2);
    let names: Vec<String> = bridge.params().iter().map(|e| e.name.clone()).collect();
    assert!(names.contains(&"BAT1_N_CELLS".to_string()) && names.contains(&"MPC_XY_VEL_MAX".to_string()));

    let plan = vec![
        PlanItem {
            command: 22,
            lat: 48.1,
            lon: 11.5,
            alt: 20.0,
            params: vec![15.0, 0.0, 0.0, f64::NAN],
            item: Some(0),
        },
        PlanItem {
            command: 16,
            lat: 48.2,
            lon: 11.6,
            alt: 30.0,
            params: vec![0.0; 4],
            item: Some(1),
        },
    ];
    assert!(
        bridge.upload_mission_plan(&plan),
        "the handshake ends in an accepted mission"
    );
    assert!(
        vehicle
            .received
            .lock()
            .unwrap()
            .iter()
            .filter(|n| *n == "MISSION_ITEM_INT")
            .count()
            >= 2
    );

    bridge.set_remote_id(Some(&serde_json::json!({
        "enabled": true,
        "basic_id": {"id_type": 1, "ua_type": 2, "uas_id": "ABC123"},
    })));
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end
        && !vehicle
            .received
            .lock()
            .unwrap()
            .iter()
            .any(|n| n == "OPEN_DRONE_ID_BASIC_ID")
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    let seen: Vec<String> = vehicle.received.lock().unwrap().clone();
    assert!(
        seen.iter().any(|n| n == "OPEN_DRONE_ID_BASIC_ID"),
        "Remote ID reached the vehicle: {} (saw {:?})",
        bridge.remote_id_status(),
        &seen[seen.len().saturating_sub(12)..]
    );
    assert_eq!(bridge.remote_id_status()["enabled"], true);

    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_forwarder_mirrors_a_real_link_and_injects_a_configured_stations_command() {
    use corvus_core::forwarder::{Forwarder, ForwarderConfig};
    use corvus_core::link::plain::frame::{encode, Proto};

    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-forward-udp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    let bridge = Bridge::new(
        Arc::clone(&store),
        BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs")),
    );
    let station = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    station.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    let station_port = station.local_addr().unwrap().port();
    let cfg = ForwarderConfig {
        port: station_port,
        listen_port: 0,
        allow_commands: true,
        ..ForwarderConfig::default()
    };
    let forwarder = Forwarder::for_bridge(cfg, &bridge, Arc::new(|_, _| {}));
    assert!(forwarder.start());
    forwarder.attach(&bridge);
    bridge.start();
    let vehicle = Vehicle::start(port);
    wait_for("the vehicle", Duration::from_secs(15), || {
        store.get("connected").is_some_and(|v| v == true)
    });

    let mut buf = vec![0u8; 2048];
    let mut mirrored = 0;
    let end = Instant::now() + Duration::from_secs(5);
    while mirrored < 3 && Instant::now() < end {
        if let Ok((n, _)) = station.recv_from(&mut buf) {
            assert_eq!(buf[0], 0xFD, "a MAVLink 2 frame as the vehicle sent it");
            assert!(n > 10);
            mirrored += 1;
        }
    }
    assert!(mirrored >= 3, "the station hears the vehicle ({mirrored} frames)");

    let command = Message::named("COMMAND_LONG", Wire::V2)
        .unwrap()
        .with("target_system", Value::Int(1))
        .with("target_component", Value::Int(1))
        .with("command", Value::Int(176))
        .with("param1", Value::Float(1.0));
    let frame = encode(Proto::V2, 7, 255, 190, &command, None).unwrap();
    let listen = forwarder.listen_address();
    station.send_to(&frame, format!("{}:{}", listen.0, listen.1)).unwrap();
    wait_for("the station's command at the vehicle", Duration::from_secs(5), || {
        vehicle.commands.lock().unwrap().contains(&176)
    });
    assert_eq!(forwarder.status()["frames_injected"], 1);

    let own = encode(Proto::V2, 8, 254, 190, &command, None).unwrap();
    station.send_to(&own, format!("{}:{}", listen.0, listen.1)).unwrap();
    wait_for("the refusal", Duration::from_secs(5), || {
        forwarder.status()["sysid_conflict"] == true
    });
    assert_eq!(
        forwarder.status()["frames_injected"],
        1,
        "a frame under Corvus' id is never injected"
    );

    Forwarder::detach(&bridge);
    forwarder.stop();
    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_forwarder_routes_the_vehicle_and_corvus_own_frames_to_a_tcp_station() {
    use corvus_core::forwarder::{Forwarder, ForwarderConfig};

    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-forward-tcp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    let bridge = Bridge::new(
        Arc::clone(&store),
        BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs")),
    );
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let tcp_port = probe.local_addr().unwrap().port();
    drop(probe);
    let cfg = ForwarderConfig {
        listen_port: 0,
        tcp_listen_port: tcp_port,
        ..ForwarderConfig::default()
    };
    let forwarder = Forwarder::for_bridge(cfg, &bridge, Arc::new(|_, _| {}));
    assert!(forwarder.start());
    // Attached before the bridge opens its connection: the connect cycle
    // has to arm the transmit mirror on its own.
    forwarder.attach(&bridge);
    bridge.start();
    let vehicle = Vehicle::start(port);
    wait_for("the vehicle", Duration::from_secs(15), || {
        store.get("connected").is_some_and(|v| v == true)
    });
    let bound = forwarder.routing()["tcp_listen_port"].as_u64().unwrap() as u16;

    // The second station: a real MAVLink client over TCP.
    let station = open(
        &format!("tcp:127.0.0.1:{bound}"),
        &Options {
            source_system: 240,
            ..Options::default()
        },
    )
    .unwrap();
    let mut saw_vehicle = false;
    let mut saw_corvus = false;
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end && !(saw_vehicle && saw_corvus) {
        for received in station.recv(Duration::from_millis(200)).unwrap() {
            if received.frame.sysid == 1 {
                saw_vehicle = true;
            }
            if received.frame.sysid == 254 {
                saw_corvus = true;
            }
        }
    }
    assert!(saw_vehicle, "the station sees the vehicle's frames");
    assert!(saw_corvus, "the station sees what Corvus itself sends");
    assert!(
        forwarder.routing()["own_frames_mirrored"].as_u64().unwrap() >= 1,
        "Corvus' own frames are mirrored and counted apart"
    );

    Forwarder::detach(&bridge);
    forwarder.stop();
    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_bridge_connects_over_expresslrs_udp_with_budget_query() {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-elrs-udp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    let conn = format!("udp:127.0.0.1:{port}?link=elrs&tlm=low");
    let bridge = Bridge::new(Arc::clone(&store), BridgeConfig::new(&conn, dir.join("logs")));
    let vehicle = Vehicle::start(port);
    bridge.start();

    wait_for("heartbeat over ELRS UDP", Duration::from_secs(15), || {
        store.get("connected").is_some_and(|v| v == true)
    });
    assert!(bridge.arm(true));
    wait_for("ARM ACK", Duration::from_secs(5), || {
        vehicle.commands.lock().unwrap().contains(&400)
    });

    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}
