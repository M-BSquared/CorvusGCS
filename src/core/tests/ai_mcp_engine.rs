//! The MCP engine answers what `McpService` of `mcp.py` answers: the same
//! settings, tool list, schemas, permission checks, error texts, JSON-RPC
//! envelopes, events and calls to the endpoints, for the same requests
//! (`python/tools/dump_ai_cases.py mcp_engine`).

mod common_ai;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common_ai::Tmp;
use corvus_core::http::mcp::Caller;
use corvus_core::mcp::engine::*;
use corvus_core::mcp::settings::*;
use corvus_core::mcp::tools;
use serde_json::{json, Map, Value};

fn fixture() -> Value {
    serde_json::from_str(include_str!("data/ai_mcp_engine.json")).unwrap()
}

/// The switches for this Corvus' own AI Chat, and what the status says of it.
/// and what a question says about how long its answer may hold.
const SWITCHES_SINCE: [&str; 4] = ["assistant", "assistant_ask", "covers", "remember"];

/// The settings as the Python program knew them: the permissions added since
/// (`EXTENSIONS`) are left out, because the fixture was frozen without them.
fn python_part(mut settings: Map<String, Value>) -> Value {
    for key in ["permissions", "confirm"] {
        if let Some(Value::Object(block)) = settings.get_mut(key) {
            block.retain(|k, _| !EXTENSIONS.contains(&k.as_str()));
        }
    }
    settings.retain(|k, _| !SWITCHES_SINCE.contains(&k.as_str()));
    Value::Object(settings)
}

/// `value` with what was added since the freeze taken out: the permissions
/// wherever a permission map appears, the tools of a list, the AI Chat switches.
fn without_extensions(value: &Value) -> Value {
    match value {
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(k, _)| !SWITCHES_SINCE.contains(&k.as_str()))
                .map(|(k, v)| {
                    let mut v = without_extensions(v);
                    if k == "permissions" || k == "confirm" {
                        if let Value::Object(block) = &mut v {
                            block.retain(|id, _| !EXTENSIONS.contains(&id.as_str()));
                        }
                    }
                    (k.clone(), v)
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(
            a.iter()
                .filter(|v| !(v.get("inputSchema").is_some() && v["name"].as_str().is_some_and(tools::is_extension)))
                .map(without_extensions)
                .collect(),
        ),
        other => other.clone(),
    }
}

#[test]
fn the_settings_are_coerced_made_effective_and_compacted_as_python_does() {
    let f = fixture();
    for case in f["settings"].as_array().unwrap() {
        let input = &case["in"];
        assert_eq!(json!(coerce_settings(input)), case["coerce"], "coerce {input}");
        let eff = effective_settings(Some(input));
        assert_eq!(python_part(eff.clone()), case["effective"], "effective {input}");
        assert_eq!(json!(compact_settings(&eff)), case["compact"], "compact {input}");
    }
    for pair in f["levels"].as_array().unwrap() {
        let id = pair[0].as_str().unwrap();
        let s = effective_settings(Some(&json!({"permissions": {id: true}, "confirm": {id: true}})));
        assert_eq!(json!(level(&s, id)), pair[1], "level {id}");
    }
    for t in f["plugin_names"].as_array().unwrap() {
        assert_eq!(
            json!(plugin_tool_name(t[0].as_str().unwrap(), t[1].as_str().unwrap())),
            t[2]
        );
    }
    let catalog: Vec<Value> = tool_catalog()
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| !EXTENSIONS.contains(&p["id"].as_str().unwrap()))
        .map(|p| {
            let mut p = p.clone();
            let names = p["tools"].as_array_mut().unwrap();
            names.retain(|n| !tools::is_extension(n.as_str().unwrap()));
            p
        })
        .collect();
    assert_eq!(Value::Array(catalog), f["catalog"]);
    let built: Vec<Value> = tools::builtin()
        .iter()
        .filter(|t| !tools::is_extension(t.name))
        .map(|t| json!([t.name, t.permission, t.vehicle, t.read_only]))
        .collect();
    assert_eq!(Value::Array(built), f["builtin"]);
    for name in EXTENSIONS {
        assert!(
            tools::builtin().iter().any(|t| t.permission == name),
            "{name} opens at least one tool"
        );
    }
    assert_eq!(f["constants"], json!([CONFIRM_TIMEOUT_S, CONTROL_MAX_S, WHERE]));
}

struct Rig {
    svc: Arc<McpService>,
    raw: Arc<Mutex<Option<Value>>>,
    calls: Arc<Mutex<Vec<Value>>>,
    now: Arc<Mutex<f64>>,
    _tmp: Tmp,
}

