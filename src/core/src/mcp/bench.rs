//! The tools for the workbench: what the setup pages show, calibration, autotune,
//! the motors, RTK, Remote ID, the telemetry radio, and the two shells.
//!
//! Parameters are changed with `set_parameter` and nothing here writes one behind
//! its back. Every tool acts on the vehicle that is flown, as the pages do. What
//! drives a motor is a permission of its own, and so are the shells: a command
//! there can do anything, so the operator reads it whole before it runs.

use serde_json::{json, Value};

use super::engine::{num, obj, req_str, McpService, ToolError};
use super::more::{err, ToolResult};
use super::tools::{fmt, get, pick, tool, Run, Tool};
use crate::json::Map;
use crate::peripherals::rtk::config as rtk;
use crate::protocol::remote_id;
use crate::protocol::setup::MOTOR_TEST_MAX_DURATION_S;
use crate::vehicle::SHELL_LINE_MAX;

/// The names of the tools here, in the order a client lists them.
pub const NAMES: [&str; 11] = [
    "get_setup_page",
    "calibrate",
    "set_autotune",
    "assign_motor",
    "reboot_vehicle",
    "set_rtk",
    "set_remote_id",
    "configure_radio",
    "test_motor",
    "run_companion_command",
    "run_vehicle_shell",
];

/// The pages of `get_setup_page` and the endpoint behind each.
const PAGES: [(&str, &str); 11] = [
    ("overview", "/api/first-setup"),
    ("safety", "/api/safety"),
    ("battery", "/api/battery"),
    ("tuning", "/api/tuning"),
    ("motors", "/api/motors"),
    ("rc", "/api/rc"),
    ("mounting", "/api/mounting"),
    ("calibration", "/api/calibrate/status"),
    ("remote_id", "/api/remoteid"),
    ("rtk", "/api/rtk/status"),
    ("radio", "/api/sik/status"),
];

/// ESC calibration is not one of them: it runs the motors, and somebody has to
/// plug the battery in while it does.
const CALIBRATIONS: [&str; 7] = ["gyro", "compass", "baro", "accel", "level", "accel_quick", "airspeed"];
const POSITIONS: [&str; 6] = ["level", "left", "right", "nosedown", "noseup", "back"];
const FIELDS_MAX: usize = 120;
const OPTIONS_MAX: usize = 60;
/// The longest command: it has to stand whole in the question.
const COMMAND_MAX: usize = 400;
const DIRECTORY_MAX: usize = 120;

// ---------------------------------------------------------- setup pages

fn same_number(a: &Value, b: &Value) -> bool {
    matches!((a.as_f64(), b.as_f64()), (Some(a), Some(b)) if (a - b).abs() < 1e-6)
}

/// Every parameter a page shows, wherever it stands, once. With `full` also what
/// it may be.
fn collect(v: &Value, full: bool, words: &[String], out: &mut Vec<Map>) {
    match v {
        Value::Array(l) => l.iter().for_each(|x| collect(x, full, words, out)),
        Value::Object(o) => {
            let param = o.get("param").and_then(Value::as_str).unwrap_or("");
            let shown = o.contains_key("value") && o.get("present") != Some(&json!(false));
            let known = out.iter().any(|f| f.get("param") == Some(&json!(param)));
            let hay = format!("{param} {}", o.get("label").and_then(Value::as_str).unwrap_or("")).to_lowercase();
            if !param.is_empty() && shown && !known && words.iter().all(|w| hay.contains(w)) {
                let mut row = pick(o, &["param", "label", "value", "unit", "motor", "function"]);
                let options = o.get("options").and_then(Value::as_array);
                let options = options.map(Vec::as_slice).unwrap_or_default();
                if let Some(now) = options.iter().find(|x| same_number(&x["value"], &o["value"])) {
                    row.insert("means".into(), now["label"].clone());
                }
                if full {
                    row.extend(pick(o, &["min", "max", "hint"]));
                    let list: Map = options
                        .iter()
                        .take(OPTIONS_MAX)
                        .map(|x| (fmt(x.get("value")), x["label"].clone()))
                        .collect();
                    if !list.is_empty() {
                        row.insert("options".into(), Value::Object(list));
                    }
                }
                row.retain(|_, v| !v.is_null() && v != "");
                out.push(row);
            }
            for (k, x) in o {
                if k != "options" {
                    collect(x, full, words, out);
                }
            }
        }
        _ => {}
    }
}

