//! DO_MOTOR_TEST names a place in ArduPilot's test order, not a motor: on a
//! Quad X the second motor is the third to spin. A rover's numbers are throttle
//! and steering and stay as they are. A scripted vehicle over real UDP.

use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use corvus_core::bridge::{Bridge, BridgeConfig};
use corvus_core::link::plain::connection::{open, Options};
use corvus_core::link::plain::defs::Wire;
use corvus_core::link::plain::{Message, Value};
use corvus_core::store::VehicleStateStore;

fn int(v: i64) -> Value {
    Value::Int(i128::from(v))
}

/// The number the vehicle was told to spin for motor 2, and whether Corvus
/// knew that it is motor 2.
fn motor_two(mav_type: i64, frame: Option<(f64, f64)>) -> (f64, bool) {
    let port = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (stop, spun) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None)));
    let (s, told) = (Arc::clone(&stop), Arc::clone(&spun));
    let vehicle = std::thread::spawn(move || {
        let opts = Options {
            source_system: 1,
            source_component: 1,
            input: false,
            ..Options::default()
        };
        let conn = open(&format!("udpout:127.0.0.1:{port}"), &opts).unwrap();
        while !s.load(Ordering::SeqCst) {
            let beat = [
                ("type", mav_type),
                ("autopilot", 3),
                ("base_mode", 81),
                ("custom_mode", 0),
                ("system_status", 4),
                ("mavlink_version", 3),
            ]
            .iter()
            .fold(Message::named("HEARTBEAT", Wire::V2).unwrap(), |m, (k, v)| {
                m.with(k, int(*v))
            });
            conn.send(&beat).unwrap();
            for r in conn.recv(Duration::from_millis(50)).unwrap_or_default() {
                let Ok(msg) = r.message else { continue };
                let field = |name: &str| msg.get(name).and_then(Value::as_f64).unwrap_or(f64::NAN);
                if msg.name() == "COMMAND_LONG" {
                    if field("command") == 209.0 {
                        *told.lock().unwrap() = Some(field("param1"));
                    }
                    let ack = Message::named("COMMAND_ACK", Wire::V2).unwrap();
                    let _ = conn.send(&ack.with("command", int(field("command") as i64)));
                }
                let Some(Value::Bytes(id)) = msg.get("param_id") else {
                    continue;
                };
                let (true, Some((class, kind))) = (msg.name() == "PARAM_REQUEST_READ", frame) else {
                    continue;
                };
                let text = String::from_utf8_lossy(id);
                let value = match text.trim_end_matches('\0') {
                    "FRAME_CLASS" => class,
                    "FRAME_TYPE" => kind,
                    _ => continue,
                };
                let answer = Message::named("PARAM_VALUE", Wire::V2)
                    .unwrap()
                    .with("param_id", Value::Bytes(id.clone()))
                    .with("param_value", Value::Float(value))
                    .with("param_type", int(2))
                    .with("param_count", int(900));
                let _ = conn.send(&answer);
            }
        }
    });
    let dir = std::env::temp_dir().join(format!("corvus-motors-{port}-{}", std::process::id()));
    let store = Arc::new(VehicleStateStore::new());
    let config = BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs"));
    let bridge = Bridge::new(Arc::clone(&store), config);
    bridge.start();
    let end = Instant::now() + Duration::from_secs(10);
    while store.get("connected").is_none_or(|v| v != true) {
        assert!(Instant::now() < end, "no vehicle");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(bridge.motor_test(2, 10.0, 1.0), "{}", bridge.last_error());
    let known = bridge.motor_order_known(2);
    bridge.stop();
    stop.store(true, Ordering::SeqCst);
    vehicle.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let spun = spun.lock().unwrap().expect("a motor test");
    (spun, known)
}

#[test]
fn the_second_motor_of_a_quad_x_is_the_third_to_spin() {
    assert_eq!(
        motor_two(2, Some((1.0, 1.0))),
        (3.0, true),
        "read before the test, though no page asked"
    );
}

#[test]
fn a_rover_keeps_its_numbers() {
    assert_eq!(motor_two(10, Some((1.0, 0.0))), (2.0, true));
}

#[test]
fn a_frame_nobody_could_read_is_said_to_be_unknown() {
    assert_eq!(motor_two(2, None), (2.0, false));
}