fn rig(replies: &Value) -> Rig {
    let tmp = Tmp::new("mcp");
    let table: HashMap<String, (u16, Value)> = replies
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), (v[0].as_u64().unwrap() as u16, v[1].clone())))
        .collect();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    let dispatch: Dispatch = Arc::new(move |method, path, body| {
        seen.lock().unwrap().push(json!([method, path, body]));
        let key = format!("{method} {}", path.split('?').next().unwrap());
        table.get(&key).cloned().unwrap_or((200, json!({"ok": true})))
    });
    let raw: Arc<Mutex<Option<Value>>> = Arc::default();
    let (r1, r2) = (Arc::clone(&raw), Arc::clone(&raw));
    let load: LoadSettings = Arc::new(move || r1.lock().unwrap().clone());
    let save: SaveSettings = Arc::new(move |block: Option<Map<String, Value>>| {
        *r2.lock().unwrap() = block.map(Value::Object);
        Ok(())
    });
    let now = Arc::new(Mutex::new(100.0));
    let n = Arc::clone(&now);
    let clock: Clock = Arc::new(move || *n.lock().unwrap());
    let timing = Timing {
        confirm: Duration::from_secs(10),
        plugin_call: Duration::from_millis(30),
    };
    let svc = McpService::new(dispatch, load, save, tmp.0.join("mcp-token"), clock, timing);
    Rig {
        svc,
        raw,
        calls,
        now,
        _tmp: tmp,
    }
}

