//! The signals, the notes and the templates behind the Plot and Compare views,
//! through the routes the interface calls.

mod logs_util;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use corvus_core::logs::service::{LogLink, LogService, LogSink};
use corvus_core::logs::{explore, Logs};
use corvus_core::{Core, CoreBuilder, LogsModule, Method, Options, Request};
use logs_util::data_path;
use serde_json::{json, Value};

/// A vehicle that is not there; the folders are all the service needs.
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

fn core(name: &str) -> (Core, PathBuf) {
    let dir = std::env::temp_dir().join(format!("corvus-explore-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let core = CoreBuilder::new(Options::in_dir(&dir))
        .module(LogsModule::new())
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

fn get(core: &Core, path: &str) -> (u16, Value) {
    core.internal_call("GET", path, None)
}

fn post(core: &Core, path: &str, body: Value) -> (u16, Value) {
    core.internal_call("POST", path, body.as_object().cloned())
}

fn numbers(v: &Value) -> Vec<f64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_f64().unwrap_or(f64::NAN))
        .collect()
}

fn signal<'a>(doc: &'a Value, key: &str) -> &'a Value {
    let all = doc["signals"].as_array().unwrap();
    all.iter()
        .find(|s| s["key"] == key)
        .unwrap_or_else(|| panic!("no {key}"))
}

