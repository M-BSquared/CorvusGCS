//! What a PX4 does between an operator's press and the flight: a mode change
//! accepted by its receiver and refused by its commander, a command whose
//! answer is lost while RTL is pressed, a takeoff it will not arm for, and an
//! autotune whose end nobody hears. A scripted vehicle over real UDP.

use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use corvus_core::bridge::{Bridge, BridgeConfig};
use corvus_core::link::plain::connection::{open, Connection, Options};
use corvus_core::link::plain::defs::Wire;
use corvus_core::link::plain::{Message, Value};
use corvus_core::store::VehicleStateStore;

const POSCTL: i64 = 3 << 16;
const TAKEOFF: i64 = (2 << 24) | (4 << 16);
const MISSION: i64 = (4 << 24) | (4 << 16);

fn int(v: i64) -> Value {
    Value::Int(i128::from(v))
}

/// How this PX4 behaves; everything else it accepts.
#[derive(Default)]
struct Script {
    minor: i64,
    armed: bool,
    airborne: bool,
    /// The commander refuses a mode change its receiver has accepted.
    refuses_modes: bool,
    /// No answer to this command.
    deaf_to: Option<i64>,
    refuses_arming: bool,
    /// The autotune fails this long after its start and is idle 2 s later;
    /// the answers in between are lost.
    tune_fails_after: Option<Duration>,
    /// The health bits of SYS_STATUS, when it sends any.
    health: Option<Arc<AtomicI64>>,
    /// Armed from the moment this is set.
    arms: Option<Arc<AtomicBool>>,
}

#[derive(Default)]
struct Seen {
    commands: Vec<(Instant, i64)>,
    mission_done: Option<Instant>,
    /// Starts of the tuning module, the first one included.
    tunes: usize,
}

struct Px4 {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Seen>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn send(conn: &Connection, name: &str, fields: &[(&str, i64)]) {
    let msg = fields
        .iter()
        .fold(Message::named(name, Wire::V2).unwrap(), |m, (k, v)| m.with(k, int(*v)));
    let _ = conn.send(&msg);
}

fn ack(conn: &Connection, command: i64, result: i64, progress: i64) {
    let to = [("target_system", 254), ("target_component", 190)];
    let what = [("command", command), ("result", result), ("progress", progress)];
    send(conn, "COMMAND_ACK", &[what.as_slice(), &to].concat());
}

impl Px4 {
    fn start(port: u16, script: Script) -> Px4 {
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (s, log) = (Arc::clone(&stop), Arc::clone(&seen));
        let thread = std::thread::spawn(move || run(port, &script, &s, &log));
        Px4 {
            stop,
            seen,
            thread: Some(thread),
        }
    }

    fn times(&self, command: i64) -> Vec<Instant> {
        let seen = self.seen.lock().unwrap();
        seen.commands.iter().filter(|c| c.1 == command).map(|c| c.0).collect()
    }
}

impl Drop for Px4 {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.thread.take().unwrap().join();
    }
}