/// The values the run decides by itself, taken out the way the dump takes them out.
fn normalize(v: &Value, sids: &[(String, String)]) -> Value {
    match v {
        Value::String(s) => {
            if let Some((_, name)) = sids.iter().find(|(real, _)| real == s) {
                return json!(name);
            }
            json!(s)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| normalize(x, sids)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, x)| {
                    let n = match (k.as_str(), x) {
                        ("at", Value::Number(_)) => json!(0),
                        ("id", Value::String(s)) if s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()) => {
                            json!("<id>")
                        }
                        ("version", Value::String(s)) if s == corvus_core::version::version() => json!("<version>"),
                        _ => normalize(x, sids),
                    };
                    (k.clone(), n)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn args_of(step: &Value) -> Map<String, Value> {
    step["args"].as_object().cloned().unwrap_or_default()
}

#[test]
fn every_step_ends_where_the_python_service_ends() {
    let f = fixture();
    let r = rig(&f["replies"]);
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let ev = Arc::clone(&events);
    r.svc
        .add_listener(Arc::new(move |e: &Value| ev.lock().unwrap().push(e.clone())));
    let mut sids: Vec<(String, String)> = Vec::new();
    let mut last: Option<String> = None;

    for (i, entry) in f["steps"].as_array().unwrap().iter().enumerate() {
        let step = &entry["step"];
        let session = |sel: &Value| -> Option<String> {
            match sel.as_str() {
                Some("last") => last.clone(),
                Some(other) => Some(other.to_string()),
                None => None,
            }
        };
        let result: Value = match step["op"].as_str().unwrap() {
            "settings" => {
                *r.raw.lock().unwrap() = Some(step["raw"].clone());
                r.svc.settings_reloaded();
                Value::Object(r.svc.settings())
            }
            "post" => {
                let (status, reply, headers) = r
                    .svc
                    .handle_post(&step["message"], session(&step["session"]).as_deref());
                let mut h = Map::new();
                for (k, v) in headers {
                    if k == "Mcp-Session-Id" {
                        sids.push((v.clone(), format!("<sid{}>", sids.len() + 1)));
                        last = Some(v.clone());
                    }
                    h.insert(k, v.into());
                }
                json!({"status": status, "reply": reply, "headers": h})
            }
            "tools" => Value::Array(r.svc.tools()),
            "status" => Value::Object(r.svc.status()),
            "call" => r
                .svc
                .call_tool(step["name"].as_str().unwrap(), &args_of(step), None)
                .unwrap_or(Value::Null),
            "call_confirmed" => {
                let svc = Arc::clone(&r.svc);
                let (name, args) = (step["name"].as_str().unwrap().to_string(), args_of(step));
                let t = std::thread::spawn(move || svc.call_tool(&name, &args, None));
                let started = std::time::Instant::now();
                while r.svc.status()["pending"].as_array().unwrap().is_empty() && !t.is_finished() {
                    assert!(started.elapsed() < Duration::from_secs(5), "step {i}");
                    std::thread::sleep(Duration::from_millis(5));
                }
                let pending = r.svc.status()["pending"].as_array().unwrap().clone();
                if let Some(p) = pending.first() {
                    r.svc.answer(&p["id"], &step["allow"]);
                }
                let out = t.join().unwrap();
                let pending: Vec<Value> = pending
                    .into_iter()
                    .map(|mut p| {
                        p["id"] = json!("<id>");
                        p
                    })
                    .collect();
                json!({"pending": pending, "result": out})
            }
            "window" => match r.svc.window_heartbeat(&step["id"], &step["tools"]) {
                Ok(v) => v,
                Err(e) => json!({"error": e}),
            },
            "advance" => {
                let mut n = r.now.lock().unwrap();
                *n += step["seconds"].as_f64().unwrap();
                json!(*n)
            }
            "update" => match r.svc.update_settings(step["patch"].as_object().unwrap()) {
                Ok(s) => Value::Object(s),
                Err(UpdateError::Invalid(e)) => json!({"error": e}),
                Err(e) => panic!("{e:?}"),
            },
            "stop" => Value::Object(r.svc.stop().unwrap()),
            "end_session" => json!(r.svc.end_session(session(&step["session"]).as_deref())),
            "answer" => json!(r.svc.answer(&step["id"], &step["allow"])),
            "result" => json!(r.svc.call_result(&step["id"], &step["ok"], &Value::Null, &Value::Null)),
            other => panic!("{other}"),
        };
        if step["op"] == "call_confirmed" {
            for e in events.lock().unwrap().iter_mut() {
                if e.get("id").is_some() {
                    e["id"] = json!("<id>");
                }
            }
        }
        let calls: Vec<Value> = std::mem::take(&mut *r.calls.lock().unwrap());
        let mut dedup: Vec<Value> = Vec::new();
        for c in calls {
            if dedup.last() != Some(&c) {
                dedup.push(c);
            }
        }
        let evs: Vec<Value> = std::mem::take(&mut *events.lock().unwrap());
        let saved = r.raw.lock().unwrap().clone().unwrap_or(Value::Null);
        let got = json!({
            "result": normalize(&result, &sids),
            "calls": normalize(&Value::Array(dedup), &sids),
            "events": normalize(&Value::Array(evs), &sids),
            "saved": normalize(&saved, &sids),
        });
        for key in ["result", "calls", "events", "saved"] {
            assert_eq!(without_extensions(&got[key]), entry[key], "step {i} {key}: {step}");
        }
    }
    r.svc.shutdown();
}

#[test]
fn direct_control_repeats_until_it_runs_out_and_then_holds() {
    let f = fixture();
    let r = rig(&f["replies"]);
    *r.raw.lock().unwrap() =
        Some(json!({"enabled": true, "permissions": {"control": true}, "confirm": {"control": false}}));
    let out = r
        .svc
        .call_tool(
            "manual_control",
            json!({"x": 0.5, "duration_s": 0.5}).as_object().unwrap(),
            None,
        )
        .unwrap();
    assert_eq!(out["isError"], false);
    assert_eq!(out["structuredContent"], json!({"ok": true, "holds_after_s": 0.5}));
    assert!(r.svc.status()["control"]["kind"] == "manual");
    // the clock runs past the end of the call: the loop holds
    *r.now.lock().unwrap() += 1.0;
    let started = std::time::Instant::now();
    while r.svc.status()["control"] != Value::Null {
        assert!(started.elapsed() < Duration::from_secs(5), "never held");
        std::thread::sleep(Duration::from_millis(20));
    }
    let calls = r.calls.lock().unwrap().clone();
    assert_eq!(
        calls[0],
        json!(["POST", "/api/mavlink/manual", {"x": 0.5, "y": 0.0, "z": 0.5, "r": 0.0}])
    );
    assert_eq!(calls.last().unwrap(), &json!(["POST", "/api/mavlink/hold", {}]));
    // stop_control ends it at once, with no question asked
    r.svc
        .call_tool("manual_control", json!({}).as_object().unwrap(), None)
        .unwrap();
    let stop = r.svc.call_tool("stop_control", &Map::new(), None).unwrap();
    assert_eq!(stop["structuredContent"], json!({"ok": true, "was_active": true}));
    r.svc.shutdown();
}

#[test]
fn shutdown_refuses_what_waits_and_joins_the_control_thread() {
    let f = fixture();
    let r = rig(&f["replies"]);
    *r.raw.lock().unwrap() =
        Some(json!({"enabled": true, "permissions": {"control": true}, "confirm": {"control": false}}));
    r.svc.call_tool("manual_control", &Map::new(), None).unwrap();
    r.svc.shutdown();
    let calls = r.calls.lock().unwrap().clone();
    assert!(calls.contains(&json!(["POST", "/api/mavlink/hold", {}])), "{calls:?}");
    let after = r.calls.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.calls.lock().unwrap().len(), after, "the control thread is gone");
    assert!(r
        .svc
        .handle_post(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}), None)
        .1
        .is_some());
}

