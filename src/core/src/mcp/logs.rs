//! The tools about flight logs: which there are, what stands out, parts of one,
//! several against each other, how a flight ended, showing it on the Analysis
//! page, the templates and notes there, and the logs still on the vehicle.
//!
//! None of them needs a vehicle but the last two, and none can erase a log.

use std::time::Duration;

use serde_json::{json, Value};

use super::engine::{obj, req_str, McpService, ToolError};
use super::more::{err, ToolResult};
use super::tools::{fmt, pick, tool, Run, Tool};
use crate::json::Map;
use crate::logs::{explore, localtime, notes, service::BUSY_STATES};

/// The names of the tools here, in the order a client lists them.
pub const NAMES: [&str; 17] = [
    "list_flight_logs",
    "summarize_flight_logs",
    "review_flight_log",
    "list_log_signals",
    "read_log_signals",
    "read_log_messages",
    "read_log_parameters",
    "compare_flight_logs",
    "find_crash_cause",
    "show_flight_logs",
    "list_plot_templates",
    "save_plot_template",
    "delete_plot_template",
    "add_log_note",
    "remove_log_note",
    "list_vehicle_logs",
    "download_vehicle_logs",
];

/// How long a tool waits for the vehicle's list. The operator's question may
/// have used most of the minute a client gives a call.
const LIST_WAIT: Duration = Duration::from_secs(10);
const LIST_POLL: Duration = Duration::from_millis(300);
const VEHICLE_LOGS: usize = 60;
const DOWNLOADS: usize = 10;

fn post(svc: &McpService, path: &str, body: Value) -> ToolResult {
    svc.api("POST", path, Some(obj(body)), None)
}

fn window(svc: &McpService) -> Result<(), ToolError> {
    if svc.window_open() {
        Ok(())
    } else {
        Err(err("No Corvus window is open."))
    }
}

fn names(args: &Map, key: &str) -> String {
    let all = args.get(key).and_then(Value::as_array).into_iter().flatten();
    let all: Vec<&str> = all.filter_map(Value::as_str).collect();
    all.join(", ").chars().take(200).collect()
}

/// The signals of a template as the views write them.
fn save_template(svc: &McpService, args: &Map) -> ToolResult {
    let name = req_str(args, "name")?;
    let mut signals = Vec::new();
    for key in args.get("signals").and_then(Value::as_array).into_iter().flatten() {
        let key = key.as_str().unwrap_or("").trim();
        match explore::written_key(key) {
            Some(k) => signals.push(k),
            None => {
                let plain: Vec<&str> = explore::plain_keys().map(|k| k.0).collect();
                return Err(err(format!(
                    "{key} is no signal. Use one of {}, or the key of a raw signal from list_log_signals.",
                    plain.join(", ")
                )));
            }
        }
    }
    let mut body = pick(args, &["description"]);
    body.insert("name".into(), name.as_str().into());
    body.insert("signals".into(), json!(signals));
    body.insert(
        "create".into(),
        (args.get("replace") != Some(&Value::Bool(true))).into(),
    );
    if args.contains_key("from") || args.contains_key("to") {
        body.insert("window".into(), Value::Object(pick(args, &["from", "to", "around"])));
    }
    let reply = svc.api("POST", "/api/logs/templates", Some(body), None)?;
    let saved = reply["templates"]
        .as_array()
        .and_then(|t| t.iter().find(|t| t["name"] == name));
    Ok(json!({"saved": saved}))
}

fn delete_template(svc: &McpService, args: &Map) -> ToolResult {
    let name = req_str(args, "name")?;
    let all = svc.api("GET", "/api/logs/templates", None, None)?;
    let known = all["templates"]
        .as_array()
        .is_some_and(|t| t.iter().any(|t| t["name"] == name));
    if !known {
        return Err(err(format!("There is no template called {name}.")));
    }
    post(svc, "/api/logs/templates", json!({"remove": name}))?;
    Ok(json!({"deleted": name}))
}

fn show(svc: &McpService, args: &Map) -> ToolResult {
    window(svc)?;
    let keys = ["files", "view", "signals", "template", "from", "to", "around"];
    svc.api("POST", "/api/logs/show", Some(pick(args, &keys)), None)
}