/// What a page says besides its parameters.
fn about(page: &str, reply: &Value, svc: &McpService) -> Map {
    let Some(o) = reply.as_object() else { return Map::new() };
    match page {
        "overview" => pick(o, &["stack", "vehicle", "needs_setup", "reasons", "facts"]),
        "battery" => pick(o, &["pack"]),
        "motors" => {
            let mut out = pick(o, &["airframe_label", "rotor_count", "max_motors"]);
            let outputs = o.get("outputs").and_then(Value::as_array).into_iter().flatten();
            let outputs: Vec<Value> = outputs
                .filter_map(Value::as_object)
                .map(|p| Value::Object(pick(p, &["bank", "pin", "function", "motor"])))
                .collect();
            out.insert("outputs".into(), json!(outputs));
            out
        }
        "rc" => {
            let mut out = pick(o, &["assignments"]);
            let state = svc.api("GET", "/api/state", None, None).unwrap_or_default();
            out.insert("channels_us".into(), state["rc_channels"].clone());
            out
        }
        "calibration" => {
            let mut out = pick(o, &["calibration", "messages"]);
            let caps = svc
                .api("GET", "/api/mavlink/capabilities", None, None)
                .unwrap_or_default();
            let possible = caps["calibrations"].as_array().into_iter().flatten();
            let possible: Vec<&Value> = possible
                .filter(|c| c.as_str().is_some_and(|c| CALIBRATIONS.contains(&c)))
                .collect();
            out.insert("possible".into(), json!(possible));
            out
        }
        "remote_id" => {
            let mut out = pick(o, &["identity", "findings", "status", "suggested_ua_type"]);
            // The registration of a person stays here; that there is one is enough to help.
            if let Some(id) = out.get_mut("identity").and_then(|i| i.get_mut("operator_id")) {
                let set = id["operator_id"].as_str().is_some_and(|t| !t.is_empty());
                *id = json!({"set": set});
            }
            out
        }
        "rtk" => {
            let mut out = o.clone();
            for k in ["defaults", "messages"] {
                out.shift_remove(k);
            }
            if let Some(n) = out
                .get_mut("settings")
                .and_then(|s| s.get_mut("ntrip"))
                .and_then(Value::as_object_mut)
            {
                n.shift_remove("password");
            }
            out
        }
        "radio" => {
            let mut out = pick(
                o,
                &["ports", "link_device", "transport", "can_configure", "blocked_reason"],
            );
            let registers = o["schema"]["registers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_object);
            let registers: Vec<Value> = registers
                .map(|r| {
                    Value::Object(pick(
                        r,
                        &["name", "label", "min", "max", "options", "must_match", "read_only"],
                    ))
                })
                .collect();
            out.insert("registers".into(), json!(registers));
            out
        }
        _ => Map::new(),
    }
}

fn setup_page(svc: &McpService, args: &Map) -> ToolResult {
    let page = req_str(args, "page")?;
    let Some((_, path)) = PAGES.iter().find(|p| p.0 == page) else {
        let names: Vec<&str> = PAGES.iter().map(|p| p.0).collect();
        return Err(err(format!("page is one of {}", names.join(", "))));
    };
    let reply = svc.api("GET", path, None, None)?;
    let text = args.get("text").and_then(Value::as_str).unwrap_or("").to_lowercase();
    let words: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    let mut fields = Vec::new();
    collect(&reply, !words.is_empty(), &words, &mut fields);
    let total = fields.len();
    fields.truncate(FIELDS_MAX);
    let mut out = obj(json!({"page": page}));
    if let Some(on) = reply.get("connected") {
        out.insert("connected".into(), on.clone());
    }
    if let Some(e) = reply.get("error").filter(|e| !e.is_null() && **e != "") {
        out.insert("error".into(), e.clone());
    }
    out.extend(about(&page, &reply, svc));
    if total > 0 {
        out.insert("parameters".into(), json!(fields));
    }
    if total > FIELDS_MAX {
        out.insert("left_out".into(), json!(total - FIELDS_MAX));
    }
    Ok(Value::Object(out))
}

// ---------------------------------------------------------- calibration

pub(super) fn is_cancel(args: &Map) -> bool {
    get(args, "cancel") == json!(true)
}

fn calibrate(svc: &McpService, args: &Map) -> ToolResult {
    if is_cancel(args) {
        svc.api("POST", "/api/calibrate/cancel", None, None)?;
        svc.set_calibrating(false);
        return Ok(json!({"cancelled": true}));
    }
    match (args.contains_key("type"), args.contains_key("position")) {
        (true, false) => {
            let kind = req_str(args, "type")?;
            if !CALIBRATIONS.contains(&kind.as_str()) {
                return Err(err(format!("type is one of {}", CALIBRATIONS.join(", "))));
            }
            svc.api("POST", "/api/calibrate", Some(obj(json!({"type": kind}))), None)?;
            svc.set_calibrating(true);
            Ok(json!({"started": kind,
                      "hint": "Tell the operator what to do with the vehicle. get_setup_page with page calibration shows what the autopilot says, also when it is done or failed."}))
        }
        (false, true) => {
            let at = req_str(args, "position")?;
            svc.api(
                "POST",
                "/api/calibrate/position",
                Some(obj(json!({"position": at}))),
                None,
            )?;
            Ok(json!({"confirmed": at}))
        }
        _ => Err(err("Name a type to start, a position to confirm, or cancel.")),
    }
}

fn autotune(svc: &McpService, args: &Map) -> ToolResult {
    let on = get(args, "on") != json!(false);
    svc.api(
        "POST",
        "/api/autotune",
        Some(obj(json!({"axis": "all", "enabled": on}))),
        None,
    )?;
    Ok(json!({"autotune": if on { "started" } else { "stopped" }}))
}

// --------------------------------------------------------------- motors

fn whole(args: &Map, key: &str) -> Result<i64, ToolError> {
    let n = args.get(key).and_then(Value::as_i64);
    n.ok_or_else(|| err(format!("{key} must be a whole number")))
}

fn assign(svc: &McpService, args: &Map) -> ToolResult {
    let mut body = obj(json!({"motor": whole(args, "motor")?}));
    if get(args, "none") == json!(true) {
        body.insert("output".into(), Value::Null);
    } else {
        body.insert("bank".into(), json!(req_str(args, "bank")?));
        body.insert("pin".into(), json!(whole(args, "pin")?));
    }
    let reply = svc.api("POST", "/api/motors/assign", Some(body), None)?;
    Ok(json!({"written": reply["writes"]}))
}

fn reboot(svc: &McpService, _args: &Map) -> ToolResult {
    svc.api("POST", "/api/mavlink/reboot", None, None)?;
    Ok(json!({"restarting": true}))
}

pub(super) fn is_motor_stop(args: &Map) -> bool {
    get(args, "stop") == json!(true)
}

fn motor_values(args: &Map) -> Result<(i64, f64, f64), ToolError> {
    let motor = whole(args, "motor")?;
    let throttle = num(args, "throttle_percent", Some(10.0))?;
    let seconds = num(args, "seconds", Some(2.0))?;
    if !(1..=16).contains(&motor) {
        return Err(err("motor is from 1 to 16"));
    }
    if !(0.0..=100.0).contains(&throttle) {
        return Err(err("throttle_percent is from 0 to 100"));
    }
    if !(0.1..=MOTOR_TEST_MAX_DURATION_S).contains(&seconds) {
        return Err(err(format!("seconds is from 0.1 to {MOTOR_TEST_MAX_DURATION_S}")));
    }
    Ok((motor, throttle, seconds))
}

fn test_motor(svc: &McpService, args: &Map) -> ToolResult {
    if is_motor_stop(args) {
        svc.api("POST", "/api/motors/test/stop", None, None)?;
        return Ok(json!({"stopped": true}));
    }
    let (motor, throttle, seconds) = motor_values(args)?;
    let body = obj(json!({"motor": motor, "throttle": throttle, "duration": seconds}));
    svc.motor_test_until(seconds);
    svc.api("POST", "/api/motors/test", Some(body), None)?;
    Ok(json!({"motor": motor, "throttle_percent": throttle, "seconds": seconds}))
}

// ------------------------------------------------- RTK, Remote ID, radio

/// Where a flat argument stands in the settings of the RTK page.
const RTK: [(&str, &str, &str); 15] = [
    ("enabled", "", "enabled"),
    ("source", "", "source"),
    ("device", "", "device"),
    ("baud", "", "baud"),
    ("mode", "", "mode"),
    ("survey_accuracy_m", "", "survey_accuracy"),
    ("survey_seconds", "", "survey_duration"),
    ("latitude", "fixed", "latitude"),
    ("longitude", "fixed", "longitude"),
    ("altitude_m", "fixed", "altitude"),
    ("accuracy_m", "fixed", "accuracy"),
    ("ntrip_host", "ntrip", "host"),
    ("ntrip_port", "ntrip", "port"),
    ("ntrip_mountpoint", "ntrip", "mountpoint"),
    ("ntrip_username", "ntrip", "username"),
];

/// The same for the identity of Remote ID.
const REMOTE_ID: [(&str, &str, &str); 14] = [
    ("enabled", "", "enabled"),
    ("region", "", "region"),
    ("id_type", "basic_id", "id_type"),
    ("ua_type", "basic_id", "ua_type"),
    ("uas_id", "basic_id", "uas_id"),
    ("operator_id", "operator_id", "operator_id"),
    ("description_type", "self_id", "description_type"),
    ("description", "self_id", "description"),
    ("operator_location_type", "system", "operator_location_type"),
    ("operator_latitude", "system", "operator_latitude"),
    ("operator_longitude", "system", "operator_longitude"),
    ("classification_type", "system", "classification_type"),
    ("category_eu", "system", "category_eu"),
    ("class_eu", "system", "class_eu"),
];

/// `stored` with the arguments put where `places` says. `clean` is what the
/// station makes of it, and what it would change by itself is refused by name.
fn filled(args: &Map, places: &[(&str, &str, &str)], mut stored: Value, clean: impl Fn(&Value) -> Value) -> ToolResult {
    let mut given = 0;
    for (arg, block, key) in places {
        let Some(v) = args.get(*arg) else { continue };
        given += 1;
        if block.is_empty() {
            stored[*key] = v.clone();
        } else {
            stored[*block][*key] = v.clone();
        }
    }
    if given == 0 {
        return Err(err("Say what to change."));
    }
    let made = clean(&stored);
    for (arg, block, key) in places {
        let Some(v) = args.get(*arg) else { continue };
        let kept = if block.is_empty() {
            &made[*key]
        } else {
            &made[*block][*key]
        };
        let same = match (kept.as_f64(), v.as_f64()) {
            (Some(a), Some(b)) => (a - b).abs() < 1e-4,
            _ => match (kept.as_str(), v.as_str()) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b.trim()),
                _ => kept == v,
            },
        };
        if !same {
            return Err(err(format!("{arg} cannot be {}.", fmt(Some(v)))));
        }
    }
    Ok(made)
}

