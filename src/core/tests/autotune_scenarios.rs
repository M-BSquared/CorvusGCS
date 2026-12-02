//! The PX4 autotune against a scripted PX4 over a real UDP socket. The
//! vehicle answers `DO_AUTOTUNE_ENABLE` only when spoken to, so these tests
//! prove the whole poll cycle: the progress only advances because the
//! bridge re-sends the command, the final ACCEPTED after the landing and
//! disarm lands as done, the stop is a flight mode change and never the
//! command with param1 zero, and a mode change from the transmitter clears
//! the run.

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
const RTL: i64 = 84_148_224; // main mode 4, sub mode 5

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

fn store_num(store: &VehicleStateStore, key: &str) -> f64 {
    store.get(key).and_then(|v| v.as_f64()).unwrap_or(f64::NAN)
}

/// A PX4 that never speaks about its autotune unless asked: every
/// `DO_AUTOTUNE_ENABLE` is answered with the tune's current progress, and
/// nothing else. `disarm_after` makes the vehicle land and disarm itself
/// once that many autotune commands have been answered (0 never does);
/// `switch_to` (0 for none) is the pilot flipping the flight mode on the
/// transmitter.
struct Px4 {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    switch_to: Arc<AtomicI64>,
    autotunes: Arc<Mutex<Vec<f64>>>,
    set_modes: Arc<Mutex<Vec<[f64; 3]>>>,
}

impl Px4 {
    fn start(port: u16, disarm_after: i64) -> Px4 {
        let stop = Arc::new(AtomicBool::new(false));
        let armed = Arc::new(AtomicBool::new(true));
        let mode = Arc::new(AtomicI64::new(POSCTL));
        let switch_to = Arc::new(AtomicI64::new(0));
        let autotunes = Arc::new(Mutex::new(Vec::<f64>::new()));
        let set_modes = Arc::new(Mutex::new(Vec::<[f64; 3]>::new()));
        let (s, a, m, w, c, k) = (
            Arc::clone(&stop),
            Arc::clone(&armed),
            Arc::clone(&mode),
            Arc::clone(&switch_to),
            Arc::clone(&autotunes),
            Arc::clone(&set_modes),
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
            while !s.load(Ordering::SeqCst) {
                let abort = w.swap(0, Ordering::SeqCst);
                if abort != 0 {
                    m.store(abort, Ordering::SeqCst);
                }
                if last.elapsed() >= Duration::from_millis(200) {
                    last = Instant::now();
                    let flying = a.load(Ordering::SeqCst);
                    let base = if flying { 81 | 128 } else { 81 };
                    let hb = Message::named("HEARTBEAT", Wire::V2)
                        .unwrap()
                        .with("type", int(2))
                        .with("autopilot", int(12))
                        .with("base_mode", int(base))
                        .with("custom_mode", int(m.load(Ordering::SeqCst)))
                        .with("system_status", int(4))
                        .with("mavlink_version", int(3));
                    let _ = conn.send(&hb);
                    let ext = Message::named("EXTENDED_SYS_STATE", Wire::V2)
                        .unwrap()
                        .with("landed_state", int(if flying { 2 } else { 1 }));
                    let _ = conn.send(&ext);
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
                    let param = |n: usize| {
                        msg.get(&format!("param{n}"))
                            .and_then(Value::as_f64)
                            .unwrap_or(f64::NAN)
                    };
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
                            let enable = param(1);
                            c.lock().unwrap().push(enable);
                            // PX4 answers only when spoken to, and starts a
                            // tune whenever the module is idle: the count is
                            // the tune's own clock.
                            let answered = c.lock().unwrap().len() as i64;
                            if answered == 1 {
                                ack(5, 0);
                            } else if answered == 2 {
                                ack(5, 20);
                            } else if answered == 3 {
                                ack(5, 60);
                                if disarm_after == 3 {
                                    // The tune's end on the ground: the
                                    // vehicle lands and disarms itself.
                                    a.store(false, Ordering::SeqCst);
                                }
                            } else {
                                ack(0, 100);
                            }
                        }
                        176 => {
                            let triple = [param(1), param(2), param(3)];
                            k.lock().unwrap().push(triple);
                            if triple[1].is_finite() {
                                let packed = (triple[2].trunc() as i64) << 24 | (triple[1].trunc() as i64) << 16;
                                m.store(packed, Ordering::SeqCst);
                            }
                            ack(0, 0);
                        }
                        400 => {
                            a.store(param(1) == 1.0, Ordering::SeqCst);
                            ack(0, 0);
                        }
                        512 => {
                            ack(0, 0);
                            if param(1) == 148.0 {
                                let _ = conn.send(&version());
                            }
                        }
                        _ => ack(0, 0),
                    }
                }
            }
        });
        Px4 {
            stop,
            thread: Some(thread),
            switch_to,
            autotunes,
            set_modes,
        }
    }

    fn autotune_count(&self) -> usize {
        self.autotunes.lock().unwrap().len()
    }
}