fn run(port: u16, script: &Script, stop: &AtomicBool, seen: &Mutex<Seen>) {
    let opts = Options {
        source_system: 1,
        source_component: 1,
        input: false,
        ..Options::default()
    };
    let conn = open(&format!("udpout:127.0.0.1:{port}"), &opts).unwrap();
    let mut mode = POSCTL;
    let mut last: Option<Instant> = None;
    let mut tune: Option<Instant> = None;
    while !stop.load(Ordering::SeqCst) {
        if last.is_none_or(|at| at.elapsed() >= Duration::from_millis(100)) {
            last = Some(Instant::now());
            let now_armed = script.arms.as_ref().is_some_and(|a| a.load(Ordering::SeqCst));
            let armed = if script.armed || now_armed { 128 } else { 0 };
            if let Some(health) = &script.health {
                let bits = [("onboard_control_sensors_health", health.load(Ordering::SeqCst))];
                send(&conn, "SYS_STATUS", &bits);
            }
            send(
                &conn,
                "HEARTBEAT",
                &[
                    ("type", 2),
                    ("autopilot", 12),
                    ("base_mode", 81 | armed),
                    ("custom_mode", mode),
                    ("system_status", 4),
                    ("mavlink_version", 3),
                ],
            );
            let landed = if script.airborne { 2 } else { 1 };
            send(&conn, "EXTENDED_SYS_STATE", &[("landed_state", landed)]);
            send(
                &conn,
                "GLOBAL_POSITION_INT",
                &[
                    ("lat", 481_234_567),
                    ("lon", 117_654_321),
                    ("alt", 520_500),
                    ("relative_alt", 20_500),
                ],
            );
        }
        for r in conn.recv(Duration::from_millis(20)).unwrap_or_default() {
            let Ok(msg) = r.message else { continue };
            let field = |name: &str| msg.get(name).and_then(Value::as_f64).unwrap_or(f64::NAN);
            match msg.name() {
                "MISSION_COUNT" => send(
                    &conn,
                    "MISSION_REQUEST_INT",
                    &[("target_system", 254), ("target_component", 190), ("seq", 0)],
                ),
                "MISSION_ITEM_INT" => {
                    let to = [("target_system", 254), ("target_component", 190)];
                    if field("seq") < 1.0 {
                        send(&conn, "MISSION_REQUEST_INT", &[&to[..], &[("seq", 1)]].concat());
                    } else {
                        send(&conn, "MISSION_ACK", &[&to[..], &[("type", 0)]].concat());
                        seen.lock().unwrap().mission_done = Some(Instant::now());
                    }
                }
                "COMMAND_LONG" | "COMMAND_INT" => {
                    let command = field("command") as i64;
                    seen.lock().unwrap().commands.push((Instant::now(), command));
                    if script.deaf_to == Some(command) {
                        continue;
                    }
                    match command {
                        512 => {
                            ack(&conn, command, 0, 0);
                            if field("param1") == 148.0 {
                                let version = (1 << 24) | (script.minor << 16) | 255;
                                send(&conn, "AUTOPILOT_VERSION", &[("flight_sw_version", version)]);
                            }
                        }
                        176 => {
                            // The receiver's answer, before v1.18, and the commander's.
                            if script.minor < 18 {
                                ack(&conn, command, 0, 0);
                                std::thread::sleep(Duration::from_millis(30));
                            }
                            if !script.refuses_modes {
                                mode = ((field("param3") as i64) << 24) | ((field("param2") as i64) << 16);
                            }
                            ack(&conn, command, i64::from(script.refuses_modes), 0);
                        }
                        22 => {
                            mode = TAKEOFF;
                            ack(&conn, command, 0, 0);
                        }
                        300 => {
                            mode = MISSION;
                            ack(&conn, command, i64::from(script.refuses_arming), 0);
                        }
                        400 => ack(&conn, command, i64::from(script.refuses_arming), 0),
                        212 => {
                            let since = tune.map(|at| at.elapsed());
                            let fails = script.tune_fails_after.unwrap_or(Duration::MAX);
                            match since {
                                Some(t) if t < fails => ack(&conn, command, 5, 20),
                                // The verdict, lost on the way.
                                Some(t) if t < fails + Duration::from_secs(2) => {}
                                _ => {
                                    tune = Some(Instant::now());
                                    seen.lock().unwrap().tunes += 1;
                                    ack(&conn, command, 5, 0);
                                }
                            }
                        }
                        _ => ack(&conn, command, 0, 0),
                    }
                }
                _ => {}
            }
        }
    }
}

struct Station {
    bridge: Arc<Bridge>,
    store: Arc<VehicleStateStore>,
    dir: std::path::PathBuf,
}

impl Station {
    fn on(name: &str, script: Script) -> (Station, Px4) {
        let port = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("corvus-px4-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(VehicleStateStore::new());
        let config = BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.join("logs"));
        let bridge = Arc::new(Bridge::new(Arc::clone(&store), config));
        bridge.start();
        let vehicle = Px4::start(port, script);
        let station = Station { bridge, store, dir };
        station.wait("the vehicle and its version", |s| {
            let known = |key: &str| s.get(key).is_some_and(|v| v.as_str().is_some_and(|t| !t.is_empty()));
            s.get("connected").is_some_and(|v| v == true)
                && known("px4_version")
                && s.get("altitude_agl").and_then(|v| v.as_f64()) == Some(20.5)
        });
        (station, vehicle)
    }