fn set_rtk(svc: &McpService, args: &Map) -> ToolResult {
    if get(args, "restart_survey") == json!(true) {
        let reply = svc.api("POST", "/api/rtk/restart", None, None)?;
        return Ok(json!({"state": reply["status"]["state"]}));
    }
    let status = svc.api("GET", "/api/rtk/status", None, None)?;
    let before = status["settings"].clone();
    let made = filled(args, &RTK, before.clone(), |v| Value::Object(rtk::settings(v)))?;
    // The saved password goes with the address it was entered for, and nowhere else.
    let moved = ["host", "port"]
        .iter()
        .any(|k| made["ntrip"][*k] != before["ntrip"][*k]);
    if moved && before["ntrip"]["has_password"] == json!(true) {
        return Err(err(
            "A password is saved for the caster, and it stays with that address. The operator changes the address on the RTK page.",
        ));
    }
    let reply = svc.api("POST", "/api/rtk/settings", Some(obj(made)), None)?;
    Ok(Value::Object(pick(
        reply["status"].as_object().unwrap_or(&Map::new()),
        &["enabled", "state", "message", "error", "warning"],
    )))
}

fn set_remote_id(svc: &McpService, args: &Map) -> ToolResult {
    let page = svc.api("GET", "/api/remoteid", None, None)?;
    let made = filled(args, &REMOTE_ID, page["identity"].clone(), |v| {
        remote_id::settings(Some(v)).to_json()
    })?;
    svc.api("POST", "/api/config", Some(obj(json!({"remote_id": made}))), None)?;
    svc.emit(json!({"type": "settings"}));
    let after = svc.api("GET", "/api/remoteid", None, None)?;
    Ok(json!({"findings": after["findings"], "status": after["status"]}))
}

