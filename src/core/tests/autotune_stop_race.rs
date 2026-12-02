//! The stale answer race at the autotune stop: PX4 answers
//! `DO_AUTOTUNE_ENABLE` only when spoken to, so a poll answer can still be
//! on the wire when the operator stops the tune. The scripted PX4 here holds
//! its answer to the last poll back until after the confirmed mode change
//! and the heartbeat that reports it, which is the worst ordering: without
//! the stale guard that answer brings the stopped run back as "running",
//! the poll resumes, and on real PX4 every answer to an idle module starts
//! a fresh tune.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use corvus_core::bridge::{Bridge, BridgeConfig};
use corvus_core::link::plain::connection::{open, Options};
use corvus_core::link::plain::defs::Wire;
use corvus_core::link::plain::{Message, Value};
use corvus_core::store::VehicleStateStore;

/// PX4 packed custom modes the scripted vehicle flies.
const POSCTL: i64 = 196_608; // main mode 3

fn free_port() -> u16 {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.local_addr().unwrap().port()
}

fn store_str(store: &VehicleStateStore, key: &str) -> String {
    store
        .get(key)
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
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

/// A PX4 that answers the start at once and then holds the answer to the
/// first poll back until the operator's stop has gone through: the mode
/// change is confirmed, the heartbeat reports the new mode, and only then
/// does the stale answer land.
struct HoldingPx4 {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    delivered: Arc<AtomicBool>,
    autotunes: Arc<Mutex<Vec<f64>>>,
}

impl HoldingPx4 {
    fn start(port: u16) -> HoldingPx4 {
        let stop = Arc::new(AtomicBool::new(false));
        let mode = Arc::new(AtomicI64::new(POSCTL));
        let delivered = Arc::new(AtomicBool::new(false));
        let autotunes = Arc::new(Mutex::new(Vec::<f64>::new()));
        let (s, m, d, c) = (
            Arc::clone(&stop),
            Arc::clone(&mode),
            Arc::clone(&delivered),
            Arc::clone(&autotunes),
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
            // PX4 v1.18: the multicopter's mode change abort is what the
            // stop relies on.
            let version = || {
                Message::named("AUTOPILOT_VERSION", Wire::V2)
                    .unwrap()
                    .with("flight_sw_version", int((1 << 24) | (18 << 16)))
            };
            let mut last = Instant::now() - Duration::from_secs(1);
            // The answer to the poll the stop races against, delivered after
            // the heartbeat that reports the new mode.
            let mut held: Option<(i64, i64)> = None;
            let mut release_after_hb = false;
            while !s.load(Ordering::SeqCst) {
                if last.elapsed() >= Duration::from_millis(200) {
                    last = Instant::now();
                    let hb = Message::named("HEARTBEAT", Wire::V2)
                        .unwrap()
                        .with("type", int(2))
                        .with("autopilot", int(12))
                        .with("base_mode", int(81 | 128))
                        .with("custom_mode", int(m.load(Ordering::SeqCst)))
                        .with("system_status", int(4))
                        .with("mavlink_version", int(3));
                    let _ = conn.send(&hb);
                    let ext = Message::named("EXTENDED_SYS_STATE", Wire::V2)
                        .unwrap()
                        .with("landed_state", int(2));
                    let _ = conn.send(&ext);
                    if release_after_hb {
                        release_after_hb = false;
                        if let Some((command, progress)) = held.take() {
                            let ack = Message::named("COMMAND_ACK", Wire::V2)
                                .unwrap()
                                .with("command", int(command))
                                .with("result", int(5))
                                .with("progress", int(progress))
                                .with("target_system", int(254))
                                .with("target_component", int(190));
                            let _ = conn.send(&ack);
                            d.store(true, Ordering::SeqCst);
                        }
                    }
                }
                let Ok(frames) = conn.recv(Duration::from_millis(50)) else {
                    break;
                };
                for r in frames {
                    let Ok(msg) = r.message else { continue };
                    if msg.name() == "AUTOPILOT_VERSION_REQUEST" {
                        let _ = conn.send(&version());
                        continue;
                    }
                    if msg.name() != "COMMAND_LONG" {
                        continue;
                    }
                    let command = msg.get("command").and_then(Value::as_i64).unwrap();
                    let param1 = msg.get("param1").and_then(Value::as_f64).unwrap_or(f64::NAN);
                    let ack = |result: i64, progress: i64| {
                        let ack = Message::named("COMMAND_ACK", Wire::V2)
                            .unwrap()
                            .with("command", int(command))
                            .with("result", int(result))
                            .with("progress", int(progress))
                            .with("target_system", int(254))
                            .with("target_component", int(190));
                        let _ = conn.send(&ack);
                    };
                    match command {
                        212 => {
                            c.lock().unwrap().push(param1);
                            let answered = c.lock().unwrap().len();
                            if answered == 1 {
                                ack(5, 0);
                            } else {
                                // The answer the stop will race against.
                                held = Some((command, 60));
                            }
                        }
                        176 => {
                            let main = msg.get("param2").and_then(Value::as_f64).unwrap_or_default();
                            let sub = msg.get("param3").and_then(Value::as_f64).unwrap_or_default();
                            if main.is_finite() {
                                m.store(
                                    (sub.trunc() as i64) << 24 | (main.trunc() as i64) << 16,
                                    Ordering::SeqCst,
                                );
                            }
                            ack(0, 0);
                            release_after_hb = true;
                        }
                        512 => {
                            ack(0, 0);
                            if msg.get("param1").and_then(Value::as_f64) == Some(148.0) {
                                let _ = conn.send(&version());
                            }
                        }
                        _ => ack(0, 0),
                    }
                }
            }
        });
        HoldingPx4 {
            stop,
            thread: Some(thread),
            delivered,
            autotunes,
        }
    }

    fn autotune_count(&self) -> usize {
        self.autotunes.lock().unwrap().len()
    }
}