/// The vehicle's list, asked for anew; what was heard of it when that takes long.
fn vehicle_logs(svc: &McpService) -> ToolResult {
    let status = svc.api("GET", "/api/logs/status", None, None)?;
    if !BUSY_STATES.contains(&status["state"].as_str().unwrap_or("")) {
        post(svc, "/api/logs/refresh", json!({}))?;
    }
    let began = std::time::Instant::now();
    loop {
        let status = svc.api("GET", "/api/logs/status", None, None)?;
        if status["state"] != "listing" || began.elapsed() >= LIST_WAIT || svc.closing() {
            return Ok(status);
        }
        std::thread::sleep(LIST_POLL);
    }
}

fn list_vehicle(svc: &McpService, _args: &Map) -> ToolResult {
    let status = vehicle_logs(svc)?;
    let all = status["logs"].as_array().cloned().unwrap_or_default();
    let rows: Vec<Value> = all
        .iter()
        .take(VEHICLE_LOGS)
        .map(|l| {
            let at = l["utc"].as_i64().filter(|t| *t > 0).and_then(localtime::localtime);
            json!({
                "id": l["id"], "date": at.map(|t| t.full()),
                "size_mb": (l["size"].as_f64().unwrap_or(0.0) / 1e5).round() / 10.0,
                "file": l["file_name"].as_str().filter(|f| !f.is_empty()),
            })
        })
        .collect();
    Ok(
        json!({"logs": rows, "total": all.len(), "state": status["state"], "message": status["message"],
              "hint": "file is set on those that are on this computer already"}),
    )
}

fn download(svc: &McpService, args: &Map) -> ToolResult {
    let mut ids: Vec<Value> = args.get("ids").and_then(Value::as_array).cloned().unwrap_or_default();
    if ids.is_empty() {
        let n = args.get("newest").and_then(Value::as_u64).unwrap_or(0);
        let n = usize::try_from(n).unwrap_or(DOWNLOADS).min(DOWNLOADS);
        if n == 0 {
            return Err(err(
                "Name the ids from list_vehicle_logs, or say how many of the newest.",
            ));
        }
        let mut all = vehicle_logs(svc)?["logs"].as_array().cloned().unwrap_or_default();
        all.sort_by_key(|l| std::cmp::Reverse((l["utc"].as_i64(), l["id"].as_i64())));
        let missing = all.iter().filter(|l| l["downloaded"] != true).take(n);
        ids = missing.map(|l| l["id"].clone()).collect();
        if ids.is_empty() {
            return Err(err("The vehicle listed no log that is not on this computer already."));
        }
    }
    if ids.len() > DOWNLOADS {
        return Err(err(format!("At most {DOWNLOADS} logs at once.")));
    }
    let reply = post(svc, "/api/logs/download", json!({"ids": ids}))?;
    Ok(json!({"state": reply["state"], "ids": ids,
              "hint": "This runs on by itself and can take minutes. list_flight_logs shows how far it is and the files that arrived."}))
}

/// A log by name.
fn file() -> Value {
    json!({"type": "string", "description": "A file name from list_flight_logs, or latest for the newest finished one"})
}

fn files(least: usize) -> Value {
    json!({"type": "array", "items": {"type": "string"}, "minItems": least, "maxItems": 4,
           "description": "File names from list_flight_logs"})
}