fn radio_device(svc: &McpService, args: &Map) -> Result<String, ToolError> {
    let status = svc.api("GET", "/api/sik/status", None, None)?;
    let ports = status["ports"].as_array().cloned().unwrap_or_default();
    let named = args.get("device").and_then(Value::as_str).unwrap_or("");
    if named.is_empty() {
        let link = fmt(status.get("link_device"));
        return if link.is_empty() || status["link_device"].is_null() {
            Err(err(
                "No radio carries the link. Name the port, get_setup_page with page radio lists them.",
            ))
        } else {
            Ok(link)
        };
    }
    if ports.iter().any(|p| p["device"] == named) {
        Ok(named.to_string())
    } else {
        Err(err(format!("There is no serial port {named} on this computer.")))
    }
}

fn radio(svc: &McpService, args: &Map) -> ToolResult {
    let device = radio_device(svc, args)?;
    let end = args.get("end").and_then(Value::as_str).unwrap_or("local");
    match req_str(args, "action")?.as_str() {
        "read" => svc.api("POST", "/api/sik/load", Some(obj(json!({"device": device}))), None),
        "write" => {
            let settings = args
                .get("settings")
                .and_then(Value::as_object)
                .filter(|s| !s.is_empty());
            let settings = settings.ok_or_else(|| err("settings must name what to write, such as NETID"))?;
            let ends: &[&str] = match end {
                "both" => &["local", "remote"],
                "remote" => &["remote"],
                _ => &["local"],
            };
            let mut body = obj(json!({"device": device}));
            for e in ends {
                body.insert((*e).to_string(), json!(settings));
            }
            svc.api("POST", "/api/sik/save", Some(body), None)
        }
        "reset" if end != "both" => svc.api(
            "POST",
            "/api/sik/reset",
            Some(obj(json!({"device": device, "target": end}))),
            None,
        ),
        "reset" => Err(err("One end at a time, the remote one first.")),
        _ => Err(err("action is read, write or reset")),
    }
}

