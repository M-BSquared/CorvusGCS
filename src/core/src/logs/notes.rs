//! What the operator adds to a review: notes at a moment or a stretch of one
//! log, and named selections of signals for the Plot view. Both are kept under
//! `~/.corvus`, never in the log.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde_json::{json, Map, Value};

use crate::core::Core;
use crate::mission::write_atomic;
use crate::request::Request;
use crate::response::Response;

pub const MAX_NOTES: usize = 200;
pub const MAX_TEXT: usize = 500;
pub const MAX_TEMPLATES: usize = 50;
pub const MAX_NAME: usize = 60;
const MAX_KEY: usize = 200;
/// No log is longer than this many seconds.
const MAX_TIME: f64 = 1e7;

/// One writer at a time: a change reads the file, edits it and writes it back.
static WRITING: Mutex<()> = Mutex::new(());

fn writing() -> MutexGuard<'static, ()> {
    WRITING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The list under `key` in the file at `path`; a missing one is empty.
fn load(path: &Path, key: &str) -> Vec<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get(key).and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

/// A file that no longer reads is put aside before it is replaced.
fn keep_damaged(path: &Path) {
    let damaged = std::fs::read(path).is_ok_and(|b| serde_json::from_slice::<Value>(&b).is_err());
    if damaged {
        let _ = std::fs::rename(path, path.with_extension("damaged"));
    }
}

fn save(path: &Path, doc: &Value) -> Result<(), Response> {
    keep_damaged(path);
    write_atomic(path, ".review-", &format!("{doc:#}\n"))
        .map_err(|e| Response::not_ok(500, &format!("could not save ({e})")))
}

/// Text from a request: control characters dropped, trimmed, cut to `max`.
fn text(payload: &Map<String, Value>, key: &str, max: usize) -> String {
    let raw = payload.get(key).and_then(Value::as_str).unwrap_or("");
    let clean: String = raw.chars().filter(|c| !c.is_control() || *c == '\n').collect();
    clean.trim().chars().take(max).collect()
}

/// A log's notes file. The id is the log's fingerprint, never a path.
fn notes_file(core: &Core, id: &str) -> Option<PathBuf> {
    let valid = id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    valid.then(|| core.paths().join("log-notes").join(format!("{id}.json")))
}

fn unknown_log() -> Response {
    Response::not_ok(400, "id must name a log")
}

pub(super) fn api_notes(core: &Core, req: &Request) -> Response {
    match notes_file(core, req.query.get("id").unwrap_or("")) {
        Some(path) => Response::json(json!({"ok": true, "notes": load(&path, "notes")})),
        None => unknown_log(),
    }
}

/// Adds or changes one note (`note`), or removes one (`remove`).
pub(super) fn api_notes_change(core: &Core, req: &Request) -> Response {
    let payload = req.payload();
    let id = payload.get("id").and_then(Value::as_str).unwrap_or("");
    let Some(path) = notes_file(core, id) else {
        return unknown_log();
    };
    let _writing = writing();
    let mut notes = load(&path, "notes");
    let number = |n: &Value| n.get("id").and_then(Value::as_i64);
    if let Some(gone) = payload.get("remove").and_then(Value::as_i64) {
        notes.retain(|n| number(n) != Some(gone));
    } else {
        let Some(note) = payload.get("note").and_then(Value::as_object) else {
            return Response::not_ok(400, "note must be an object");
        };
        let moment = |key: &str| {
            note.get(key)
                .and_then(Value::as_f64)
                .filter(|t| t.is_finite() && t.abs() <= MAX_TIME)
        };
        let words = text(note, "text", MAX_TEXT);
        let Some(from) = moment("from") else {
            return Response::not_ok(400, "a note needs a time");
        };
        let to = moment("to").unwrap_or(from);
        if words.is_empty() {
            return Response::not_ok(400, "a note needs text");
        }
        let known = note.get("id").and_then(Value::as_i64);
        let this = known.unwrap_or_else(|| notes.iter().filter_map(number).max().unwrap_or(0) + 1);
        let entry = json!({"id": this, "from": from.min(to), "to": from.max(to), "text": words});
        match notes.iter().position(|n| number(n) == Some(this)) {
            Some(at) => notes[at] = entry,
            None if notes.len() >= MAX_NOTES => {
                return Response::not_ok(400, &format!("a log holds at most {MAX_NOTES} notes"));
            }
            None => notes.push(entry),
        }
        let start = |n: &Value| n.get("from").and_then(Value::as_f64).unwrap_or(0.0);
        notes.sort_by(|a, b| start(a).total_cmp(&start(b)));
    }
    let doc = json!({"log": text(payload, "log", 200), "notes": notes});
    match save(&path, &doc) {
        Ok(()) => Response::json(json!({"ok": true, "notes": doc["notes"]})),
        Err(r) => r,
    }
}

fn templates_file(core: &Core) -> PathBuf {
    core.paths().join("plot-templates.json")
}

pub(super) fn api_templates(core: &Core, _req: &Request) -> Response {
    Response::json(json!({"ok": true, "templates": load(&templates_file(core), "templates")}))
}

/// Saves the selection `signals` as `name`, or removes the one named `remove`.
pub(super) fn api_templates_change(core: &Core, req: &Request) -> Response {
    let payload = req.payload();
    let path = templates_file(core);
    let _writing = writing();
    let mut templates = load(&path, "templates");
    let named = |t: &Value, name: &str| t.get("name").and_then(Value::as_str) == Some(name);
    if let Some(gone) = payload.get("remove").and_then(Value::as_str) {
        templates.retain(|t| !named(t, gone));
    } else {
        let name = text(payload, "name", MAX_NAME).replace('\n', " ");
        if name.is_empty() {
            return Response::not_ok(400, "a template needs a name");
        }
        let signals: Vec<&str> = payload
            .get("signals")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= MAX_KEY)
            .take(super::explore::MAX_KEYS)
            .collect();
        if signals.is_empty() {
            return Response::not_ok(400, "a template needs at least one signal");
        }
        let entry = json!({"name": name, "signals": signals});
        match templates.iter().position(|t| named(t, &name)) {
            Some(at) => templates[at] = entry,
            None if templates.len() >= MAX_TEMPLATES => {
                return Response::not_ok(400, &format!("there is room for {MAX_TEMPLATES} templates"));
            }
            None => templates.push(entry),
        }
    }
    let doc = json!({"templates": templates});
    match save(&path, &doc) {
        Ok(()) => Response::json(json!({"ok": true, "templates": doc["templates"]})),
        Err(r) => r,
    }
}