/// A vehicle whose autopilot turns by CONDITION_YAW and has no orbit of its own
/// (ArduPilot's command list), flying at 48.0, 11.0, 20 m.
fn without_orbit(ground: bool, class: &str) -> Rig {
    let r = rig(&json!({
        "GET /api/state": [200, {"connected": true, "armed": true, "landed_state": 2, "position": [11.0, 48.0],
                                 "home": [11.0, 48.0], "altitude_agl": 20.0, "heading": 0.0}],
        "GET /api/mavlink/capabilities": [200, {"ground": ground, "vehicle": class, "mission_mode": "AUTO",
            "commands": ["CONDITION_YAW", "DO_REPOSITION", "DO_CHANGE_SPEED"]}],
    }));
    *r.raw.lock().unwrap() = Some(json!({
        "enabled": true, "permissions": {"goto": true, "flight": true, "mission": true},
        "confirm": {"goto": false, "flight": false, "mission": false}}));
    r
}

fn posted(r: &Rig) -> Vec<Value> {
    let calls = std::mem::take(&mut *r.calls.lock().unwrap());
    calls.into_iter().filter(|c| c[0] == "POST").collect()
}

#[test]
fn what_the_capabilities_lack_is_flown_another_way_or_refused() {
    let r = without_orbit(false, "copter");
    let call = |name: &str, args: Value| r.svc.call_tool(name, args.as_object().unwrap(), None).unwrap();
    let ok = |name: &str, args: Value| {
        let out = call(name, args);
        assert_eq!(out["isError"], false, "{name}: {out}");
        out
    };
    ok(
        "orbit",
        json!({"center": {"from": "vehicle", "north_m": 50}, "radius_m": 50, "turns": 2}),
    );
    let sent = posted(&r);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0][1], "/api/mavlink/gotopoints", "the circle as a route");
    let points = sent[0][2]["points"].as_array().unwrap();
    assert_eq!(points.len(), 49);
    assert!(points.iter().all(|p| p["alt_agl"] == 20.0));
    assert!(
        (points[0]["lat"].as_f64().unwrap() - 48.0).abs() < 1e-5,
        "it begins where the vehicle is"
    );
    let out = call(
        "orbit",
        json!({"center": {"from": "vehicle"}, "radius_m": 50, "turns": 0}),
    );
    assert_eq!(out["isError"], true, "without end it cannot");
    assert!(posted(&r).is_empty());

    ok("set_heading", json!({"heading": -90}));
    assert_eq!(
        posted(&r)[0][2],
        json!({"command": "CONDITION_YAW", "params": [270.0, 0, 0, 0, 0, 0, 0]})
    );
    ok("resume_mission", json!({}));
    assert_eq!(posted(&r)[0], json!(["POST", "/api/mavlink/mode", {"mode": "AUTO"}]));
    ok("move_by", json!({"right_m": 10, "up_m": 2}));
    let to = posted(&r)[0][2]["points"][0].clone();
    assert!(to["lon"].as_f64().unwrap() > 11.0 && to["alt_agl"] == 22.0, "{to}");
}

#[test]
fn a_plane_and_a_rover_are_not_asked_what_they_cannot_do() {
    let plane = without_orbit(false, "plane");
    let call = |r: &Rig, name: &str, args: Value| r.svc.call_tool(name, args.as_object().unwrap(), None).unwrap();
    assert_eq!(call(&plane, "set_heading", json!({"heading": 10}))["isError"], true);
    call(&plane, "set_speed", json!({"speed": 18}));
    let sent = posted(&plane);
    assert_eq!(sent.len(), 1, "only the speed went out");
    assert_eq!(sent[0][2]["params"][0], 0, "a plane's speed is its airspeed");

    let rover = without_orbit(true, "rover");
    for (name, args) in [
        ("set_heading", json!({"heading": 10})),
        ("change_altitude", json!({"altitude": 10})),
    ] {
        assert_eq!(call(&rover, name, args)["isError"], true, "{name}");
    }
    assert!(posted(&rover).is_empty());
    call(&rover, "move_by", json!({"north_m": 10}));
    let sent = posted(&rover);
    assert!(
        sent[0][2]["points"][0].get("alt_agl").is_none(),
        "a rover is given no height: {}",
        sent[0]
    );
}

// ------------------------------------------------- an answer that holds for longer

/// Signs a program in and gives its session.
fn sign_in(r: &Rig, name: &str, who: Caller) -> String {
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"clientInfo": {"name": name}}});
    let (status, _, headers) = r.svc.handle_post_from(&hello, None, who);
    assert_eq!(status, 200);
    headers[0].1.clone()
}