#[test]
fn a_ulog_and_a_recording_share_their_plain_signals() {
    let (core, dir) = core("shared");
    let (status, ulg) = get(&core, "/api/logs/explore?file=clean_quad.ulg");
    assert_eq!(status, 200, "{ulg}");
    let (status, tlog) = get(&core, "/api/logs/explore?kind=tlog&file=clean.tlog");
    assert_eq!(status, 200, "{tlog}");
    assert_eq!(
        (ulg["stack"].as_str(), ulg["kind"].as_str()),
        (Some("PX4"), Some("log"))
    );
    assert_eq!(tlog["kind"], "tlog");
    for key in ["altitude", "roll", "pitch", "voltage"] {
        assert_eq!(signal(&ulg, key)["unit"], signal(&tlog, key)["unit"], "{key}");
        assert_eq!(signal(&ulg, key)["scope"], "all");
    }
    // what each stack measures in its own way is not offered across them
    assert_eq!(signal(&ulg, "vibration")["scope"], "stack");
    assert!(tlog["signals"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["key"] != "vibration"));
    assert_ne!(ulg["id"], tlog["id"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_raw_signal_lies_on_the_time_axis_of_the_review() {
    let (core, dir) = core("raw");
    let (_, doc) = get(&core, "/api/logs/explore?file=clean_quad.ulg");
    let (_, review) = get(&core, "/api/logs/review?file=clean_quad.ulg");
    let plot = signal(&doc, "altitude");
    let series =
        &review["plots"][plot["plot"].as_u64().unwrap() as usize]["series"][plot["series"].as_u64().unwrap() as usize];
    let base = doc["base"].as_i64().unwrap();
    let path = format!("/api/logs/signals?file=clean_quad.ulg&base={base}&keys=vehicle_local_position/z%0Avehicle_attitude/q%5B0%5D%0Anothing/here");
    let (status, raw) = get(&core, &path);
    assert_eq!(status, 200, "{raw}");
    let (x, y) = (numbers(&raw["signals"][0]["x"]), numbers(&raw["signals"][0]["y"]));
    assert!(x.len() > 10);
    let (sx, sy) = (numbers(&series["x"]), numbers(&series["y"]));
    assert!((x[0] - sx[0]).abs() < 0.01 && (x[x.len() - 1] - sx[sx.len() - 1]).abs() < 0.5);
    assert!((y[0] + sy[0]).abs() < 0.05);
    assert!(!numbers(&raw["signals"][1]["y"]).is_empty());
    assert!(numbers(&raw["signals"][2]["y"]).is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_recordings_raw_signal_matches_its_review() {
    let (core, dir) = core("tlograw");
    let (_, doc) = get(&core, "/api/logs/explore?kind=tlog&file=clean.tlog");
    let messages: Vec<&str> = doc["raw"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["name"].as_str())
        .collect();
    assert!(messages.contains(&"ATTITUDE"), "{messages:?}");
    let (status, raw) = get(&core, "/api/logs/signals?kind=tlog&file=clean.tlog&keys=ATTITUDE/roll");
    assert_eq!(status, 200, "{raw}");
    let (_, review) = get(&core, "/api/logs/tlog-review?file=clean.tlog");
    let roll = signal(&doc, "roll");
    let series =
        &review["plots"][roll["plot"].as_u64().unwrap() as usize]["series"][roll["series"].as_u64().unwrap() as usize];
    let (x, y) = (numbers(&raw["signals"][0]["x"]), numbers(&raw["signals"][0]["y"]));
    let (sx, sy) = (numbers(&series["x"]), numbers(&series["y"]));
    assert_eq!(x.len(), sx.len());
    for i in 0..x.len() {
        assert!((x[i] - sx[i]).abs() < 2e-3 && (y[i].to_degrees() - sy[i]).abs() < 1e-3);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn every_log_can_be_explored_without_a_panic() {
    let mut read = 0;
    for entry in std::fs::read_dir(data_path("logs")).unwrap().flatten() {
        let path = entry.path();
        let tlog = path.extension().is_some_and(|e| e == "tlog");
        if !tlog && path.extension().is_none_or(|e| e != "ulg") {
            continue;
        }
        let blob = std::fs::read(&path).unwrap();
        let empty = json!({"plots": [], "armed": []});
        for cut in [blob.len(), blob.len() / 2, blob.len() / 3, 20, 5] {
            let Ok(doc) = explore::describe(&blob[..cut.min(blob.len())], tlog, &empty, 0) else {
                continue;
            };
            read += 1;
            let keys: Vec<String> = doc["raw"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| {
                    let sensor = m["instance"].as_str().map_or(String::new(), |i| format!("#{i}"));
                    Some(format!(
                        "{}{sensor}/{}",
                        m["name"].as_str()?,
                        m["fields"][0][0].as_str()?
                    ))
                })
                .take(explore::MAX_KEYS)
                .collect();
            for line in explore::lines(&blob[..cut.min(blob.len())], tlog, &keys, 0).unwrap() {
                assert!(!line["x"].as_array().unwrap().is_empty(), "{path:?} {}", line["key"]);
            }
        }
    }
    assert!(read > 40, "{read}");
}

#[test]
fn an_uploaded_log_answers_as_the_saved_one() {
    let (core, dir) = core("upload");
    let blob = std::fs::read(data_path("logs/clean_quad.ulg")).unwrap();
    let send = |path: &str, body: &[u8]| {
        let mut req = Request::new(Method::Post, path);
        req.body = body.to_vec();
        let answer = core.dispatch(req);
        (answer.status, answer.json_body().unwrap())
    };
    let (status, doc) = send("/api/logs/explore/upload?name=clean_quad.ulg", &blob);
    assert_eq!(status, 200, "{doc}");
    let (_, saved) = get(&core, "/api/logs/explore?file=clean_quad.ulg");
    assert_eq!(doc, saved);
    let (status, raw) = send("/api/logs/signals/upload?keys=vehicle_local_position/z", &blob);
    assert_eq!(status, 200, "{raw}");
    assert_eq!(send("/api/logs/explore/upload", b"").0, 400);
    assert_eq!(send("/api/logs/signals/upload?keys=a/b", b"not a log").0, 400);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_file_outside_the_folder_is_refused() {
    let (core, dir) = core("outside");
    for path in [
        "/api/logs/explore?file=../routes.json",
        "/api/logs/explore?file=index.json",
        "/api/logs/signals?file=../../logs_service.rs&keys=a/b",
        "/api/logs/signals?file=clean_quad.ulg",
        "/api/logs/signals?file=clean_quad.ulg&keys=nofield",
        "/api/logs/explore",
    ] {
        let (status, body) = get(&core, path);
        assert!(status == 400 || status == 404, "{path}: {status} {body}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

const LOG: &str = "0123456789abcdef0123456789abcdef01234567";

fn notes(core: &Core) -> Value {
    get(core, &format!("/api/logs/notes?id={LOG}")).1["notes"].clone()
}

#[test]
fn notes_are_kept_changed_and_removed() {
    let (core, dir) = core("notes");
    assert_eq!(notes(&core), json!([]));
    let add = |note: Value| {
        post(
            &core,
            "/api/logs/notes",
            json!({"id": LOG, "log": "a.ulg", "note": note}),
        )
    };
    assert_eq!(add(json!({"from": 44.0, "text": " Vibration rises "})).0, 200);
    let (_, body) = add(json!({"from": 20.0, "to": 12.0, "text": "Hover"}));
    // in the order of the flight, a stretch the right way round
    assert_eq!(
        body["notes"],
        json!([{"id": 2, "from": 12.0, "to": 20.0, "text": "Hover"},
               {"id": 1, "from": 44.0, "to": 44.0, "text": "Vibration rises"}])
    );
    add(json!({"id": 1, "from": 45.0, "text": "Vibration peaks"}));
    assert_eq!(notes(&core)[1]["text"], "Vibration peaks");
    post(&core, "/api/logs/notes", json!({"id": LOG, "remove": 2}));
    assert_eq!(notes(&core).as_array().unwrap().len(), 1);
    assert_eq!(add(json!({"from": 1.0, "text": "  "})).0, 400);
    assert_eq!(add(json!({"text": "when?"})).0, 400);
    assert_eq!(get(&core, "/api/logs/notes?id=../../config").0, 400);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_damaged_notes_file_is_put_aside_not_lost() {
    let (core, dir) = core("damaged");
    let file = |p: &Path| p.join("log-notes").join(format!("{LOG}.json"));
    let path = file(core.paths().home());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "{\"notes\": [").unwrap();
    assert_eq!(notes(&core), json!([]));
    post(
        &core,
        "/api/logs/notes",
        json!({"id": LOG, "note": {"from": 1.0, "text": "new"}}),
    );
    assert_eq!(notes(&core).as_array().unwrap().len(), 1);
    assert_eq!(
        std::fs::read_to_string(path.with_extension("damaged")).unwrap(),
        "{\"notes\": ["
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_template_is_saved_replaced_and_removed() {
    let (core, dir) = core("templates");
    let save = |body: Value| post(&core, "/api/logs/templates", body);
    assert_eq!(
        save(json!({"name": "Vibration check", "signals": ["vibration", "throttle"]})).0,
        200
    );
    save(json!({"name": "Vibration check", "signals": ["vibration"]}));
    let (_, body) = get(&core, "/api/logs/templates");
    assert_eq!(
        body["templates"],
        json!([{"name": "Vibration check", "signals": ["vibration"]}])
    );
    assert_eq!(save(json!({"name": "", "signals": ["roll"]})).0, 400);
    assert_eq!(save(json!({"name": "Empty", "signals": []})).0, 400);
    save(json!({"remove": "Vibration check"}));
    assert_eq!(get(&core, "/api/logs/templates").1["templates"], json!([]));
    let _ = std::fs::remove_dir_all(dir);
}