impl Drop for HoldingPx4 {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[test]
fn a_stale_poll_answer_does_not_bring_the_stopped_run_back() {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-autotune-race-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    let bridge = Bridge::new(
        Arc::clone(&store),
        BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs")),
    );
    bridge.start();
    let vehicle = HoldingPx4::start(port);
    wait_for("the vehicle", Duration::from_secs(15), || {
        store.get("connected").is_some_and(|v| v == true) && store_str(&store, "mode") == "POSCTL"
    });
    // The stop's mode change is the multicopter's v1.18 abort, so the
    // scripted vehicle has to have named its version first.
    wait_for("the PX4 version", Duration::from_secs(5), || {
        store_str(&store, "px4_version") == "v1.18.0"
    });

    assert!(bridge.autotune("all", true));
    assert_eq!(store_str(&store, "autotune_state"), "running");
    // The first poll is the answer the stop will race against: the vehicle
    // holds it back, so the store cannot have seen its progress yet.
    wait_for("the polled command", Duration::from_secs(15), || {
        vehicle.autotune_count() >= 2
    });
    assert!(!vehicle.delivered.load(Ordering::SeqCst), "the answer is held back");

    // The stop is the flight mode change; the vehicle confirms it, reports
    // the new mode, and only then delivers the stale answer.
    assert!(bridge.autotune("all", false));
    assert_eq!(store_str(&store, "autotune_state"), "");
    wait_for("the vehicle in HOLD", Duration::from_secs(5), || {
        store_str(&store, "mode") == "LOITER"
    });
    wait_for("the stale answer", Duration::from_secs(5), || {
        vehicle.delivered.load(Ordering::SeqCst)
    });
    std::thread::sleep(Duration::from_millis(300));

    assert_eq!(
        store_str(&store, "autotune_state"),
        "",
        "the stale answer must not bring the stopped run back"
    );
    assert_eq!(
        store.get("autotune_progress").and_then(|v| v.as_f64()),
        Some(0.0),
        "the stale answer updated nothing"
    );
    // With the run not resurrected, the poll never asks again.
    let sent = vehicle.autotune_count();
    std::thread::sleep(Duration::from_millis(2600));
    assert!(
        vehicle.autotune_count() <= sent + 1,
        "the poll continued after the stop: {} then {}",
        sent,
        vehicle.autotune_count()
    );

    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}