    fn wait(&self, what: &str, done: impl Fn(&VehicleStateStore) -> bool) {
        let end = Instant::now() + Duration::from_secs(12);
        while !done(&self.store) {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn text(&self, key: &str) -> String {
        let value = self.store.get(key);
        value.and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
    }
}

impl Drop for Station {
    fn drop(&mut self) {
        self.bridge.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_mode_change_the_commander_refuses_is_not_a_success() {
    for minor in [16, 17, 18] {
        let script = Script {
            minor,
            armed: true,
            airborne: true,
            refuses_modes: true,
            ..Script::default()
        };
        let (station, _vehicle) = Station::on(&format!("refused-{minor}"), script);
        assert!(!station.bridge.set_mode("LOITER"), "v1.{minor}");
        assert!(!station.bridge.last_error().is_empty());
    }
}

#[test]
fn a_mode_change_that_goes_through_is_still_quick() {
    let script = Script {
        minor: 16,
        ..Script::default()
    };
    let (station, _vehicle) = Station::on("accepted", script);
    let from = Instant::now();
    assert!(station.bridge.set_mode("LOITER"));
    assert!(from.elapsed() < Duration::from_millis(400), "{:?}", from.elapsed());
}

#[test]
fn rtl_does_not_wait_behind_a_command_whose_answer_is_lost() {
    let script = Script {
        minor: 16,
        armed: true,
        airborne: true,
        deaf_to: Some(192),
        ..Script::default()
    };
    let (station, vehicle) = Station::on("abort", script);
    let bridge = Arc::clone(&station.bridge);
    let flying = std::thread::spawn(move || {
        bridge.fly_to_points(&serde_json::json!([{"lat": 48.13, "lon": 11.77, "alt_agl": 30.0}]))
    });
    station.wait("the reposition", |_| !vehicle.times(192).is_empty());
    std::thread::sleep(Duration::from_millis(300));
    let pressed = Instant::now();
    assert!(station.bridge.rtl());
    assert!(pressed.elapsed() < Duration::from_secs(1), "{:?}", pressed.elapsed());
    assert!(!flying.join().unwrap(), "the point is not being flown to");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(vehicle.times(192).len(), 1, "not sent again after the abort");
}

#[test]
fn a_refused_takeoff_does_not_leave_the_vehicle_ready_to_climb() {
    for start in [false, true] {
        let script = Script {
            minor: 16,
            refuses_arming: true,
            ..Script::default()
        };
        let (station, vehicle) = Station::on(&format!("takeoff-{start}"), script);
        station.wait("the mode", |s| s.get("mode").is_some_and(|m| m == "POSCTL"));
        let ok = if start {
            station.bridge.start_mission(2)
        } else {
            station.bridge.takeoff(10.0)
        };
        assert!(!ok);
        assert!(!station.bridge.last_error().is_empty(), "the refusal is still said");
        assert_eq!(vehicle.times(176).len(), 1, "one mode change back");
        station.wait("the mode from before", |s| s.get("mode").is_some_and(|m| m == "POSCTL"));
    }
}

#[test]
fn rtl_pressed_during_upload_and_start_is_not_overridden_by_the_start() {
    let script = Script {
        minor: 16,
        armed: true,
        airborne: true,
        ..Script::default()
    };
    let (station, vehicle) = Station::on("upload", script);
    let bridge = Arc::clone(&station.bridge);
    let items = bridge.lower_mission_plan(&corvus_core::mission::plan_to_items(
        &corvus_core::mission::validate_plan(&serde_json::json!({"items": [
            {"type": "waypoint", "lat": 48.13, "lon": 11.77, "alt": 30.0},
            {"type": "waypoint", "lat": 48.14, "lon": 11.77, "alt": 30.0},
        ]}))
        .unwrap(),
    ));
    // What the upload route does with start:true.
    let flying = std::thread::spawn(move || {
        let mark = bridge.abort_mark();
        bridge.upload_mission_plan(&items) && bridge.start_mission_since(items.len() as i64, mark)
    });
    station.wait("the mission on board", |_| {
        vehicle.seen.lock().unwrap().mission_done.is_some()
    });
    assert!(station.bridge.rtl());
    assert!(!flying.join().unwrap());
    std::thread::sleep(Duration::from_millis(300));
    assert!(vehicle.times(300).is_empty(), "MISSION_START after RTL");
}

#[test]
fn a_tune_whose_end_is_not_heard_is_not_started_again() {
    let script = Script {
        minor: 16,
        armed: true,
        airborne: true,
        tune_fails_after: Some(Duration::from_millis(2500)),
        ..Script::default()
    };
    let (station, vehicle) = Station::on("tune", script);
    station.wait("airborne", |s| s.get("landed_state").is_some_and(|v| v == 2));
    assert!(station.bridge.autotune("all", true), "{}", station.bridge.last_error());
    station.wait("progress", |s| {
        s.get("autotune_progress").and_then(|v| v.as_i64()) == Some(20)
    });
    station.wait("the end", |s| s.get("autotune_state").is_some_and(|v| v != "running"));
    std::thread::sleep(Duration::from_millis(3000));
    assert_eq!(vehicle.seen.lock().unwrap().tunes, 1, "the vehicle tuned once");
    assert_ne!(station.text("autotune_state"), "running");
}

#[test]
fn px4_says_ready_in_the_health_bits_alone() {
    const READY: i64 = 1 << 28;
    let health = Arc::new(AtomicI64::new(READY));
    let arms = Arc::new(AtomicBool::new(false));
    let script = Script {
        minor: 16,
        health: Some(Arc::clone(&health)),
        arms: Some(Arc::clone(&arms)),
        ..Script::default()
    };
    let (station, vehicle) = Station::on("ready", script);
    station.wait("ready", |s| s.get("prearm_ok").is_some_and(|v| v == true));
    health.store(0, Ordering::SeqCst);
    station.wait("not ready", |s| s.get("prearm_ok").is_some_and(|v| v == false));
    health.store(READY, Ordering::SeqCst);
    station.wait("ready again", |s| s.get("prearm_ok").is_some_and(|v| v == true));
    arms.store(true, Ordering::SeqCst);
    station.wait("armed", |s| s.get("armed").is_some_and(|v| v == true));
    std::thread::sleep(Duration::from_millis(300));
    let asked = vehicle.times(401).len();
    health.store(0, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        vehicle.times(401).len(),
        asked,
        "no preflight report is asked for in the air"
    );
}
