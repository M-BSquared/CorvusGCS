//! INAV over real UDP, as its own source answers (`telemetry/mavlink.c`,
//! `fc/fc_mavlink.c`): versions 7 and 8 take a mission and no command, version 9 adds
//! DO_REPOSITION in a frame Corvus must not use, version 10 acts on a handful of
//! commands. The heartbeat names a generic autopilot or ArduPilot, by a setting
//! on the aircraft, so the link says what is on the other end (`fc=inav`).
//!
//! What matters as much as what works: nothing INAV would drop, or read as
//! something else, may leave the ground station.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use corvus_core::bridge::{Bridge, BridgeConfig};
use corvus_core::dialect::{dialect_for_stack, Action, Stack};
use corvus_core::link::plain::connection::{open, Options};
use corvus_core::link::plain::defs::Wire;
use corvus_core::link::plain::{Message, Value};
use corvus_core::protocol::missions::PlanItem;
use corvus_core::store::VehicleStateStore;
use corvus_core::{CoreBuilder, Options as CoreOptions, VehicleModule, VehicleService};
use serde_json::json;

const LAT: i64 = 481_234_567;
const LON: i64 = 117_654_321;

fn free_port() -> u16 {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.local_addr().unwrap().port()
}

fn int(v: i64) -> Value {
    Value::Int(i128::from(v))
}

fn named(name: &str) -> Message {
    Message::named(name, Wire::V2).unwrap()
}

fn to_station(name: &str) -> Message {
    named(name)
        .with("target_system", int(254))
        .with("target_component", int(190))
}

fn number(msg: &Message, field: &str) -> i64 {
    msg.get(field).and_then(Value::as_i64).unwrap()
}

/// What the aircraft is and does, shared with its thread.
struct Shared {
    major: i64,
    autopilot: i64,
    stop: AtomicBool,
    armed: AtomicBool,
    /// ArduCopter's numbers: 0 ANGLE, 4 GCS NAV, 6 RTH, 16 POSHOLD.
    mode: AtomicI64,
    received: Mutex<Vec<Message>>,
    mission: Mutex<Vec<Message>>,
}

struct Inav {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Inav {
    fn start(port: u16, major: i64, autopilot: i64) -> Inav {
        let shared = Arc::new(Shared {
            major,
            autopilot,
            stop: AtomicBool::new(false),
            armed: AtomicBool::new(false),
            mode: AtomicI64::new(16),
            received: Mutex::default(),
            mission: Mutex::default(),
        });
        let own = Arc::clone(&shared);
        let thread = std::thread::spawn(move || fly(port, &own));
        Inav {
            shared,
            thread: Some(thread),
        }
    }

    fn names(&self) -> Vec<String> {
        let received = self.shared.received.lock().unwrap();
        received.iter().map(|m| m.name().to_string()).collect()
    }

    fn all(&self, name: &str) -> Vec<Message> {
        let received = self.shared.received.lock().unwrap();
        received.iter().filter(|m| m.name() == name).cloned().collect()
    }

    fn arm(&self, armed: bool) {
        self.shared.armed.store(armed, Ordering::SeqCst);
    }

    fn mode(&self, mode: i64) {
        self.shared.mode.store(mode, Ordering::SeqCst);
    }