// --------------------------------------------------------------- shells

/// One line the operator reads as it will run: nothing in it is invisible, turns
/// the text around or is too long to be shown.
fn one_line(args: &Map, key: &str, most: usize) -> Result<String, ToolError> {
    let line = req_str(args, key)?;
    if line.chars().count() > most {
        return Err(err(format!("{key} may be at most {most} characters long")));
    }
    if line.chars().any(|c| c.is_control() || super::engine::is_invisible(c)) {
        return Err(err(format!("{key} must be one line without invisible characters")));
    }
    Ok(line)
}

fn companion(svc: &McpService, args: &Map) -> ToolResult {
    let name = req_str(args, "connection")?;
    let all = svc.api("GET", "/api/ssh/connections", None, None)?;
    let found = all["connections"]
        .as_array()
        .and_then(|l| l.iter().find(|c| c["name"] == name.as_str()).cloned());
    found.ok_or_else(|| err(format!("There is no saved SSH connection {name}. list_connections names them, the operator adds them in the SSH tab.")))
}

enum Order {
    Power(String),
    Run(Map),
}

fn order(args: &Map) -> Result<Order, ToolError> {
    match (args.get("power").and_then(Value::as_str), args.contains_key("command")) {
        (Some(p @ ("reboot" | "shutdown")), false) => Ok(Order::Power(p.to_string())),
        (None, true) => {
            let mut body = obj(json!({"command": one_line(args, "command", COMMAND_MAX)?,
                                      "detach": get(args, "detach") == json!(true)}));
            if args.contains_key("directory") {
                body.insert("directory".into(), json!(one_line(args, "directory", DIRECTORY_MAX)?));
            }
            Ok(Order::Run(body))
        }
        _ => Err(err("Give a command, or power as reboot or shutdown.")),
    }
}

fn run_companion(svc: &McpService, args: &Map) -> ToolResult {
    let name = companion(svc, args)?["name"].clone();
    let (path, mut body) = match order(args)? {
        Order::Power(p) => ("/api/ssh/power", obj(json!({"action": p}))),
        Order::Run(body) => ("/api/ssh/run", body),
    };
    body.insert("name".into(), name);
    let reply = svc.api("POST", path, Some(body), None)?;
    let reply = reply.as_object().cloned().unwrap_or_default();
    Ok(Value::Object(pick(
        &reply,
        &["exit_status", "stdout", "stderr", "error"],
    )))
}

fn run_shell(svc: &McpService, args: &Map) -> ToolResult {
    let line = one_line(args, "command", SHELL_LINE_MAX)?;
    let reply = svc.api(
        "POST",
        "/api/mavlink/shell/run",
        Some(obj(json!({"command": line}))),
        None,
    )?;
    let mut out = obj(json!({"output": reply["output"]}));
    if reply["complete"] == json!(false) {
        out.insert("note".into(), "It did not end within 15 s and was stopped.".into());
    }
    if reply["cut"] == json!(true) {
        out.insert("cut".into(), true.into());
    }
    Ok(Value::Object(out))
}

// ------------------------------------------------------------ questions