impl Drop for Px4 {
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
fn a_running_tune_is_polled_to_its_end() {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-autotune-poll-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    let bridge = Bridge::new(
        Arc::clone(&store),
        BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs")),
    );
    bridge.start();
    let vehicle = Px4::start(port, 3);
    wait_for("the vehicle", Duration::from_secs(15), || {
        store.get("connected").is_some_and(|v| v == true) && store_str(&store, "mode") == "POSCTL"
    });

    assert!(bridge.autotune("all", true), "the start command is accepted");
    assert_eq!(store_str(&store, "autotune_state"), "running");
    assert_eq!(store_num(&store, "autotune_progress"), 0.0);
    // PX4 answers only when spoken to: nothing advances until the bridge
    // polls, which it does while the store says the tune runs.
    wait_for("the polled progress", Duration::from_secs(15), || {
        store_num(&store, "autotune_progress") >= 60.0
    });
    wait_for("the vehicle's own disarm", Duration::from_secs(5), || {
        store.get("armed").is_some_and(|v| v == false)
    });
    // The final ACCEPTED (progress 100) arrives on a poll after the landing
    // and disarm, and closes the run as done.
    wait_for("the tune to complete", Duration::from_secs(15), || {
        store_str(&store, "autotune_state") == "done"
    });
    assert_eq!(store_num(&store, "autotune_progress"), 100.0);
    assert!(vehicle.autotune_count() >= 4, "start plus three polls");
    assert!(
        vehicle.autotunes.lock().unwrap().iter().all(|p| *p == 1.0),
        "every autotune command carries param1 = 1"
    );

    let started = Instant::now();
    bridge.stop();
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "stop took {:?}",
        started.elapsed()
    );
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stopping_the_tune_switches_the_flight_mode() {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-autotune-stop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(VehicleStateStore::new());
    let bridge = Bridge::new(
        Arc::clone(&store),
        BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs")),
    );
    bridge.start();
    let vehicle = Px4::start(port, 0);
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
    // Leaving the tune is the documented flight mode change: HOLD (LOITER on
    // the PX4 table), not the command with param1 zero, which PX4 would
    // answer as a poll or even take as a fresh start.
    assert!(bridge.autotune("all", false), "the stop switches the mode");
    assert_eq!(store_str(&store, "autotune_state"), "");
    let modes = vehicle.set_modes.lock().unwrap().clone();
    assert_eq!(modes.len(), 1, "one mode change: {modes:?}");
    assert_eq!(modes[0], [29.0, 4.0, 3.0], "the DO_SET_MODE triple of HOLD");
    assert!(
        vehicle.autotunes.lock().unwrap().iter().all(|p| *p == 1.0),
        "no autotune command with param1 zero was ever sent"
    );
    wait_for("the vehicle in HOLD", Duration::from_secs(5), || {
        store_str(&store, "mode") == "LOITER"
    });
    // The state left "running", so the polling stops with it: at most the
    // one tick that raced the clear may still have sent a command.
    let sent = vehicle.autotune_count();
    std::thread::sleep(Duration::from_millis(2600));
    assert!(
        vehicle.autotune_count() <= sent + 1,
        "the poll continues after the stop: {} then {}",
        sent,
        vehicle.autotune_count()
    );

    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pilot_abort_clears_the_run() {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-autotune-abort-{}", std::process::id()));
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
    let vehicle = Px4::start(port, 0);
    wait_for("the vehicle", Duration::from_secs(15), || {
        store.get("connected").is_some_and(|v| v == true) && store_str(&store, "mode") == "POSCTL"
    });

    assert!(bridge.autotune("all", true));
    wait_for("the tune to be polled", Duration::from_secs(15), || {
        store_num(&store, "autotune_progress") >= 20.0
    });
    // The documented abort on the transmitter: the pilot switches the mode,
    // and the heartbeat's mode report is the authority that ends the run.
    vehicle.switch_to.store(RTL, Ordering::SeqCst);
    wait_for("the mode change to reach the store", Duration::from_secs(5), || {
        store_str(&store, "mode") == "RTL"
    });
    wait_for("the run to clear", Duration::from_secs(5), || {
        store_str(&store, "autotune_state").is_empty()
    });
    assert!(
        console
            .lock()
            .unwrap()
            .iter()
            .any(|l| l == "AUTOTUNE: Autotune left by the mode change to RTL"),
        "the console says what ended the tune: {:?}",
        console.lock().unwrap().iter().take(8).collect::<Vec<_>>()
    );

    bridge.stop();
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}
