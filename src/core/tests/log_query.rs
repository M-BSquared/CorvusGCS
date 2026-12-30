//! The questions the log tools ask: which logs there are, which stand out, a
//! stretch of one, a comparison, and how a flight ended.

mod logs_util;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use corvus_core::dialect::{dialect_for_stack, Stack};
use corvus_core::logs::crash::{Flight, Line};
use corvus_core::logs::service::{LogLink, LogService, LogSink};
use corvus_core::logs::{flight_review, tlog_review, Logs};
use corvus_core::{Core, CoreBuilder, LogsModule, Options};
use logs_util::data_path;
use serde_json::{json, Value};

struct NoLink;

impl LogLink for NoLink {
    fn is_connected(&self) -> bool {
        false
    }
    fn set_log_sink(&self, _sink: Option<LogSink>) {}
    fn request_log_list(&self, _start: i64, _end: i64) -> bool {
        false
    }
    fn request_log_data(&self, _id: i64, _offset: i64, _count: i64) -> bool {
        false
    }
    fn log_request_end(&self) -> bool {
        false
    }
    fn erase_logs(&self) -> bool {
        false
    }
    fn last_command_error(&self) -> String {
        String::new()
    }
    fn log_suffix(&self) -> &'static str {
        ".ulg"
    }
}

/// The longest answer a client reads whole.
const READABLE: usize = 14_000;

static NEXT: Mutex<u32> = Mutex::new(0);