/// See [`super::station::question`].
pub(super) fn question(svc: &McpService, name: &str, args: &Map) -> Option<Result<String, ToolError>> {
    let text = || -> Result<String, ToolError> {
        Ok(match name {
            "test_motor" if !is_motor_stop(args) => {
                let (motor, throttle, seconds) = motor_values(args)?;
                format!("spin motor {motor} at {throttle} percent for {seconds} s. Are the propellers off?")
            }
            "run_companion_command" => {
                let c = companion(svc, args)?;
                let user = fmt(c.get("username"));
                let host = fmt(c.get("host"));
                let at = format!("{} ({user}@{host})", fmt(c.get("name")));
                match order(args)? {
                    Order::Power(p) if p == "reboot" => format!("restart the companion computer {at}"),
                    Order::Power(_) => format!("shut down the companion computer {at}"),
                    Order::Run(b) => {
                        let place = b
                            .get("directory")
                            .map_or(String::new(), |d| format!(" in {}", fmt(Some(d))));
                        let stay = if b["detach"] == json!(true) {
                            ", and leave it running"
                        } else {
                            ""
                        };
                        format!("run on {at}{place}{stay}: {}", fmt(b.get("command")))
                    }
                }
            }
            "run_vehicle_shell" => {
                let line = one_line(args, "command", SHELL_LINE_MAX)?;
                let caps = svc.api("GET", "/api/mavlink/capabilities", None, None)?;
                if caps["shell"] == json!(false) {
                    return Err(ToolError(format!(
                        "{} has no shell over MAVLink",
                        fmt(caps.get("label"))
                    )));
                }
                format!("run in the PX4 shell: {line}")
            }
            _ => return Ok(String::new()),
        })
    };
    match text() {
        Ok(t) if t.is_empty() => None,
        other => Some(other),
    }
}

fn listed(args: &Map, places: &[(&str, &str, &str)]) -> String {
    let named = places.iter().filter_map(|p| args.get(p.0).map(|v| (p.0, v)));
    let named: Vec<String> = named
        .map(|(k, v)| format!("{} {}", k.replace('_', " "), fmt(Some(v))))
        .collect();
    named.join(", ")
}