/// Calls `tool` and answers the question with `reply` (allow, how long). Gives
/// whether it was asked and whether the call went through.
fn ask(r: &Rig, tool: &str, session: &str, who: Caller, reply: (bool, Remember)) -> (bool, bool) {
    r.svc.window_heartbeat(&json!("w1"), &plugin_tools()).unwrap();
    std::thread::scope(|s| {
        let call = s.spawn(|| r.svc.call_tool_from(tool, &Map::new(), Some(session), who).unwrap());
        let mut asked = false;
        while !call.is_finished() {
            for q in r.svc.status()["pending"].as_array().unwrap() {
                asked = true;
                assert_eq!(q["remember"], true);
                r.svc.answer_for(&q["id"], &json!(reply.0), reply.1);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let out = call.join().unwrap();
        // a plugin nobody plays here does not answer, which is not a refusal
        let through = out["isError"] == false || out.to_string().contains("did not answer within 30 s");
        (asked, through)
    })
}

fn plugin_tools() -> Value {
    json!([{"plugin": "sky", "name": "scan", "title": "Scan the sky", "confirm": true},
           {"plugin": "sky", "name": "wipe", "title": "Wipe", "confirm": true}])
}

const ONCE: (bool, Remember) = (true, Remember::Once);
const SESSION: (bool, Remember) = (true, Remember::Session);
const ALWAYS: (bool, Remember) = (true, Remember::Always);
const NO: (bool, Remember) = (false, Remember::Always);

fn asking() -> Rig {
    let r = rig(&json!({}));
    let patch = json!({"enabled": true, "permissions": {"arm": true, "flight": true, "plugins": true}});
    r.svc.update_settings(patch.as_object().unwrap()).unwrap();
    r
}

#[test]
fn a_yes_for_the_session_ends_with_it_and_a_no_is_never_kept() {
    let r = asking();
    let zed = sign_in(&r, "Zed", Caller::Client);
    let arm = |s: &str, reply| ask(&r, "arm", s, Caller::Client, reply);
    assert_eq!(arm(&zed, NO), (true, false));
    assert_eq!(arm(&zed, ONCE), (true, true));
    assert_eq!(arm(&zed, SESSION), (true, true));
    assert_eq!(arm(&zed, NO), (false, true), "allowed for the session, so not asked");
    // the permission it was given for, and no other
    assert_eq!(ask(&r, "land", &zed, Caller::Client, ONCE), (true, true));
    // another sign in of the same program is another session
    let again = sign_in(&r, "Zed", Caller::Client);
    assert_eq!(arm(&again, ONCE), (true, true));
    assert!(r.svc.end_session(Some(&zed)));
    assert!(r.svc.grants().as_array().unwrap().is_empty());
    assert!(
        r.raw.lock().unwrap().as_ref().unwrap().get("always").is_none(),
        "nothing is stored"
    );
}

#[test]
fn the_chat_keeps_a_yes_from_one_answer_to_the_next() {
    let r = asking();
    let first = sign_in(&r, "Corvus AI Chat", Caller::Assistant);
    assert_eq!(ask(&r, "arm", &first, Caller::Assistant, SESSION), (true, true));
    assert!(r.svc.end_session_of(Some(&first), Caller::Assistant));
    let second = sign_in(&r, "Corvus AI Chat", Caller::Assistant);
    assert_eq!(ask(&r, "arm", &second, Caller::Assistant, NO), (false, true));
    // a program that only calls itself that is not the chat
    let fake = sign_in(&r, "assistant", Caller::Client);
    assert_eq!(ask(&r, "arm", &fake, Caller::Client, ONCE), (true, true));
    r.svc
        .update_settings(json!({"assistant": false}).as_object().unwrap())
        .unwrap();
    assert!(r.svc.grants().as_array().unwrap().is_empty());
}

#[test]
fn always_is_for_one_program_until_it_is_taken_back() {
    let r = asking();
    let zed = sign_in(&r, "Zed", Caller::Client);
    assert_eq!(ask(&r, "arm", &zed, Caller::Client, ALWAYS), (true, true));
    let stored = r.raw.lock().unwrap().clone().unwrap();
    assert_eq!(stored["always"], json!({"client:Zed": ["arm"]}));
    let next = sign_in(&r, "Zed", Caller::Client);
    assert_eq!(ask(&r, "disarm", &next, Caller::Client, NO), (false, true));
    let other = sign_in(&r, "Other", Caller::Client);
    assert_eq!(ask(&r, "arm", &other, Caller::Client, NO), (true, false));
    let chat = sign_in(&r, "Corvus AI Chat", Caller::Assistant);
    assert_eq!(ask(&r, "arm", &chat, Caller::Assistant, NO), (true, false));
    assert_eq!(
        r.svc.grants(),
        json!([{"program": "client:Zed", "name": "Zed", "grant": "arm", "label": "Arm and disarm", "always": true}])
    );
    let forget = json!({"forget": {"program": "client:Zed", "grant": "arm"}});
    r.svc.update_settings(forget.as_object().unwrap()).unwrap();
    assert_eq!(ask(&r, "arm", &next, Caller::Client, NO), (true, false));
}

#[test]
fn off_wins_over_always_and_switching_on_again_asks() {
    for patch in [
        json!({"permissions": {"arm": false}}),
        json!({"confirm": {"arm": true}}),
    ] {
        let r = asking();
        let zed = sign_in(&r, "Zed", Caller::Client);
        ask(&r, "arm", &zed, Caller::Client, ALWAYS);
        r.svc.update_settings(patch.as_object().unwrap()).unwrap();
        r.svc
            .update_settings(json!({"permissions": {"arm": true}}).as_object().unwrap())
            .unwrap();
        assert_eq!(ask(&r, "arm", &zed, Caller::Client, NO), (true, false), "{patch}");
    }
}

#[test]
fn stop_takes_back_what_was_allowed_for_longer() {
    let r = asking();
    let zed = sign_in(&r, "Zed", Caller::Client);
    ask(&r, "arm", &zed, Caller::Client, ALWAYS);
    ask(&r, "land", &zed, Caller::Client, SESSION);
    assert_eq!(r.svc.grants().as_array().unwrap().len(), 2);
    r.svc.stop().unwrap();
    assert_eq!(r.svc.grants(), json!([]));
    r.svc
        .update_settings(
            json!({"permissions": {"arm": true, "flight": true}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    assert_eq!(ask(&r, "arm", &zed, Caller::Client, NO), (true, false));
    assert_eq!(ask(&r, "land", &zed, Caller::Client, NO), (true, false));
    // and so does a new token, for every program but the chat
    ask(&r, "arm", &zed, Caller::Client, ALWAYS);
    let chat = sign_in(&r, "Corvus AI Chat", Caller::Assistant);
    ask(&r, "arm", &chat, Caller::Assistant, ALWAYS);
    r.svc.regenerate_token();
    assert_eq!(r.svc.settings()["always"], json!({"assistant": ["arm"]}));
}

#[test]
fn a_yes_to_one_tool_of_a_plugin_is_not_one_to_the_next() {
    let r = asking();
    let zed = sign_in(&r, "Zed", Caller::Client);
    assert_eq!(ask(&r, "sky_scan", &zed, Caller::Client, ALWAYS), (true, true));
    assert_eq!(ask(&r, "sky_scan", &zed, Caller::Client, NO), (false, true));
    assert_eq!(ask(&r, "sky_wipe", &zed, Caller::Client, NO), (true, false));
    r.svc
        .update_settings(json!({"plugins": {"sky": false}}).as_object().unwrap())
        .unwrap();
    assert_eq!(r.svc.grants(), json!([]));
}

#[test]
fn a_yes_that_holds_answers_what_waits_for_the_same() {
    let r = asking();
    let zed = sign_in(&r, "Zed", Caller::Client);
    r.svc.window_heartbeat(&json!("w1"), &json!([])).unwrap();
    std::thread::scope(|s| {
        let calls: Vec<_> = ["arm", "disarm", "land"]
            .map(|t| {
                let (svc, zed) = (&r.svc, zed.as_str());
                s.spawn(move || {
                    svc.call_tool_from(t, &Map::new(), Some(zed), Caller::Client).unwrap()["isError"] == true
                })
            })
            .into();
        let pending = || r.svc.status()["pending"].as_array().unwrap().clone();
        while pending().len() < 3 {
            std::thread::sleep(Duration::from_millis(2));
        }
        let of = |t: &str| pending().iter().find(|q| q["tool"] == t).unwrap()["id"].clone();
        let land = of("land");
        assert!(r.svc.answer_for(&of("arm"), &json!(true), Remember::Session));
        assert!(
            r.svc.answer(&land, &json!(false)),
            "landing is another permission and still waits"
        );
        let failed: Vec<bool> = calls.into_iter().map(|c| c.join().unwrap()).collect();
        assert_eq!(failed, [false, false, true]);
    });
}

// ------------------------------------------------- the slider, the sections, single tools

fn patched(patch: Value) -> Rig {
    let r = rig(&json!({}));
    set(&r, json!({"enabled": true}));
    set(&r, patch);
    r
}

fn set(r: &Rig, patch: Value) {
    r.svc.update_settings(patch.as_object().unwrap()).unwrap();
}

#[test]
fn everything_allowed_asks_nothing_until_stop() {
    let r = patched(json!({"preset": "all"}));
    let zed = sign_in(&r, "Zed", Caller::Client);
    for tool in ["arm", "land", "get_vehicle_state", "sky_scan"] {
        assert_eq!(ask(&r, tool, &zed, Caller::Client, NO), (false, true), "{tool}");
    }
    r.svc.stop().unwrap();
    let s = r.svc.settings();
    assert_eq!(preset_of(&s), "read");
    for (id, to) in [
        ("settings", "confirm"),
        ("maps", "confirm"),
        ("logs_write", "confirm"),
        ("tak_read", "off"),
    ] {
        assert_eq!(level(&s, id), to, "{id}");
    }
    assert_eq!(ask(&r, "add_log_note", &zed, Caller::Client, NO), (true, false));
    assert_eq!(ask(&r, "arm", &zed, Caller::Client, ONCE), (false, false));
    assert_eq!(ask(&r, "get_vehicle_state", &zed, Caller::Client, NO), (false, true));
}

#[test]
fn every_command_asks_for_reading_too() {
    let r = patched(json!({"preset": "every"}));
    let zed = sign_in(&r, "Zed", Caller::Client);
    for tool in ["get_vehicle_state", "arm"] {
        assert_eq!(ask(&r, tool, &zed, Caller::Client, ONCE), (true, true), "{tool}");
        assert_eq!(ask(&r, tool, &zed, Caller::Client, NO), (true, false), "{tool}");
    }
    r.svc.stop().unwrap();
    assert_eq!(
        ask(&r, "get_vehicle_state", &zed, Caller::Client, NO),
        (true, false),
        "Stop loosens nothing"
    );
}

#[test]
fn a_yes_by_section_opens_that_section_and_no_other() {
    let r = patched(json!({"preset": "sections"}));
    set(
        &r,
        json!({"levels": {"command": "confirm", "goto": "off"}, "tools": {"disarm": "confirm"}}),
    );
    let zed = sign_in(&r, "Zed", Caller::Client);
    let of = |tool: &str, reply| ask(&r, tool, &zed, Caller::Client, reply);
    assert_eq!(of("arm", SESSION), (true, true));
    assert_eq!(of("land", NO), (false, true), "the same section");
    let held: Vec<Value> = r
        .svc
        .grants()
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["grant"].clone())
        .collect();
    assert_eq!(held, [json!("arm"), json!("flight"), json!("control")]);
    assert_eq!(of("send_command", NO), (true, false), "asked for each time");
    assert_eq!(of("fly_to", ONCE), (false, false), "off stays off");
    assert_eq!(of("disarm", NO), (true, false), "a tool set apart");
    assert_eq!(of("set_parameter", NO), (true, false), "another section");
    let other = sign_in(&r, "Other", Caller::Client);
    assert_eq!(ask(&r, "arm", &other, Caller::Client, NO), (true, false));
}

#[test]
fn a_yes_by_section_can_hold_for_good_and_a_stricter_step_takes_it_back() {
    let r = patched(json!({"preset": "sections"}));
    let zed = sign_in(&r, "Zed", Caller::Client);
    assert_eq!(ask(&r, "arm", &zed, Caller::Client, ALWAYS), (true, true));
    assert_eq!(
        r.svc.settings()["always"],
        json!({"client:Zed": ["arm", "flight", "goto", "control", "command"]})
    );
    set(&r, json!({"preset": "vehicle"}));
    assert_eq!(r.svc.grants(), json!([]));
    assert_eq!(ask(&r, "land", &zed, Caller::Client, NO), (true, false));
}

#[test]
fn a_question_by_section_says_what_it_opens() {
    let r = patched(json!({"preset": "sections"}));
    let zed = sign_in(&r, "Zed", Caller::Client);
    let tools = json!([{"plugin": "sky", "plugin_name": "Sky", "name": "scan", "title": "Scan"},
                       {"plugin": "sky", "plugin_name": "Sky", "name": "look", "title": "Look"}]);
    r.svc.window_heartbeat(&json!("w1"), &tools).unwrap();
    let section = |tool: &str| {
        std::thread::scope(|s| {
            let call = s.spawn(|| r.svc.call_tool_from(tool, &Map::new(), Some(&zed), Caller::Client));
            loop {
                if let Some(q) = r.svc.status()["pending"].as_array().unwrap().first().cloned() {
                    r.svc.answer_for(&q["id"], &json!(true), Remember::Session);
                    call.join().unwrap();
                    return q["section"].clone();
                }
                assert!(!call.is_finished(), "{tool} was not asked for");
                std::thread::sleep(Duration::from_millis(2));
            }
        })
    };
    assert_eq!(
        section("clear_mission"),
        json!({"label": "Missions and geofence", "opens": ["Missions", "Change the geofence"]})
    );
    assert_eq!(section("sky_scan"), json!({"label": "Sky", "opens": []}));
    assert_eq!(r.svc.grants()[2]["grant"], "plugins:sky/*");
    r.svc
        .call_tool_from("sky_look", &Map::new(), Some(&zed), Caller::Client)
        .unwrap();
    assert!(r.svc.status()["pending"].as_array().unwrap().is_empty());
}

#[test]
fn a_tool_can_be_set_apart_from_its_permission() {
    let r = patched(json!({"tools": {"land": "allow"}}));
    let zed = sign_in(&r, "Zed", Caller::Client);
    let names = || -> Vec<String> {
        r.svc
            .tools()
            .iter()
            .map(|t| t["name"].as_str().unwrap().into())
            .collect()
    };
    assert!(names().contains(&"land".into()) && !names().contains(&"takeoff".into()));
    assert_eq!(ask(&r, "land", &zed, Caller::Client, NO), (false, true));
    set(&r, json!({"levels": {"flight": "allow"}, "tools": {"land": "confirm"}}));
    assert_eq!(ask(&r, "land", &zed, Caller::Client, ALWAYS), (true, true));
    assert_eq!(r.svc.settings()["always"], json!({"client:Zed": ["tool:land"]}));
    set(&r, json!({"tools": {"land": null}}));
    assert_eq!(r.svc.grants(), json!([]));
    set(&r, json!({"tools": {"land": "allow"}}));
    r.svc.stop().unwrap();
    assert!(!names().contains(&"land".into()), "Stop takes single tools too");
    for wrong in [
        json!({"preset": "yolo"}),
        json!({"levels": {"arm": "maybe"}}),
        json!({"levels": {"nothing": "off"}}),
        json!({"tools": {"land": "section"}}),
        json!({"tools": {"nothing": "off"}}),
    ] {
        assert!(r.svc.update_settings(wrong.as_object().unwrap()).is_err(), "{wrong}");
    }
}

/// Direct control during whose first frame `during` happens: its answer, and what was sent.
fn control_while(during: impl Fn(&McpService) + Send + Sync + 'static) -> (Value, Vec<String>, Value) {
    let tmp = Tmp::new("mcp-control");
    let sent: Arc<Mutex<Vec<String>>> = Arc::default();
    let me: Arc<Mutex<Option<std::sync::Weak<McpService>>>> = Arc::default();
    let (seen, own) = (Arc::clone(&sent), Arc::clone(&me));
    let dispatch: Dispatch = Arc::new(move |_, path, _| {
        let first = {
            let mut s = seen.lock().unwrap();
            s.push(path.to_string());
            s.len() == 1
        };
        if first {
            let svc = own.lock().unwrap().as_ref().and_then(std::sync::Weak::upgrade);
            during(&svc.unwrap());
        }
        (200, json!({"ok": true}))
    });
    let raw = Arc::new(Mutex::new(Some(
        json!({"enabled": true, "permissions": {"control": true}, "confirm": {"control": false}}),
    )));
    let (r1, r2) = (Arc::clone(&raw), raw);
    let load: LoadSettings = Arc::new(move || r1.lock().unwrap().clone());
    let save: SaveSettings = Arc::new(move |block: Option<Map<String, Value>>| {
        *r2.lock().unwrap() = block.map(Value::Object);
        Ok(())
    });
    let timing = Timing {
        confirm: Duration::from_secs(10),
        plugin_call: Duration::from_millis(30),
    };
    let clock: Clock = Arc::new(|| 100.0);
    let svc = McpService::new(dispatch, load, save, tmp.0.join("mcp-token"), clock, timing);
    *me.lock().unwrap() = Some(Arc::downgrade(&svc));
    let out = svc.call_tool("manual_control", &Map::new(), None).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let control = svc.status()["control"].clone();
    let sent = sent.lock().unwrap().clone();
    svc.shutdown();
    (out, sent, control)
}

#[test]
fn a_stop_during_the_first_frame_of_direct_control_is_not_lost() {
    let (out, sent, control) = control_while(|svc| {
        svc.stop().unwrap();
    });
    assert_eq!(out["isError"], true, "{out}");
    assert_eq!(control, Value::Null);
    assert_eq!(sent, ["/api/mavlink/manual", "/api/mavlink/hold"]);
    let off = json!({"enabled": false});
    let (out, sent, control) = control_while(move |svc| {
        svc.update_settings(off.as_object().unwrap()).unwrap();
    });
    assert_eq!((&out["isError"], &control), (&json!(true), &Value::Null));
    assert_eq!(sent, ["/api/mavlink/manual", "/api/mavlink/hold"]);
}

#[test]
fn direct_control_that_begins_while_corvus_closes_holds_and_starts_no_thread() {
    let (out, sent, control) = control_while(McpService::shutdown);
    assert_eq!(out["isError"], true, "{out}");
    assert_eq!(control, Value::Null);
    assert_eq!(sent, ["/api/mavlink/manual", "/api/mavlink/hold"]);
}