fn signals(what: &str) -> Value {
    json!({"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 8, "description": what})
}

fn around() -> Value {
    json!({"type": "string", "enum": notes::MOMENTS,
           "description": "Count from and to from this moment of the flight, negative before it. Without it they are seconds of the log"})
}

fn seconds(what: &str) -> Value {
    json!({"type": "number", "description": what})
}

fn offset() -> Value {
    json!({"type": "integer", "minimum": 0, "description": "next_offset of the answer before, for the rest"})
}

fn with(parts: &[(&str, Value)]) -> Map {
    parts.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect()
}

pub(super) fn tools() -> Vec<Tool> {
    let kind = || {
        json!({"type": "string", "enum": ["all", "log", "tlog"], "default": "all",
                         "description": "log is what the autopilot wrote, tlog what Corvus recorded from the link"})
    };
    let from = || seconds("Start, seconds");
    let to = || seconds("End, seconds");
    let plain = explore::plain_keys().map(|k| k.0).collect::<Vec<_>>().join(", ");
    vec![
        tool("list_flight_logs", "logs", "List the flight logs",
            "The flight logs and link recordings on this computer, the newest first, with their dates and sizes, which one is still being recorded, and how far a download from the vehicle is. Works without a vehicle. It opens none of them: use summarize_flight_logs for what happened in them.",
            with(&[("kind", kind()), ("text", json!({"type": "string", "description": "Only names with this in them"})),
                   ("limit", json!({"type": "integer", "minimum": 1, "maximum": 100, "default": 30})), ("offset", offset())]), &[],
            Run::Post("/api/logs/catalog", Some(|a| pick(a, &["kind", "text", "limit", "offset"]))),
            |_| Some("list the flight logs".into()), false, true),
        tool("summarize_flight_logs", "logs", "Summarize flight logs",
            "Opens several logs and gives a line of numbers for each: how long it was armed, height, speed, modes, problems, how the flight ended, and interest, a score with the reasons for it. Use it to find the last flights, the most interesting ones or the one that crashed. Without files it takes the newest. A log and a recording of the same flight are marked. Logs under unread did not fit into the time: ask for them again.",
            with(&[("files", json!({"type": "array", "items": {"type": "string"}, "maxItems": 20})),
                   ("newest", json!({"type": "integer", "minimum": 1, "maximum": 20, "default": 10, "description": "How many, when no files are named"})),
                   ("kind", kind()), ("offset", json!({"type": "integer", "minimum": 0, "description": "Leave out this many of the newest"}))]), &[],
            Run::Post("/api/logs/digest", Some(|a| pick(a, &["files", "newest", "kind", "offset"]))),
            |a| Some(match names(a, "files").as_str() {
                "" => "summarize the newest flight logs".into(),
                n => format!("summarize {n}"),
            }), false, true),
        tool("review_flight_log", "logs", "Review a flight log",
            "What Flight Review says about one log: the findings with their explanations and times, the flight modes, when it was armed, the moments start, takeoff, impact and end in seconds of the log, how it ended, and the operator's notes.",
            with(&[("file", file()), ("offset", offset())]), &["file"],
            Run::Post("/api/logs/overview", Some(|a| pick(a, &["file", "offset"]))),
            |a| Some(format!("review {}", fmt(a.get("file")))), false, true),
        tool("list_log_signals", "logs", "Signals of a flight log",
            "The signals a log holds. Without text: the plain ones, which mean the same in every log, and the raw messages. With text: every signal whose name has all these words, raw ones as message/field, for example battery voltage or IMU GyrX.",
            with(&[("file", file()), ("text", json!({"type": "string"})), ("offset", offset())]), &["file"],
            Run::Post("/api/logs/find", Some(|a| pick(a, &["file", "text", "offset"]))),
            |a| Some(format!("list the signals of {}", fmt(a.get("file")))), false, true),
        tool("read_log_signals", "logs", "Read signals of a flight log",
            &format!("The values of up to 8 signals of one log, for all of it or from one second to another: lowest and highest with their times, average, first and last, and some points as [second, value]. The statistics are over every sample; the points are thinned so that spikes stay. above or below asks when a signal was past a limit. Plain signals: {plain}. They come from the review's plots; thinned says that a raw signal has more samples."),
            with(&[("file", file()), ("signals", signals("Plain names, or keys from list_log_signals")),
                   ("from", from()), ("to", to()), ("around", around()),
                   ("points", json!({"type": "integer", "minimum": 0, "maximum": 400, "default": 40, "description": "Points per signal, at most 400 for all together, 0 for none"})),
                   ("above", json!({"type": "number", "description": "List the stretches above this value"})),
                   ("below", json!({"type": "number", "description": "List the stretches below this value"}))]), &["file", "signals"],
            Run::Post("/api/logs/read", Some(|a| pick(a, &["file", "signals", "from", "to", "around", "points", "above", "below"]))),
            |a| Some(format!("read {} from {}", names(a, "signals"), fmt(a.get("file")))), false, true),
        tool("read_log_messages", "logs", "Messages of a flight log",
            "What the autopilot wrote during a flight, as [second, level, text].",
            with(&[("file", file()), ("text", json!({"type": "string", "description": "Only messages with this in them"})),
                   ("problems_only", json!({"type": "boolean", "default": false, "description": "Only warnings and errors"})),
                   ("from", from()), ("to", to()), ("around", around()), ("offset", offset())]), &["file"],
            Run::Post("/api/logs/messages", Some(|a| pick(a, &["file", "text", "problems_only", "from", "to", "around", "offset"]))),
            |a| Some(format!("read the messages of {}", fmt(a.get("file")))), false, true),
        tool("read_log_parameters", "logs", "Parameters of a flight log",
            "The parameters the vehicle flew with, from its log. These are the values of that flight, not of the vehicle now.",
            with(&[("file", file()), ("text", json!({"type": "string", "description": "Only names with this in them, such as BAT or MPC_"})), ("offset", offset())]), &["file"],
            Run::Post("/api/logs/params", Some(|a| pick(a, &["file", "text", "offset"]))),
            |a| Some(format!("read the parameters of {}", fmt(a.get("file")))), false, true),
        tool("compare_flight_logs", "logs", "Compare flight logs",
            "Two to four logs against each other: how each ended and its problems, the numbers of the flights side by side, the parameters that were changed between them, and, when signals are named, their statistics in each log. from and to are seconds from takeoff, so they mean the same part of every flight. What two autopilots measure differently is left out.",
            with(&[("files", files(2)), ("signals", signals("Also compare these")),
                   ("from", seconds("Start, seconds from takeoff")), ("to", seconds("End, seconds from takeoff")),
                   ("offset", json!({"type": "integer", "minimum": 0, "description": "next_offset of the changed parameters"}))]), &["files"],
            Run::Post("/api/logs/compare", Some(|a| pick(a, &["files", "signals", "from", "to", "offset"]))),
            |a| Some(format!("compare {}", names(a, "files"))), false, true),
        tool("find_crash_cause", "logs", "How a flight ended",
            "Whether a log shows a crash, and what led to it. verdict is crash, hard_landing, ends_in_flight (the log stops in the air), none, never_flew or unknown; t is the second it is about. evidence is why. leads are what may have caused it, the earliest first: what left its normal course first is usually nearer to the cause than what came after. timeline and before show the last seconds, show the signals worth a look. It is evidence, not proof: check the leads with read_log_signals.",
            with(&[("file", file())]), &["file"],
            Run::Post("/api/logs/crash", Some(|a| pick(a, &["file"]))),
            |a| Some(format!("look for a crash in {}", fmt(a.get("file")))), false, true),
        tool("show_flight_logs", "logs", "Show flight logs",
            "Opens logs on the Analysis page of the operator's window: the review, the Plot view with the signals you name, or the Compare view for two to four logs. from and to zoom to a part of the flight; in Compare they are seconds from takeoff. A template brings its own signals and time. Use it to show what an answer is about.",
            with(&[("files", files(1)),
                   ("view", json!({"type": "string", "enum": ["review", "plot", "compare"], "description": "Left out: compare for several logs, plot when signals are named, else review"})),
                   ("signals", signals("Plain names, or keys from list_log_signals")),
                   ("template", json!({"type": "string", "description": "A name from list_plot_templates"})),
                   ("from", from()), ("to", to()), ("around", around())]), &["files"],
            Run::Built(show),
            |a| Some(format!("show {}", names(a, "files"))), false, true),
        tool("list_plot_templates", "logs", "Plot templates",
            "The templates for the Plot and Compare views: a name, the signals, and where given a description and the part of the flight.",
            Map::new(), &[],
            Run::Get("/api/logs/templates", None),
            |_| Some("list the plot templates".into()), false, true),
        tool("save_plot_template", "logs_write", "Save a plot template",
            "Saves signals, and if wanted a part of the flight, under a name the operator can pick in Plot and Compare for any log. The part is from and to in seconds around takeoff, start, impact or end, for example from -10 to 5 around impact. A name that is taken is refused unless replace is true.",
            with(&[("name", json!({"type": "string", "maxLength": 60})),
                   ("signals", json!({"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 16, "description": "Plain names, or keys from list_log_signals. Plain ones work for every log"})),
                   ("description", json!({"type": "string", "maxLength": 300, "description": "What it is for"})),
                   ("from", from()), ("to", to()),
                   ("around", json!({"type": "string", "enum": notes::MOMENTS, "default": "takeoff"})),
                   ("replace", json!({"type": "boolean", "default": false}))]), &["name", "signals"],
            Run::Built(save_template),
            |a| Some(format!("save the plot template {} with {}", fmt(a.get("name")), names(a, "signals"))), false, false),
        tool("delete_plot_template", "logs_write", "Delete a plot template",
            "Deletes a template from list_plot_templates.",
            with(&[("name", json!({"type": "string"}))]), &["name"],
            Run::Built(delete_template),
            |a| Some(format!("delete the plot template {}", fmt(a.get("name")))), false, false),
        tool("add_log_note", "logs_write", "Write a note on a log",
            "Puts a note at a moment or a stretch of a log. It stands on every plot of it and in the PDF.",
            with(&[("file", file()), ("text", json!({"type": "string", "maxLength": 500})),
                   ("from", seconds("When, seconds")), ("to", seconds("End of a stretch, seconds")), ("around", around())]), &["file", "text", "from"],
            Run::Post("/api/logs/note", Some(|a| pick(a, &["file", "text", "from", "to", "around"]))),
            |a| Some(format!("write on {}: {}", fmt(a.get("file")), fmt(a.get("text")).chars().take(200).collect::<String>())), false, false),
        tool("remove_log_note", "logs_write", "Remove a note from a log",
            "Removes one note, by its id from review_flight_log.",
            with(&[("file", file()), ("id", json!({"type": "integer"}))]), &["file", "id"],
            Run::Post("/api/logs/note", Some(|a| obj(json!({"file": a.get("file"), "remove": a.get("id").and_then(Value::as_f64).map(|n| n as i64).unwrap_or(-1)})))),
            |a| Some(format!("remove note {} from {}", fmt(a.get("id")), fmt(a.get("file")))), false, false),
        tool("list_vehicle_logs", "logs_download", "Logs on the vehicle",
            "Asks the connected vehicle which logs it holds, with ids, dates and sizes. They have to be downloaded before they can be read.",
            Map::new(), &[],
            Run::Built(list_vehicle),
            |_| Some("list the logs on the vehicle".into()), false, true),
        tool("download_vehicle_logs", "logs_download", "Download logs from the vehicle",
            "Starts downloading logs from the vehicle to this computer, by their ids or the newest ones that are not here yet. It answers at once; the download goes on and can take minutes over a radio link.",
            with(&[("ids", json!({"type": "array", "items": {"type": "integer"}, "maxItems": 10})),
                   ("newest", json!({"type": "integer", "minimum": 1, "maximum": 10}))]), &[],
            Run::Built(download),
            |a| Some(match a.get("ids").and_then(Value::as_array).filter(|i| !i.is_empty()) {
                Some(ids) => {
                    let ids: Vec<String> = ids.iter().map(|i| fmt(Some(i))).collect();
                    format!("download log {} from the vehicle", ids.join(", ").chars().take(200).collect::<String>())
                }
                None => format!("download the newest logs from the vehicle, {} at most", a.get("newest").map_or_else(|| "1".into(), |n| fmt(Some(n)))),
            }), false, false),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_and_the_names_agree_and_none_can_erase() {
        let list = tools();
        assert_eq!(list.iter().map(|t| t.name).collect::<Vec<_>>(), NAMES);
        for t in list {
            assert!(super::super::settings::permission(t.permission).is_some(), "{}", t.name);
            assert!(t.required.iter().all(|r| t.properties.contains_key(*r)), "{}", t.name);
            assert!((t.summary)(&Map::new()).is_some(), "{}", t.name);
            assert!(!t.vehicle, "{} is about files, not a vehicle", t.name);
            assert!(
                !t.description.contains('\u{2014}') && !t.description.contains(" - "),
                "{}",
                t.name
            );
            assert!(t.description.chars().count() <= 1000, "{}", t.name);
            if let Run::Post(path, _) | Run::Get(path, _) = t.run {
                assert!(!path.contains("erase"), "{}", t.name);
            }
        }
    }
}