pub(super) fn tools() -> Vec<Tool> {
    let pages: Vec<&str> = PAGES.iter().map(|p| p.0).collect();
    vec![
        tool("get_setup_page", "params_read", "Read a setup page",
            "What a page of the vehicle setup shows, with the parameters behind it and what their values mean: overview (is it set up), safety, battery, tuning, motors (outputs), rc (also the live channels), mounting, calibration (what can be calibrated and what the autopilot says about a running one), remote_id, rtk, radio. With text only the parameters whose name or label has all its words, and then also what they may be. Change them with set_parameter.",
            obj(json!({"page": {"type": "string", "enum": pages}, "text": {"type": "string"}})), &["page"],
            Run::Built(setup_page),
            |a| Some(format!("read the setup page {}", fmt(a.get("page")))), false, true),
        tool("calibrate", "setup", "Calibrate a sensor",
            "Starts a calibration by its type, confirms a position the autopilot asked for (ArduPilot waits for that, PX4 sees it by itself), or cancels. Only while disarmed. The operator has to hold and turn the vehicle: tell them each step, and read get_setup_page with page calibration for what comes next.",
            obj(json!({"type": {"type": "string", "enum": CALIBRATIONS}, "position": {"type": "string", "enum": POSITIONS},
                       "cancel": {"type": "boolean", "default": false}})), &[], Run::Built(calibrate),
            |a| Some(if is_cancel(a) { "cancel the calibration".into() } else {
                match a.get("position") {
                    Some(p) => format!("confirm the position {}", fmt(Some(p))),
                    None => format!("calibrate: {}", fmt(a.get("type")).replace('_', " ")),
                }
            }), false, false),
        tool("set_autotune", "setup", "Autotune",
            "Starts or stops the autotune of the controllers. It needs a vehicle that hovers or flies steadily with room around it: the vehicle shakes itself on every axis for some minutes.",
            obj(json!({"on": {"type": "boolean"}})), &["on"], Run::Built(autotune),
            |a| Some(if a.get("on") == Some(&json!(false)) { "stop the autotune".into() } else { "start the autotune in the air".into() }), false, false),
        tool("assign_motor", "setup", "Assign a motor to an output",
            "Puts a motor on an output of the flight controller, both as get_setup_page with page motors lists them. A motor that is there changes places with it. none takes the motor off its output.",
            obj(json!({"motor": {"type": "integer", "minimum": 1}, "bank": {"type": "string", "description": "Such as MAIN or AUX"},
                       "pin": {"type": "integer", "minimum": 1}, "none": {"type": "boolean", "default": false}})), &["motor"],
            Run::Built(assign),
            |a| Some(if a.get("none") == Some(&json!(true)) { format!("take motor {} off its output", fmt(a.get("motor"))) }
                     else { format!("put motor {} on {} {}", fmt(a.get("motor")), fmt(a.get("bank")), fmt(a.get("pin"))) }), false, false),
        tool("reboot_vehicle", "setup", "Restart the autopilot",
            "Restarts the autopilot, which some parameters need. Only while disarmed. The link comes back by itself.",
            Map::new(), &[], Run::Built(reboot),
            |_| Some("restart the autopilot".into()), false, false),
        tool("set_rtk", "setup", "RTK corrections",
            "Sets where RTK corrections come from: a receiver on usb (surveying its own position, or fixed at the one given) or an ntrip caster. What is not named stays. restart_survey starts the survey again and changes nothing else. A password is entered by the operator on the RTK page.",
            obj(json!({"enabled": {"type": "boolean"}, "source": {"type": "string", "enum": ["usb", "ntrip"]},
                       "device": {"type": "string", "description": "Serial port, empty finds it"}, "baud": {"type": "integer"},
                       "mode": {"type": "string", "enum": ["survey", "fixed"]},
                       "survey_accuracy_m": {"type": "number"}, "survey_seconds": {"type": "integer"},
                       "latitude": {"type": "number"}, "longitude": {"type": "number"},
                       "altitude_m": {"type": "number"}, "accuracy_m": {"type": "number"},
                       "ntrip_host": {"type": "string"}, "ntrip_port": {"type": "integer"},
                       "ntrip_mountpoint": {"type": "string"}, "ntrip_username": {"type": "string"},
                       "restart_survey": {"type": "boolean", "default": false}})), &[], Run::Built(set_rtk),
            |a| Some(if a.get("restart_survey") == Some(&json!(true)) { "start the RTK survey again".into() }
                     else { format!("set RTK: {}", listed(a, &RTK)) }), false, false),
        tool("set_remote_id", "setup", "Remote ID",
            "Sets what the vehicle broadcasts about itself. Only what the operator told you: a wrong identity is an offence in many countries. The numbers of the types are in the parameters and findings of get_setup_page with page remote_id. What is not named stays.",
            obj(json!({"enabled": {"type": "boolean"}, "region": {"type": "string", "enum": ["eu", "faa"]},
                       "id_type": {"type": "integer"}, "ua_type": {"type": "integer"}, "uas_id": {"type": "string"},
                       "operator_id": {"type": "string"}, "description_type": {"type": "integer"}, "description": {"type": "string"},
                       "operator_location_type": {"type": "integer"}, "operator_latitude": {"type": "number"},
                       "operator_longitude": {"type": "number"}, "classification_type": {"type": "integer"},
                       "category_eu": {"type": "integer"}, "class_eu": {"type": "integer"}})), &[], Run::Built(set_remote_id),
            |a| Some(format!("set Remote ID: {}", listed(a, &REMOTE_ID))), false, false),
        tool("configure_radio", "setup", "Telemetry radio",
            "Reads, writes or resets a SiK telemetry radio on a serial port, the one that carries the link when no device is named. The link stops meanwhile. settings holds registers from get_setup_page with page radio, such as {\"NETID\": 42}. What must match on both ends is written with end both, or the radios lose each other. Only while disarmed.",
            obj(json!({"action": {"type": "string", "enum": ["read", "write", "reset"]}, "device": {"type": "string"},
                       "end": {"type": "string", "enum": ["local", "remote", "both"], "default": "local"},
                       "settings": {"type": "object"}})), &["action"], Run::Built(radio),
            |a| {
                let end = a.get("end").map_or("local".into(), |e| fmt(Some(e)));
                let settings = a.get("settings").and_then(Value::as_object).into_iter().flatten();
                let settings: Vec<String> = settings.map(|(k, v)| format!("{k} {}", fmt(Some(v)))).collect();
                Some(match fmt(a.get("action")).as_str() {
                    "read" => "read the telemetry radio, which stops the link for a moment".into(),
                    "write" => format!("write to the telemetry radio ({end}): {}", settings.join(", ")),
                    _ => format!("reset the telemetry radio ({end}) to factory settings"),
                })
            }, false, false),
        tool("test_motor", "motors", "Spin a motor",
            &format!("Spins one motor of a disarmed vehicle to see which it is and which way it turns, for at most {MOTOR_TEST_MAX_DURATION_S} s. The propellers must be off: have the operator say so before you call this. stop ends every test at once."),
            obj(json!({"motor": {"type": "integer", "minimum": 1, "maximum": 16},
                       "throttle_percent": {"type": "number", "minimum": 0, "maximum": 100, "default": 10},
                       "seconds": {"type": "number", "minimum": 0.1, "maximum": MOTOR_TEST_MAX_DURATION_S, "default": 2},
                       "stop": {"type": "boolean", "default": false}})), &[], Run::Built(test_motor),
            |_| Some("stop the motor test".into()), false, false),
        tool("run_companion_command", "shell", "Run a command on a companion computer",
            &format!("Runs one command of at most {COMMAND_MAX} characters over a saved SSH connection from list_connections and returns what it prints, for at most 20 s. detach leaves a program running. power restarts the computer or shuts it down instead."),
            obj(json!({"connection": {"type": "string"}, "command": {"type": "string"}, "directory": {"type": "string"},
                       "detach": {"type": "boolean", "default": false}, "power": {"type": "string", "enum": ["reboot", "shutdown"]}})),
            &["connection"], Run::Built(run_companion),
            |_| Some("run a command on a companion computer".into()), false, false),
        tool("run_vehicle_shell", "shell", "Run a command in the PX4 shell",
            &format!("Runs one line of at most {SHELL_LINE_MAX} characters in the shell of the autopilot (PX4's NSH) and returns what it prints, for at most 15 s. Only while disarmed. ArduPilot has no such shell. Prefer the other tools: a command here is not checked by anything."),
            obj(json!({"command": {"type": "string"}})), &["command"], Run::Built(run_shell),
            |_| Some("run a command in the PX4 shell".into()), false, false),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_and_the_names_agree() {
        assert_eq!(tools().iter().map(|t| t.name).collect::<Vec<_>>(), NAMES);
    }

    #[test]
    fn a_command_is_one_line_that_can_be_read() {
        let line = |c: &str| one_line(&obj(json!({"command": c})), "command", 20);
        assert_eq!(line(" ls -l ").unwrap(), "ls -l");
        for bad in ["", "ls\nrm", "ls\u{202e}x", "ls\u{200b}", "123456789012345678901"] {
            assert!(line(bad).is_err(), "{bad:?}");
        }
        assert!(line("grep \u{fc}ber x").is_ok());
        let args = |v: Value| order(&obj(v));
        assert!(matches!(args(json!({"power": "reboot"})), Ok(Order::Power(_))));
        assert!(args(json!({"power": "reboot", "command": "ls"})).is_err());
        assert!(args(json!({"power": "halt"})).is_err() && args(json!({})).is_err());
    }

    #[test]
    fn a_page_is_boiled_down_to_its_parameters() {
        let page = json!({"sections": [{"title": "x", "fields": [
            {"param": "NAV_RCL_ACT", "label": "Action on RC loss", "value": 2.0, "hint": "h", "unit": "",
             "options": [{"value": 1, "label": "Hold"}, {"value": 2, "label": "Return"}]},
            {"param": "GONE", "value": 0.0, "present": false}]}],
            "again": [{"param": "NAV_RCL_ACT", "value": 2.0}]});
        let mut out = Vec::new();
        collect(&page, false, &[], &mut out);
        assert_eq!(
            json!(out),
            json!([{"param": "NAV_RCL_ACT", "label": "Action on RC loss", "value": 2.0, "means": "Return"}])
        );
        let mut out = Vec::new();
        collect(&page, true, &["loss".into()], &mut out);
        assert_eq!(out[0]["options"], json!({"1": "Hold", "2": "Return"}));
        let mut out = Vec::new();
        collect(&page, true, &["gimbal".into()], &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn a_value_the_station_would_change_by_itself_is_refused() {
        let clean = |v: &Value| Value::Object(rtk::settings(v));
        let set = |v: Value| filled(&obj(v), &RTK, Value::Object(rtk::defaults()), clean);
        let made = set(json!({"source": "ntrip", "ntrip_host": "caster.example", "ntrip_port": 2102})).unwrap();
        assert_eq!(
            (made["source"].as_str(), made["ntrip"]["port"].as_i64()),
            (Some("ntrip"), Some(2102))
        );
        assert!(set(json!({"ntrip_port": 99_999})).is_err());
        assert!(set(json!({"latitude": 95.0})).is_err());
        assert!(set(json!({})).is_err());
        let id = |v: Value| {
            filled(&obj(v), &REMOTE_ID, remote_id::defaults().to_json(), |v| {
                remote_id::settings(Some(v)).to_json()
            })
        };
        assert!(id(json!({"region": "eu", "ua_type": 2})).is_ok());
        assert!(id(json!({"ua_type": 77})).is_err());
    }
}