fn core() -> (Core, PathBuf) {
    let mut n = NEXT.lock().unwrap_or_else(|e| e.into_inner());
    *n += 1;
    let dir = std::env::temp_dir().join(format!("corvus-query-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let core = CoreBuilder::new(Options::in_dir(&dir))
        .module(LogsModule::new())
        .module(corvus_core::DrawingsModule::new())
        .build()
        .unwrap();
    let logs = data_path("logs").to_string_lossy().into_owned();
    let (a, b) = (logs.clone(), logs);
    let service = LogService::new(
        Arc::new(NoLink),
        Arc::new(move || a.clone()),
        Some(Arc::new(move || b.clone())),
    );
    assert!(core.service::<Logs>().unwrap().set_service(service));
    (core, dir)
}

fn ask(core: &Core, what: &str, body: Value) -> (u16, Value) {
    let path = format!("/api/logs/{what}");
    core.internal_call("POST", &path, body.as_object().cloned())
}

fn ok(core: &Core, what: &str, body: Value) -> Value {
    let (status, v) = ask(core, what, body.clone());
    assert_eq!(status, 200, "{what} {body}: {v}");
    v
}

fn fixtures(suffix: &str) -> Vec<String> {
    let all = std::fs::read_dir(data_path("logs")).unwrap();
    let mut out: Vec<String> = all
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(suffix))
        .collect();
    out.sort();
    out
}

#[test]
fn every_answer_about_every_log_can_be_read_whole() {
    let (core, dir) = core();
    for name in fixtures(".ulg").into_iter().chain(fixtures(".tlog")) {
        let file = || json!({"file": name});
        let (status, _) = ask(&core, "overview", file());
        for what in ["overview", "find", "messages", "params", "crash"] {
            let (s, v) = ask(&core, what, file());
            assert_eq!(s, status, "{name} {what}: {v}");
            assert!(
                v.to_string().chars().count() < READABLE,
                "{name} {what} is too long to read"
            );
            assert!(!v.to_string().contains(dir.to_str().unwrap()), "{name} {what}");
        }
        if status != 200 {
            continue;
        }
        let v = ok(&core, "find", json!({"file": name, "text": "a"}));
        let keys: Vec<Value> = v["signals"]
            .as_array()
            .unwrap()
            .iter()
            .take(8)
            .map(|s| s["key"].clone())
            .collect();
        if !keys.is_empty() {
            let v = ok(&core, "read", json!({"file": name, "signals": keys, "points": 400}));
            assert!(v.to_string().chars().count() < READABLE, "{name} read is too long");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_list_goes_on_where_it_ended() {
    let (core, dir) = core();
    let total = fixtures(".ulg").len() + fixtures(".tlog").len();
    let (mut at, mut seen) = (Some(0), Vec::new());
    while let Some(offset) = at {
        let v = ok(&core, "catalog", json!({"offset": offset, "limit": 7}));
        assert_eq!(v["total"], total);
        for e in v["logs"].as_array().unwrap() {
            assert!(e.get("path").is_none() && e["date"].is_string());
            seen.push(e["file"].as_str().unwrap().to_string());
        }
        at = v["next_offset"].as_u64();
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), total);
    let v = ok(&core, "catalog", json!({"kind": "tlog", "text": "ARDU"}));
    assert_eq!(v["logs"][0]["file"], "ardupilot_modes.tlog");
    assert_eq!(v["total"], 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_log_is_named_and_never_a_path() {
    let (core, dir) = core();
    for name in [
        "../flight_review.rs",
        "/etc/passwd",
        "clean_quad.review.json",
        "nothing.ulg",
    ] {
        let (status, v) = ask(&core, "overview", json!({"file": name}));
        assert_eq!(status, 404, "{name}: {v}");
    }
    assert_eq!(ask(&core, "overview", json!({})).0, 400);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_stretch_of_a_raw_signal_is_every_sample_in_it() {
    let (core, dir) = core();
    let found = ok(
        &core,
        "find",
        json!({"file": "clean_quad.ulg", "text": "vehicle_local_position z"}),
    );
    let rows = found["signals"].as_array().unwrap();
    assert!(rows.iter().any(|s| s["key"] == "vehicle_local_position/z"), "{found}");
    let ask_for = |signals: Value, points: u64| {
        ok(
            &core,
            "read",
            json!({"file": "clean_quad.ulg", "signals": signals, "from": 10, "to": 12, "points": points}),
        )
    };
    let v = ask_for(json!(["altitude", "raw:vehicle_local_position/z"]), 200);
    let (plain, raw) = (&v["signals"][0], &v["signals"][1]);
    assert_eq!(raw["key"], "vehicle_local_position/z");
    // the same moment under both names: down is up
    let first = |s: &Value| (s["first"][0].as_f64().unwrap(), s["first"][1].as_f64().unwrap());
    assert!((first(plain).0 - first(raw).0).abs() < 0.3, "{v}");
    assert!((first(plain).1 + first(raw).1).abs() < 0.3, "{v}");
    let points = raw["points"].as_array().unwrap();
    assert!(points.iter().all(|p| (10.0..=12.0).contains(&p[0].as_f64().unwrap())));
    // fewer points, the same extremes
    let few = ask_for(json!(["vehicle_local_position/z"]), 4);
    assert_eq!(few["signals"][0]["points"].as_array().unwrap().len(), 4);
    for k in ["min", "max", "average", "samples"] {
        assert_eq!(few["signals"][0][k], raw[k], "{k}");
    }
    let (status, v) = ask(
        &core,
        "read",
        json!({"file": "clean_quad.ulg", "signals": ["altitude", "NOPE/x"]}),
    );
    assert_eq!(status, 404);
    assert!(v["error"].as_str().unwrap().contains("NOPE/x"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_stretch_can_be_counted_from_takeoff_and_asked_for_a_limit() {
    let (core, dir) = core();
    let v = ok(
        &core,
        "read",
        json!({"file": "clean_quad.ulg", "signals": ["altitude"], "around": "takeoff", "from": 0, "to": 5,
               "above": 0.0, "points": 0}),
    );
    let takeoff = v["moments"]["takeoff"].as_f64().unwrap();
    let s = &v["signals"][0];
    assert!(s["first"][0].as_f64().unwrap() >= takeoff && s["last"][0].as_f64().unwrap() <= takeoff + 5.0);
    assert!(
        s.get("points").is_none() && s["past_limit"]["times"].as_u64().unwrap() >= 1,
        "{v}"
    );
    let (status, v) = ask(
        &core,
        "read",
        json!({"file": "clean_quad.ulg", "signals": ["altitude"], "around": "impact"}),
    );
    assert_eq!(status, 400);
    assert!(v["error"].as_str().unwrap().contains("no impact"), "{v}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_newest_logs_come_ranked_with_reasons() {
    let (core, dir) = core();
    let v = ok(
        &core,
        "digest",
        json!({"files": ["clean_quad.ulg", "failure_failsafe.ulg", "clean.tlog", "header_only.tlog"]}),
    );
    let of = |name: &str| {
        let all = v["logs"].as_array().unwrap();
        all.iter()
            .find(|r| r["file"] == name)
            .unwrap_or_else(|| panic!("{name}: {v}"))
    };
    let (clean, bad) = (of("clean_quad.ulg"), of("failure_failsafe.ulg"));
    assert!(bad["interest"].as_u64() > clean["interest"].as_u64(), "{v}");
    assert!(!bad["headlines"].as_array().unwrap().is_empty());
    assert_eq!(clean["end"], "none", "{clean}");
    assert!(v["unread"].as_array().unwrap().is_empty());
    let newest = ok(&core, "digest", json!({"newest": 3}));
    let rows = newest["logs"].as_array().unwrap().len() + newest["damaged"].as_array().unwrap().len();
    assert_eq!(rows, 3);
    assert_eq!(ask(&core, "digest", json!({"files": vec!["a"; 21]})).0, 400);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn two_kinds_of_log_are_compared_where_they_mean_the_same() {
    let (core, dir) = core();
    let v = ok(
        &core,
        "compare",
        json!({"files": ["clean_quad.ulg", "clean.tlog"], "signals": ["altitude", "ATTITUDE/roll"]}),
    );
    let names: Vec<&str> = v["facts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    assert!(names.contains(&"Highest altitude"), "{v}");
    assert!(!names.contains(&"Peak vibration"));
    assert_eq!(v["signals"][0]["of_each_log"].as_array().unwrap().len(), 2);
    assert!(v["signals"][1]["of_each_log"][0].is_null() && v["signals"][1]["of_each_log"][1].is_object());
    assert!(v.to_string().len() < READABLE);
    assert_eq!(ask(&core, "compare", json!({"files": ["clean_quad.ulg"]})).0, 400);
    let twice = json!({"files": ["clean_quad.ulg", "clean_quad.ulg"]});
    assert_eq!(ask(&core, "compare", twice).0, 400);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_view_is_asked_for_in_the_words_of_the_window() {
    let (core, dir) = core();
    let heard: Arc<Mutex<Vec<Value>>> = Arc::default();
    let into = Arc::clone(&heard);
    let windows = core.service::<corvus_core::DrawingsService>().unwrap();
    windows.add_listener(Arc::new(move |e: &Value| into.lock().unwrap().push(e.clone())));
    let body = json!({"name": "Around the climb", "signals": ["altitude", "raw:vehicle_local_position/z"],
                      "description": "the first seconds", "window": {"from": -2, "to": 8, "around": "takeoff"}, "create": true});
    ok(&core, "templates", body.clone());
    let (status, v) = ask(&core, "templates", body);
    assert_eq!(status, 409, "{v}");
    let v = ok(
        &core,
        "show",
        json!({"files": ["clean_quad.ulg"], "template": "Around the climb"}),
    );
    assert_eq!(v["view"], "plot");
    assert_eq!(v["signals"], json!(["altitude", "raw:vehicle_local_position/z"]));
    let (a, b) = (v["range"][0].as_f64().unwrap(), v["range"][1].as_f64().unwrap());
    assert!((b - a - 10.0).abs() < 1e-9);
    let v = ok(
        &core,
        "show",
        json!({"files": ["clean_quad.ulg", "clean.tlog"], "template": "Around the climb"}),
    );
    // several logs share an axis that starts at takeoff
    assert_eq!(
        (v["view"].as_str(), &v["range"]),
        (Some("compare"), &json!([-2.0, 8.0]))
    );
    // what only one of them holds is named, and the seconds end with the log
    let both = json!({"files": ["clean_quad.ulg", "clipping.ulg"], "signals": ["altitude", "vibration"]});
    let v = ok(&core, "show", both);
    assert_eq!(
        (&v["signals"], &v["missing"]),
        (&json!(["vibration"]), &json!(["altitude"]))
    );
    let long = json!({"files": ["clean_quad.ulg"], "signals": ["altitude"], "from": 5, "to": 500, "around": "start"});
    assert_eq!(ok(&core, "show", long)["range"], json!([5.0, 14.0]));
    let after = json!({"files": ["clean_quad.ulg"], "from": 50, "to": 60, "around": "start"});
    assert_eq!(ask(&core, "show", after).0, 400);
    let missing = json!({"files": ["clean.tlog"], "signals": ["NOPE/x"]});
    assert_eq!(ask(&core, "show", missing).0, 404);
    let events = heard.lock().unwrap().clone();
    let kinds: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    assert_eq!(kinds, ["plot_templates", "logs", "logs", "logs", "logs"], "{events:?}");
    assert_eq!(events[1]["files"], json!([{"file": "clean_quad.ulg", "kind": "log"}]));
    let _ = std::fs::remove_dir_all(dir);
}

// ------------------------------------------------------------------ how it ended

fn evidence(name: &str) -> Value {
    let blob = std::fs::read(data_path("logs").join(name)).unwrap();
    let (review, flight) = if name.ends_with(".tlog") {
        let review = tlog_review::review_bytes(&blob, name, "normal").unwrap();
        (review, tlog_review::flight(&blob).unwrap())
    } else {
        flight_review::judged(&blob, name, "normal").unwrap()
    };
    flight.evidence(review["findings"].as_array().unwrap())
}

#[test]
fn an_uneventful_flight_is_not_called_a_crash() {
    for name in [
        "clean_quad.ulg",
        "legacy_names.ulg",
        "battery_sag.ulg",
        "ekf_rejection.ulg",
        "vibration_throttle.ulg",
        "ringing_rates.ulg",
        "gps_lost_rc_lost.ulg",
        "clean.tlog",
        "ardupilot_modes.tlog",
        "px4_mode_variants.tlog",
        "vibration_throttle.tlog",
    ] {
        let e = evidence(name);
        assert!(
            matches!(e["verdict"].as_str(), Some("none" | "never_flew" | "unknown")),
            "{name}: {e}"
        );
    }
}

#[test]
fn a_clean_flight_is_known_to_have_ended_well() {
    for name in ["clean_quad.ulg", "clean.tlog"] {
        assert_eq!(evidence(name)["verdict"], "none", "{name}");
    }
}

/// Ten samples a second of something over `end` seconds.
fn line(end: f64, f: impl Fn(f64) -> f64) -> Line {
    let t: Vec<f64> = (0..=(end * 10.0) as u32).map(|i| f64::from(i) / 10.0).collect();
    let v: Vec<f64> = t.iter().map(|t| f(*t)).collect();
    Line::new(&t, &v)
}

/// Up to 20 m from second 5, and down again at `down` m/s from second 60.
fn flight(down: f64) -> Flight {
    let landed = 60.0 + 20.0 / down;
    let height = move |t: f64| match t {
        t if t < 5.0 => 0.0,
        t if t < 15.0 => 2.0 * (t - 5.0),
        t if t < 60.0 => 20.0,
        t => (20.0 - down * (t - 60.0)).max(0.0),
    };
    let still = |t: f64| (t * 0.7).sin();
    Flight {
        dialect: dialect_for_stack(Stack::ArduPilot),
        altitude: line(landed + 8.0, height),
        speed: line(landed + 8.0, |t| if t < 60.0 { 2.0 } else { 0.0 }),
        roll: line(landed + 8.0, still),
        pitch: line(landed + 8.0, still),
        roll_setpoint: line(landed + 8.0, still),
        pitch_setpoint: line(landed + 8.0, still),
        throttle: line(landed + 8.0, |_| 40.0),
        voltage: line(landed + 8.0, |_| 16.0),
        acceleration: Line::default(),
        armed: vec![(2.0, landed + 3.0)],
        modes: vec![("Loiter".into(), 0.0, 60.0), ("Land".into(), 60.0, landed + 8.0)],
        messages: Vec::new(),
        detector: None,
        open: false,
        cut: false,
    }
}

#[test]
fn a_firm_landing_is_not_a_crash() {
    for down in [0.5, 1.0, 2.0, 2.8] {
        assert_eq!(flight(down).evidence(&[])["verdict"], "none", "{down} m/s");
    }
}

#[test]
fn a_fall_out_of_control_names_what_went_first() {
    let mut f = flight(10.0);
    f.roll = line(70.0, |t| if t > 59.5 { 20.0 + 60.0 * (t - 59.5) } else { 0.0 });
    f.roll_setpoint = line(70.0, |_| 0.0);
    f.messages = vec![
        (59.0, "warning".into(), "Potential Thrust Loss (3)".into()),
        (
            62.5,
            "critical".into(),
            "Crash: Disarming: AngErr=95>30, Accel=1.2<3.0".into(),
        ),
    ];
    let e = f.evidence(&[]);
    assert_eq!((&e["verdict"], &e["sure"]), (&json!("crash"), &json!(true)), "{e}");
    assert!((e["t"].as_f64().unwrap() - 62.0).abs() < 0.3, "{e}");
    let kinds: Vec<&str> = e["leads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["kind"].as_str())
        .collect();
    assert_eq!(kinds, ["thrust", "control"], "{e}");
    let order: Vec<f64> = e["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["t"].as_f64())
        .collect();
    assert!(order.windows(2).all(|w| w[0] <= w[1]), "{e}");
    assert!(
        e["before"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["height_m"].as_f64() == Some(20.0)),
        "{e}"
    );
}

#[test]
fn a_disarm_in_the_air_is_a_lead() {
    let mut f = flight(10.0);
    f.armed = vec![(2.0, 60.0)];
    let e = f.evidence(&[]);
    assert_eq!(e["verdict"], "hard_landing", "{e}");
    assert_eq!(e["leads"][0]["kind"], "motors_stopped", "{e}");
    assert_eq!(e["leads"][1]["kind"], "commanded", "{e}");
}

#[test]
fn a_log_that_stops_in_the_air_is_neither() {
    let mut f = flight(1.0);
    for l in [&mut f.altitude, &mut f.roll, &mut f.speed] {
        l.t.truncate(400);
        l.v.truncate(400);
    }
    f.open = true;
    f.armed = vec![(2.0, 39.9)];
    let e = f.evidence(&[]);
    assert_eq!(e["verdict"], "ends_in_flight", "{e}");
    f.altitude = line(39.9, |_| 0.0);
    assert_ne!(f.evidence(&[])["verdict"], "ends_in_flight");
}

#[test]
fn a_flip_flown_on_is_not_a_crash_and_one_on_the_ground_is() {
    let mut f = flight(1.0);
    f.roll = line(90.0, |t| if (30.0..31.0).contains(&t) { 170.0 } else { 0.0 });
    f.roll_setpoint = line(90.0, |_| 0.0);
    assert_eq!(f.evidence(&[])["verdict"], "none");
    let mut f = flight(1.0);
    f.roll = line(90.0, |t| if t > 81.0 { 90.0 } else { 0.0 });
    f.roll_setpoint = line(90.0, |_| 0.0);
    let e = f.evidence(&[]);
    assert_eq!(e["verdict"], "crash", "{e}");
    assert!(e["evidence"].to_string().contains("on the ground"), "{e}");
}

#[test]
fn an_alarm_about_control_needs_something_that_came_of_it() {
    // it disarmed seconds later, but nothing in the log shows a blow
    let e = evidence("failure_failsafe.ulg");
    assert_eq!((&e["verdict"], &e["t"]), (&json!("none"), &Value::Null), "{e}");
    assert!(
        e["evidence"][0].as_str().unwrap().contains("roll exceeded its limit"),
        "{e}"
    );

    let alarm = |t: f64| Some((t, vec!["roll exceeded its limit"]));
    // flown on: told, and not claimed that nothing was reported
    let mut f = flight(1.0);
    f.detector = alarm(30.0);
    let e = f.evidence(&[]);
    assert_eq!(e["verdict"], "none", "{e}");
    assert!(!e.to_string().contains("reported none"), "{e}");
    assert!(e["evidence"].to_string().contains("30.0 s"), "{e}");
    // a blow right after it
    f.detector = alarm(78.0);
    f.acceleration = line(88.0, |t| if (79.0..79.3).contains(&t) { 90.0 } else { 9.8 });
    assert_eq!(f.evidence(&[])["verdict"], "crash");
    // the log ends with it
    let mut f = flight(1.0);
    f.detector = alarm(38.0);
    f.open = true;
    f.armed = vec![(2.0, 39.9)];
    for l in [&mut f.altitude, &mut f.roll, &mut f.pitch, &mut f.speed] {
        l.t.truncate(400);
        l.v.truncate(400);
    }
    assert_eq!(f.evidence(&[])["verdict"], "crash");
    // nothing to check it against
    let mut f = flight(1.0);
    f.detector = alarm(80.0);
    for l in [&mut f.altitude, &mut f.roll, &mut f.pitch, &mut f.speed] {
        *l = Line::default();
    }
    let e = f.evidence(&[]);
    assert_eq!((&e["verdict"], &e["sure"]), (&json!("crash"), &json!(false)), "{e}");
}

#[test]
fn a_height_estimate_that_steps_in_cruise_is_not_a_hard_landing() {
    let mut f = flight(1.0);
    f.altitude = line(88.0, |t| match t {
        t if t < 5.0 => 0.0,
        t if t < 15.0 => 5.0 * (t - 5.0),
        t if t < 30.0 => 50.0,
        t if t < 60.0 => 45.0,
        t => (45.0 - 3.0 * (t - 60.0)).max(0.0),
    });
    assert_eq!(f.evidence(&[])["verdict"], "none");
}