    /// Everything Corvus said is something INAV reads.
    fn heard_only_what_it_takes(&self) {
        const TAKES: [&str; 9] = [
            "HEARTBEAT",
            "COMMAND_LONG",
            "COMMAND_INT",
            "MISSION_REQUEST_LIST",
            "MISSION_REQUEST",
            "MISSION_COUNT",
            "MISSION_ITEM",
            "MISSION_ACK",
            "MISSION_CLEAR_ALL",
        ];
        for name in self.names() {
            let int_items = name == "MISSION_ITEM_INT" && self.shared.major >= 10;
            assert!(
                TAKES.contains(&name.as_str()) || int_items,
                "INAV {} does not read {name}",
                self.shared.major
            );
        }
        for m in self.all("COMMAND_LONG") {
            let id = number(&m, "command");
            // Asking for HOME_POSITION once: version 10 answers, the others drop it.
            let home = id == 512 && m.get("param1").and_then(Value::as_f64) == Some(242.0);
            assert!(home || [20, 21, 176, 400].contains(&id), "command {id}");
        }
    }
}

impl Drop for Inav {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn fly(port: u16, me: &Shared) {
    let opts = Options {
        source_system: 1,
        // Before version 8 it is MAV_COMP_ID_SYSTEM_CONTROL.
        source_component: if me.major < 8 { 250 } else { 1 },
        input: false,
        ..Options::default()
    };
    let conn = open(&format!("udpout:127.0.0.1:{port}"), &opts).unwrap();
    let mut last = Instant::now() - Duration::from_secs(1);
    let mut incoming: Vec<Message> = Vec::new();
    let mut total = 0;
    while !me.stop.load(Ordering::SeqCst) {
        let armed = me.armed.load(Ordering::SeqCst);
        if last.elapsed() >= Duration::from_millis(200) {
            last = Instant::now();
            let heartbeat = named("HEARTBEAT")
                .with("type", int(2))
                .with("autopilot", int(me.autopilot))
                .with("base_mode", int(if armed { 1 | 128 } else { 1 }))
                .with("custom_mode", int(me.mode.load(Ordering::SeqCst)))
                .with("system_status", int(4))
                .with("mavlink_version", int(3));
            let relative = if armed { 30_000 } else { 0 };
            let position = named("GLOBAL_POSITION_INT")
                .with("lat", int(LAT))
                .with("lon", int(LON))
                .with("alt", int(520_000 + relative))
                .with("relative_alt", int(relative))
                // Positive up before version 10, whatever the standard says.
                .with("vz", int(if me.major >= 10 { -150 } else { 150 }))
                .with("hdg", int(9_000));
            let hud = named("VFR_HUD").with("climb", Value::Float(1.5));
            let home = named("GPS_GLOBAL_ORIGIN")
                .with("latitude", int(LAT))
                .with("longitude", int(LON))
                .with("altitude", int(520_000));
            for m in [&heartbeat, &position, &hud, &home] {
                let _ = conn.send(m);
            }
            if me.major >= 10 {
                // The version it makes up for the stations that insist on one.
                let _ = conn.send(&named("AUTOPILOT_VERSION").with("flight_sw_version", int(0x0406_03FF)));
            }
        }
        let Ok(frames) = conn.recv(Duration::from_millis(50)) else {
            break;
        };
        for msg in frames.into_iter().filter_map(|r| r.message.ok()) {
            me.received.lock().unwrap().push(msg.clone());
            let ack = |kind: i64| to_station("MISSION_ACK").with("type", int(kind));
            let done = |command: i64, result: i64| {
                to_station("COMMAND_ACK")
                    .with("command", int(command))
                    .with("result", int(result))
            };
            let reply = match msg.name() {
                "MISSION_COUNT" => {
                    total = number(&msg, "count");
                    incoming.clear();
                    let request = if me.major >= 10 {
                        "MISSION_REQUEST_INT"
                    } else {
                        "MISSION_REQUEST"
                    };
                    match (armed, total) {
                        (true, _) => Some(ack(1)),
                        // It asks for an item that never comes.
                        (_, 0) => None,
                        _ => Some(to_station(request).with("seq", int(0))),
                    }
                }
                "MISSION_ITEM" | "MISSION_ITEM_INT" => {
                    let command = number(&msg, "command");
                    let frame = number(&msg, "frame");
                    let known = (command == 16 && frame == 3) || (command == 20 && [2, 3].contains(&frame));
                    let seq = number(&msg, "seq");
                    if msg.name() == "MISSION_ITEM_INT" && me.major < 10 {
                        None
                    } else if !known || number(&msg, "autocontinue") != 1 {
                        Some(ack(3))
                    } else if seq != incoming.len() as i64 {
                        Some(ack(13))
                    } else {
                        incoming.push(msg.clone());
                        Some(if incoming.len() as i64 == total {
                            *me.mission.lock().unwrap() = incoming.clone();
                            ack(0)
                        } else if me.major >= 10 {
                            to_station("MISSION_REQUEST_INT").with("seq", int(seq + 1))
                        } else {
                            to_station("MISSION_REQUEST").with("seq", int(seq + 1))
                        })
                    }
                }
                "MISSION_REQUEST_LIST" => {
                    let n = me.mission.lock().unwrap().len() as i64;
                    Some(to_station("MISSION_COUNT").with("count", int(n)))
                }
                "MISSION_REQUEST" => {
                    let mission = me.mission.lock().unwrap();
                    mission.get(number(&msg, "seq") as usize).map(|item| {
                        let (x, y) = if item.name() == "MISSION_ITEM_INT" {
                            let scaled = |f: &str| number(item, f) as f64 / 1e7;
                            (scaled("x"), scaled("y"))
                        } else {
                            let plain = |f: &str| item.get(f).and_then(Value::as_f64).unwrap();
                            (plain("x"), plain("y"))
                        };
                        to_station("MISSION_ITEM")
                            .with("seq", int(number(&msg, "seq")))
                            .with("command", int(number(item, "command")))
                            .with("frame", int(number(item, "frame")))
                            .with("autocontinue", int(1))
                            .with("x", Value::Float(x))
                            .with("y", Value::Float(y))
                            .with("z", item.get("z").cloned().unwrap())
                    })
                }
                "MISSION_CLEAR_ALL" => {
                    me.mission.lock().unwrap().clear();
                    Some(ack(0))
                }
                "COMMAND_INT" if me.autopilot == 12 => Some(done(number(&msg, "command"), 0)),
                "COMMAND_INT" if me.major == 9 => {
                    // Frame GLOBAL is what it knows; a height above home is not.
                    Some(done(192, if number(&msg, "frame") == 0 { 0 } else { 3 }))
                }
                "COMMAND_INT" if me.major >= 10 => {
                    Some(done(192, if me.mode.load(Ordering::SeqCst) == 4 { 0 } else { 4 }))
                }
                "COMMAND_LONG" if me.major >= 10 => {
                    let command = number(&msg, "command");
                    let p1 = msg.get("param1").and_then(Value::as_f64).unwrap();
                    match command {
                        400 => me.armed.store(p1 == 1.0, Ordering::SeqCst),
                        20 => me.mode.store(6, Ordering::SeqCst),
                        _ => {}
                    }
                    Some(done(command, 0))
                }
                _ => None,
            };
            if let Some(reply) = reply {
                let _ = conn.send(&reply);
            }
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

/// A bridge on `fc=inav` with the aircraft of `major` found.
struct Rig {
    bridge: Bridge,
    store: Arc<VehicleStateStore>,
    inav: Inav,
    dir: std::path::PathBuf,
}

impl Rig {
    fn new(major: i64, autopilot: i64) -> Rig {
        let port = free_port();
        let dir = std::env::temp_dir().join(format!("corvus-inav-{}-{port}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(VehicleStateStore::new());
        let bridge = Bridge::new(
            Arc::clone(&store),
            BridgeConfig::new(&format!("udp:127.0.0.1:{port}?fc=inav"), dir.join("logs")),
        );
        bridge.start();
        let inav = Inav::start(port, major, autopilot);
        let rig = Rig {
            bridge,
            store,
            inav,
            dir,
        };
        rig.until("the vehicle and its home", |r| {
            r.is("connected", json!(true)) && r.is("home", json!([11.7654321, 48.1234567]))
        });
        rig
    }

    fn is(&self, key: &str, want: serde_json::Value) -> bool {
        self.store.get(key).is_some_and(|v| v == want)
    }

    fn until(&self, what: &str, done: impl Fn(&Rig) -> bool) {
        wait_for(what, Duration::from_secs(20), || done(self));
    }

    fn airborne(&self, mode: i64, name: &str) {
        self.inav.arm(true);
        self.inav.mode(mode);
        self.until("the flight", |r| {
            r.is("armed", json!(true)) && r.is("mode", json!(name)) && r.is("altitude_agl", json!(30.0))
        });
    }

    fn why(&self) -> String {
        self.bridge.last_error()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.bridge.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn waypoint(lat: f64, lon: f64, alt: f64, item: i64) -> PlanItem {
    PlanItem {
        command: 16,
        lat,
        lon,
        alt,
        params: vec![0.0, f64::NAN, f64::NAN, f64::NAN],
        item: Some(item),
    }
}

/// Every way of asking for something INAV has no answer to, and that each is
/// turned down with a sentence before a byte leaves.
fn refuses_what_it_cannot_do(rig: &Rig) {
    let b = &rig.bridge;
    let before = rig.inav.all("COMMAND_LONG").len();
    type Ask<'a> = (&'a str, Box<dyn Fn() -> bool + 'a>);
    let asks: Vec<Ask> = vec![
        ("takeoff", Box::new(|| b.takeoff(10.0))),
        ("set home", Box::new(|| b.set_home(48.1, 11.7))),
        ("start", Box::new(|| b.start_mission(2))),
        (
            "start after an upload",
            Box::new(|| b.start_mission_since(2, b.abort_mark())),
        ),
        ("parameters", Box::new(|| b.request_param_list())),
        ("a parameter", Box::new(|| b.set_param("nav_rth_altitude", 50.0))),
        ("calibration", Box::new(|| b.calibrate("accel"))),
        ("motor test", Box::new(|| b.motor_test(1, 10.0, 1.0))),
        ("reboot", Box::new(|| b.reboot_autopilot())),
        ("bootloader", Box::new(|| b.reboot_to_bootloader())),
        ("shell", Box::new(|| b.shell_command("status"))),
        ("logs", Box::new(|| b.log_request_list(0, 10))),
        ("sticks", Box::new(|| b.manual_control(0.0, 0.0, 0.5, 0.0, 0))),
        ("velocity", Box::new(|| b.velocity_setpoint(1.0, 0.0, 0.0, None, true))),
        (
            "fence",
            Box::new(|| b.upload_fence(&[(48.1, 11.7), (48.2, 11.7), (48.2, 11.8)])),
        ),
        ("fence clear", Box::new(|| b.clear_fence())),
    ];
    for (what, ask) in asks {
        assert!(!ask(), "{what} must be refused");
        let why = rig.why();
        assert!(why.contains("INAV"), "{what}: {why:?}");
    }
    assert_eq!(rig.inav.all("COMMAND_LONG").len(), before, "nothing went out");
}

fn carries_a_mission_there_and_back(rig: &Rig) {
    let home = PlanItem {
        command: 20,
        ..waypoint(0.0, 0.0, 0.0, 2)
    };
    let plan = vec![waypoint(48.1, 11.5, 20.0, 0), waypoint(48.2, 11.6, 35.0, 1), home];
    assert!(rig.bridge.upload_mission_plan(&plan), "{}", rig.why());
    {
        let held = rig.inav.shared.mission.lock().unwrap();
        assert_eq!(held.len(), 3);
        assert_eq!(number(&held[2], "command"), 20);
        for item in held.iter() {
            for p in ["param1", "param2", "param3", "param4"] {
                assert_eq!(
                    item.get(p).and_then(Value::as_f64),
                    Some(0.0),
                    "{p}: INAV casts a NaN to an integer"
                );
            }
        }
    }
    let back = rig.bridge.download_mission().expect("the mission comes back");
    let text = back.to_string();
    assert!(text.contains("48.2") && text.contains("35"), "{text}");

    let mut held_up = plan.clone();
    held_up[0].params[0] = 5.0;
    assert!(!rig.bridge.upload_mission_plan(&held_up));
    assert!(rig.why().contains("hold time"), "{}", rig.why());
    let mut landing = plan.clone();
    landing[1].command = 21;
    assert!(!rig.bridge.upload_mission_plan(&landing));
    assert!(rig.why().contains("INAV takes waypoints"), "{}", rig.why());
    assert_eq!(
        rig.inav.shared.mission.lock().unwrap().len(),
        3,
        "a refused plan touches nothing"
    );

    assert!(rig.bridge.clear_mission(), "{}", rig.why());
    assert!(rig.inav.shared.mission.lock().unwrap().is_empty());
    assert!(
        rig.inav.all("MISSION_COUNT").iter().all(|m| number(m, "count") > 0),
        "INAV waits forever for the first of no items"
    );
}

#[test]
fn version_7_reports_and_takes_missions() {
    reports_and_takes_missions(7);
}

#[test]
fn version_8_reports_and_takes_missions() {
    reports_and_takes_missions(8);
}

fn reports_and_takes_missions(major: i64) {
    let rig = Rig::new(major, 0);
    assert!(rig.is("autopilot_stack", json!("inav")));
    rig.until("a climb", |r| r.is("vz", json!(-1.5)));
    rig.until("a mode", |r| r.is("mode", json!("POSHOLD")));
    refuses_what_it_cannot_do(&rig);
    carries_a_mission_there_and_back(&rig);

    rig.airborne(4, "GUIDED");
    let sent = rig.inav.names().iter().filter(|n| *n == "MISSION_CLEAR_ALL").count();
    assert!(!rig.bridge.clear_mission(), "INAV would wipe it in flight");
    assert!(rig.why().contains("disarmed"), "{}", rig.why());
    assert_eq!(
        rig.inav.names().iter().filter(|n| *n == "MISSION_CLEAR_ALL").count(),
        sent
    );
    // It never answers a command, and the operator is told what to do instead.
    assert!(!rig.bridge.rtl());
    assert!(rig.why().contains("transmitter"), "{}", rig.why());
    rig.inav.heard_only_what_it_takes();
}

#[test]
fn version_9_is_never_sent_a_height_it_would_misread() {
    let rig = Rig::new(9, 0);
    carries_a_mission_there_and_back(&rig);
    rig.airborne(4, "GUIDED");
    let point = json!([{"lat": 48.13, "lon": 11.77, "alt_agl": 40.0}]);
    assert!(!rig.bridge.fly_to_points(&point));
    assert!(rig.why().contains("version 10"), "{}", rig.why());
    let sent = rig.inav.all("COMMAND_INT");
    assert!(!sent.is_empty());
    assert!(
        sent.iter().all(|m| number(m, "frame") == 3),
        "frame GLOBAL takes the height above sea level as one above home"
    );
    rig.inav.heard_only_what_it_takes();
}

#[test]
fn version_10_arms_returns_and_flies_to_a_point() {
    // It calls itself ArduPilot here, and makes up an ArduPilot version.
    let rig = Rig::new(10, 3);
    rig.until("its name", |r| r.is("autopilot", json!("INAV")));
    assert!(rig.is("autopilot_stack", json!("inav")));
    assert_eq!(rig.bridge.firmware_release(), None, "a made up version is not one");
    refuses_what_it_cannot_do(&rig);
    carries_a_mission_there_and_back(&rig);

    assert!(rig.bridge.arm(true), "{}", rig.why());
    rig.airborne(16, "POSHOLD");
    let point = json!([{"lat": 48.13, "lon": 11.77, "alt_agl": 40.0}]);
    assert!(!rig.bridge.fly_to_points(&point));
    assert!(rig.why().contains("GCS NAV"), "{}", rig.why());
    assert!(rig.inav.all("COMMAND_INT").is_empty());

    rig.airborne(4, "GUIDED");
    assert!(rig.bridge.fly_to_points(&point), "{}", rig.why());
    let sent = rig.inav.all("COMMAND_INT").remove(0);
    assert_eq!((number(&sent, "command"), number(&sent, "frame")), (192, 3));
    assert_eq!((number(&sent, "x"), number(&sent, "y")), (481_300_000, 117_700_000));
    assert_eq!(sent.get("z").and_then(Value::as_f64), Some(40.0));
    let radius = sent.get("param3").and_then(Value::as_f64).unwrap();
    assert!(radius.is_nan(), "a number is a new loiter radius for the whole flight");
    let two = json!([{"lat": 48.13, "lon": 11.77, "alt_agl": 40.0}, {"lat": 48.14, "lon": 11.77, "alt_agl": 40.0}]);
    assert!(!rig.bridge.fly_to_points(&two));
    assert!(rig.why().contains("NAV WP"), "{}", rig.why());

    assert!(rig.bridge.rtl(), "{}", rig.why());
    rig.until("the return", |r| r.is("mode", json!("RTL")));
    assert!(rig.bridge.arm(false), "{}", rig.why());
    rig.inav.heard_only_what_it_takes();
}

/// A link left on `fc=inav` with a PX4 plugged in: the heartbeat wins, and none
/// of what INAV is refused is held against the PX4.
#[test]
fn a_px4_on_a_link_left_on_inav_is_a_px4() {
    let mut rig = Rig::new(10, 3);
    let link = rig.bridge.connection_string();
    let port = link.split([':', '?']).nth(2).unwrap().parse().unwrap();
    rig.inav.shared.stop.store(true, Ordering::SeqCst);
    rig.inav = Inav::start(port, 10, 12);
    rig.until("the PX4", |r| r.is("autopilot_stack", json!("px4")));
    assert!(rig.is("autopilot", json!("PX4")));
    let b = &rig.bridge;
    for action in Action::ALL {
        assert_eq!(b.refusal(action), None, "{action:?}");
    }
    assert!(b.set_home(48.1, 11.7), "{}", rig.why());
    assert!(b.motor_test(1, 10.0, 1.0), "{}", rig.why());
    assert!(b.manual_control(0.1, 0.0, 0.5, 0.0, 0), "{}", rig.why());
    assert!(b.shell_command("ver all"), "{}", rig.why());
    assert!(b.request_param_list(), "{}", rig.why());
    rig.until("all of it on the wire", |r| {
        let names = r.inav.names();
        ["MANUAL_CONTROL", "SERIAL_CONTROL", "PARAM_REQUEST_LIST"]
            .iter()
            .all(|n| names.iter().any(|m| m == n))
    });
    let sent = |name: &str, command: i64| rig.inav.all(name).iter().any(|m| number(m, "command") == command);
    assert!(sent("COMMAND_INT", 179) && sent("COMMAND_LONG", 310));
}

/// "Upload and fly" uploads nothing when the vehicle cannot be started, and
/// the interface can say so before anyone presses it.
#[test]
fn the_routes_say_what_is_missing() {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-inav-routes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config = json!({"mavlink_connection": format!("udp:127.0.0.1:{port}?fc=inav"), "tlog_dir": dir.join("tlogs")});
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
    let core = CoreBuilder::new(CoreOptions::in_dir(&dir))
        .module(VehicleModule::new())
        .build()
        .unwrap();
    core.start().unwrap();
    core.service::<VehicleService>().unwrap().active().bridge.start();
    let inav = Inav::start(port, 9, 0);
    wait_for("the vehicle", Duration::from_secs(20), || {
        core.store().get("autopilot_stack").is_some_and(|v| v == "inav")
    });
    let (status, caps) = core.internal_call("GET", "/api/mavlink/capabilities", None);
    assert_eq!(status, 200);
    for action in Action::ALL {
        assert!(caps["refusals"][action.as_str()].is_string(), "{action:?}: {caps}");
    }
    assert!(caps["setup_unavailable"]["parameters"].is_string());
    let plan = json!({"name": "Two points", "aircraft": "multirotor", "speed": 5, "items": [
        {"type": "waypoint", "lat": 48.1, "lon": 11.5, "alt": 20},
        {"type": "waypoint", "lat": 48.2, "lon": 11.6, "alt": 30}
    ]});
    let body = json!({"plan": plan, "start": true});
    let (status, answer) = core.internal_call("POST", "/api/mission/upload", body.as_object().cloned());
    assert_eq!(status, 409, "{answer}");
    assert!(answer["error"].as_str().unwrap().contains("NAV WP"), "{answer}");
    assert!(!inav.names().contains(&"MISSION_COUNT".to_string()));
    core.stop();
    drop(inav);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The gates are INAV's alone: PX4 and ArduPilot are asked nothing new.
#[test]
fn no_other_stack_is_held_back() {
    for stack in [Stack::Px4, Stack::ArduPilot, Stack::Generic, Stack::Betaflight] {
        let d = dialect_for_stack(stack);
        for action in Action::ALL {
            assert_eq!(d.refusal(action), None, "{stack:?} {action:?}");
        }
        for name in [
            "COMMAND_LONG",
            "COMMAND_INT",
            "PARAM_SET",
            "MISSION_ITEM_INT",
            "MANUAL_CONTROL",
        ] {
            for command in [16, 22, 176, 192, 400, 512] {
                assert_eq!(d.wire_refusal(name, command, 0, 1), None, "{stack:?} {name} {command}");
            }
        }
        assert_eq!(d.mission_item_refusal(21, &[f64::NAN]), None);
        assert_eq!(d.mission_locked_while_armed(), None);
        assert_eq!(d.reposition_requires(), None);
        assert_eq!(d.reposition_radius(), 0.0);
        assert_eq!(d.no_answer_hint(), "");
        assert!(d.version_is_real() && d.motion_is_standard());
        assert!(!d.streams_on_its_own() && !d.origin_is_home() && !d.mission_reads_float());
        assert!(!d.mission_clears_by_message() && !d.mission_params_finite());
        assert!(!d.capabilities(2).contains_key("refusals"), "{stack:?}");
    }
}
