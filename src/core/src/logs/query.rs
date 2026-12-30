//! The questions a log can be asked without drawing it: which logs there are,
//! which of them stand out, what one holds, a stretch of a signal, a comparison
//! and how a flight ended. The log tools of the MCP server run on these routes,
//! so every answer is short enough to be read as text and says where it goes on.
//!
//! A log is named, never given as a path. Seconds are the ones the review shows,
//! unless a request counts them from a moment of the flight.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::explore::{self, RAW};
use super::flight_review::{self, xs};
use super::routes::{basename, pick, read_capped, review_sensitivity, review_text, service, unavailable, Pick};
use super::service::LOG_SUFFIXES;
use super::{compare, localtime, notes, tlog_review};
use crate::core::Core;
use crate::json::num;
use crate::module::Registry;
use crate::request::Request;
use crate::response::{Body, Response};

/// Characters the rows of one answer may take.
const PAGE_CHARS: usize = 9000;
/// Points of all signals of one answer together.
const POINTS: usize = 400;
/// Signals of one answer.
const SIGNALS: usize = 8;
/// Logs of one digest.
const DIGESTS: usize = 20;
/// No further log is opened for a digest after this long.
const DIGEST_TIME: Duration = Duration::from_secs(20);
/// A recording written to this recently is not finished.
const STILL_WRITTEN_S: f64 = 10.0;
const OPEN_LOGS: usize = 4;
const DIGEST_CACHE: usize = 200;
/// Stretches past a limit that are listed.
const SPANS: usize = 20;

pub(super) fn register(reg: &mut Registry) {
    reg.post("/api/logs/catalog", api_catalog);
    reg.post("/api/logs/digest", api_digest);
    reg.post("/api/logs/overview", api_overview);
    reg.post("/api/logs/find", api_find);
    reg.post("/api/logs/read", api_read);
    reg.post("/api/logs/messages", api_messages);
    reg.post("/api/logs/params", api_params);
    reg.post("/api/logs/compare", api_compare);
    reg.post("/api/logs/crash", api_crash);
    reg.post("/api/logs/note", api_note);
    reg.post("/api/logs/show", api_show);
}

type Answer = Result<Value, Response>;
type Payload = Map<String, Value>;

fn refuse(why: &str) -> Response {
    Response::not_ok(400, why)
}

/// What a refusal said.
fn why(r: Response) -> Value {
    let Body::Bytes(raw) = r.body else {
        return Value::Null;
    };
    serde_json::from_slice::<Value>(&raw).map_or(Value::Null, |v| v["error"].clone())
}

fn respond(answer: Answer) -> Response {
    match answer {
        Ok(mut data) => {
            data["ok"] = Value::Bool(true);
            Response::json(data)
        }
        Err(r) => r,
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Which logs there are
// ---------------------------------------------------------------------------

/// A log on this computer.
#[derive(Clone)]
struct Entry {
    name: String,
    tlog: bool,
    size: u64,
    /// When the flight was, and how that is known.
    at: f64,
    from: &'static str,
    /// Corvus is writing it right now.
    growing: bool,
}

impl Entry {
    fn json(&self) -> Value {
        let mut out = json!({
            "file": self.name,
            "kind": kind(self.tlog),
            "date": date(self.at),
            "date_from": self.from,
            "size_mb": round(self.size as f64 / 1e6, 1),
        });
        if self.growing {
            out["still_recording"] = Value::Bool(true);
        }
        out
    }
}

fn kind(tlog: bool) -> &'static str {
    if tlog {
        "tlog"
    } else {
        "log"
    }
}

fn date(at: f64) -> Value {
    localtime::localtime(at as i64).map_or(Value::Null, |l| l.full().into())
}

fn round(v: f64, digits: i32) -> Value {
    let k = 10f64.powi(digits);
    num((v * k).round() / k)
}

/// Five digits that count, for a value of any size.
fn short(v: f64) -> Value {
    if !v.is_finite() {
        return Value::Null;
    }
    if v == 0.0 {
        return num(0.0);
    }
    let digits = 4 - v.abs().log10().floor() as i32;
    if digits <= 0 {
        return num(v.round());
    }
    round(v, digits.min(12))
}

/// The `2026-12-24_10-30` a downloaded log carries in its name.
fn stamp_of(name: &str) -> Option<f64> {
    let shape = b"dddd-dd-dd_dd-dd";
    let at = name.as_bytes().windows(shape.len()).position(|w| {
        w.iter()
            .zip(shape)
            .all(|(b, s)| if *s == b'd' { b.is_ascii_digit() } else { b == s })
    })?;
    let part = |from: usize, n: usize| name.get(at + from..at + from + n)?.parse::<i32>().ok();
    localtime::mktime(part(0, 4)?, part(5, 2)?, part(8, 2)?, part(11, 2)?, part(14, 2)?, 0)
}

/// Every log and recording, the newest first.
fn catalog(core: &Core) -> Result<Vec<Entry>, Response> {
    let logs = service(core).ok_or_else(unavailable)?;
    let text = |v: &Value| v["name"].as_str().unwrap_or("").to_string();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.map_or(0.0, |d| d.as_secs_f64());
    let mut out: Vec<Entry> = Vec::new();
    for v in logs.saved_logs() {
        let name = text(&v);
        let stamp = stamp_of(&name);
        out.push(Entry {
            tlog: false,
            size: v["size"].as_u64().unwrap_or(0),
            at: stamp.or(v["mtime"].as_f64()).unwrap_or(0.0),
            from: if stamp.is_some() { "file name" } else { "file date" },
            growing: false,
            name,
        });
    }
    for v in logs.local_tlogs() {
        let (started, mtime) = (v["started"].as_f64(), v["mtime"].as_f64());
        out.push(Entry {
            name: text(&v),
            tlog: true,
            size: v["size"].as_u64().unwrap_or(0),
            at: started.or(mtime).unwrap_or(0.0),
            from: if started != mtime { "file name" } else { "file date" },
            growing: mtime.is_some_and(|t| now - t < STILL_WRITTEN_S),
        });
    }
    out.sort_by(|a, b| b.at.total_cmp(&a.at).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

fn text<'a>(p: &'a Payload, key: &str) -> &'a str {
    p.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn count(p: &Payload, key: &str, default: usize, most: usize) -> usize {
    p.get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map_or(default, |n| n as usize)
        .min(most)
}

fn number(p: &Payload, key: &str) -> Option<f64> {
    p.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn texts(p: &Payload, key: &str) -> Vec<String> {
    let all = p.get(key).and_then(Value::as_array).into_iter().flatten();
    all.filter_map(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// The rows from `offset` on that fit one answer, and where the next begins.
fn page(rows: Vec<Value>, offset: usize, limit: usize, room: usize) -> (Vec<Value>, Value) {
    let total = rows.len();
    let (mut out, mut used) = (Vec::new(), 0);
    for row in rows.into_iter().skip(offset).take(limit.max(1)) {
        used += row.to_string().chars().count() + 1;
        if used > room && !out.is_empty() {
            break;
        }
        out.push(row);
    }
    let next = offset + out.len();
    let more = if next < total { json!(next) } else { Value::Null };
    (out, more)
}

fn api_catalog(core: &Core, req: &Request) -> Response {
    respond(list(core, req.payload()))
}

fn list(core: &Core, p: &Payload) -> Answer {
    let wanted = text(p, "kind");
    if !["", "all", "log", "tlog"].contains(&wanted) {
        return Err(refuse("kind must be all, log or tlog"));
    }
    let words = text(p, "text").to_lowercase();
    let all: Vec<Value> = catalog(core)?
        .iter()
        .filter(|e| ["", "all", kind(e.tlog)].contains(&wanted) && e.name.to_lowercase().contains(&words))
        .map(Entry::json)
        .collect();
    let total = all.len();
    let (logs, next) = page(
        all,
        count(p, "offset", 0, 1_000_000),
        count(p, "limit", 30, 100),
        PAGE_CHARS,
    );
    let status = service(core).ok_or_else(unavailable)?.status();
    Ok(json!({
        "logs": logs, "total": total, "next_offset": next,
        "vehicle": {"connected": status["connected"], "state": status["state"],
                    "percent": status["percent"], "message": status["message"]},
    }))
}

// ---------------------------------------------------------------------------
// Opening one
// ---------------------------------------------------------------------------

/// A file and the version of it that was read.
type Key = (PathBuf, u64, i128, &'static str);

/// A log with everything the questions need.
struct Opened {
    entry: Entry,
    path: PathBuf,
    base: i128,
    review: Arc<Value>,
    doc: Value,
}

static OPENED: Mutex<Vec<(Key, Arc<Opened>)>> = Mutex::new(Vec::new());
static DIGESTED: Mutex<Vec<(Key, Value)>> = Mutex::new(Vec::new());

/// The entry `cache` has under `key`, now its newest.
fn cached<T: Clone>(cache: &Mutex<Vec<(Key, T)>>, key: &Key) -> Option<T> {
    let mut all = lock(cache);
    let at = all.iter().position(|(k, _)| k == key)?;
    let entry = all.remove(at);
    let hit = entry.1.clone();
    all.push(entry);
    Some(hit)
}

fn keep<T>(cache: &Mutex<Vec<(Key, T)>>, key: Key, value: T, most: usize) {
    let mut all = lock(cache);
    all.retain(|(k, _)| *k != key);
    all.push((key, value));
    let over = all.len().saturating_sub(most);
    all.drain(..over);
}

/// The log a request means: a name of the list, or `latest`, the newest that is
/// complete.
fn resolve(core: &Core, name: &str) -> Result<(Entry, PathBuf), Response> {
    if name.is_empty() {
        return Err(refuse("file is required"));
    }
    let all = catalog(core)?;
    let name = basename(name);
    let found = if name.eq_ignore_ascii_case("latest") {
        all.iter().find(|e| !e.growing).or(all.first())
    } else {
        all.iter().find(|e| e.name == name)
    };
    let Some(entry) = found.cloned() else {
        let why = if all.is_empty() {
            "there are no logs on this computer yet".to_string()
        } else {
            format!("there is no log called {name}")
        };
        return Err(Response::not_ok(404, &why));
    };
    let logs = service(core).ok_or_else(unavailable)?;
    let (folder, suffixes): (String, &[&str]) = if entry.tlog {
        (logs.resolve_tlog_dir(), &[".tlog"])
    } else {
        let dir = logs.status()["dir"].as_str().unwrap_or("").to_string();
        (dir, &LOG_SUFFIXES)
    };
    match pick(
        &folder,
        &entry.name,
        suffixes,
        "no log folder configured",
        "unknown log file",
    ) {
        Pick::Refused(r) => Err(r),
        Pick::Target(path) => Ok((entry, path)),
    }
}

fn key_of(path: &Path, sensitivity: &'static str) -> Key {
    let meta = std::fs::metadata(path).ok();
    let time = meta.as_ref().and_then(|m| m.modified().ok());
    let time = time.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    (
        path.to_path_buf(),
        meta.map_or(0, |m| m.len()),
        time.map_or(0, |d| d.as_nanos() as i128),
        sensitivity,
    )
}

/// Runs an analysis; a log that makes it panic is refused, not fatal.
fn guarded<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, Response> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
        Ok(Ok(found)) => Ok(found),
        Ok(Err(why)) => Err(refuse(&why)),
        Err(_) => Err(refuse("could not analyse this log")),
    }
}

fn open(core: &Core, name: &str) -> Result<Arc<Opened>, Response> {
    let (entry, path) = resolve(core, name)?;
    let sensitivity = review_sensitivity(core);
    let key = key_of(&path, sensitivity);
    if let Some(hit) = cached(&OPENED, &key) {
        return Ok(hit);
    }
    let blob = read_capped(&path)?;
    let opened = guarded(|| {
        let (review, base) = if entry.tlog {
            let review = tlog_review::review_file(&path, &entry.name, sensitivity).map_err(|e| e.0)?;
            (review, 0)
        } else {
            let found = flight_review::reviewed_file(&path, &entry.name, sensitivity).map_err(review_text)?;
            (found.data, found.base)
        };
        let doc = explore::describe(&blob, entry.tlog, &review, base)?;
        Ok(Opened {
            entry,
            path: path.clone(),
            base,
            review,
            doc,
        })
    })?;
    let opened = Arc::new(opened);
    keep(&OPENED, key, Arc::clone(&opened), OPEN_LOGS);
    Ok(opened)
}

fn asked(core: &Core, p: &Payload) -> Result<Arc<Opened>, Response> {
    open(core, text(p, "file"))
}

fn array(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// A finding without what is said of it at length.
fn brief(f: &Value) -> Value {
    json!({"level": f["level"], "text": f["text"], "t": f["t"], "mode": f["mode"]})
}

fn serious<'a>(review: &'a Value, level: &'a str) -> impl Iterator<Item = &'a Value> {
    array(&review["findings"]).iter().filter(move |f| f["level"] == level)
}

/// When it was armed the first and disarmed the last time.
fn flown(review: &Value) -> Option<(f64, f64)> {
    let armed = array(&review["armed"]);
    Some((armed.first()?["start"].as_f64()?, armed.last()?["end"].as_f64()?))
}

impl Opened {
    /// The points of a signal of the review's own plots.
    fn plain(&self, signal: &Value) -> Option<explore::Line> {
        plain(&self.review, signal)
    }

    fn signal(&self, key: &str) -> Option<&Value> {
        array(&self.doc["signals"]).iter().find(|s| s["key"] == key)
    }

    /// The raw signal called `key`, without its mark: message, field and unit.
    fn raw(&self, key: &str) -> Option<(&Value, &str)> {
        let bare = key.strip_prefix(RAW).unwrap_or(key);
        array(&self.doc["raw"]).iter().find_map(|m| {
            let field = bare.strip_prefix(&message_key(m))?.strip_prefix('/')?;
            let found = array(&m["fields"]).iter().find(|f| f[0] == field)?;
            Some((m, found[1].as_str().unwrap_or("")))
        })
    }

    /// How the views write a signal of this log.
    fn written(&self, key: &str) -> Option<String> {
        if self.signal(key).is_some() {
            return Some(key.to_string());
        }
        self.raw(key)
            .map(|_| format!("{RAW}{}", key.strip_prefix(RAW).unwrap_or(key)))
    }

    /// A moment of the flight, in the seconds of the log.
    fn moment(&self, name: &str) -> Result<f64, Response> {
        if name.is_empty() {
            return Ok(0.0);
        }
        if !notes::MOMENTS.contains(&name) {
            let known = notes::MOMENTS.join(", ");
            return Err(refuse(&format!("around must be one of {known}")));
        }
        self.doc["moments"][name].as_f64().ok_or_else(|| {
            let what = if name == "impact" {
                "no impact"
            } else {
                "no end of a flight"
            };
            refuse(&format!("{} has {what} to count from", self.entry.name))
        })
    }
}

fn message_key(m: &Value) -> String {
    let name = m["name"].as_str().unwrap_or("");
    match m["instance"].as_str() {
        Some(i) => format!("{name}#{i}"),
        None => name.to_string(),
    }
}

fn plain(review: &Value, signal: &Value) -> Option<explore::Line> {
    let at = |key: &str| signal[key].as_u64().and_then(|n| usize::try_from(n).ok());
    let series = review["plots"].get(at("plot")?)?["series"].get(at("series")?)?;
    let scale = signal["scale"].as_f64().unwrap_or(1.0);
    let y = array(&series["y"]).iter();
    let y = y.map(|v| v.as_f64().map_or(f64::NAN, |v| v * scale)).collect();
    Some((xs(series), y))
}

// ---------------------------------------------------------------------------
// Which of them stand out
// ---------------------------------------------------------------------------

fn api_digest(core: &Core, req: &Request) -> Response {
    respond(digests(core, req.payload()))
}

/// The numbers and the end of each log named in `files`, or of the newest ones.
fn digests(core: &Core, p: &Payload) -> Answer {
    let mut files = texts(p, "files");
    if files.len() > DIGESTS {
        return Err(refuse(&format!("at most {DIGESTS} logs at once")));
    }
    if files.is_empty() {
        let wanted = text(p, "kind");
        if !["", "all", "log", "tlog"].contains(&wanted) {
            return Err(refuse("kind must be all, log or tlog"));
        }
        let all = catalog(core)?.into_iter();
        files = all
            .filter(|e| ["", "all", kind(e.tlog)].contains(&wanted))
            .skip(count(p, "offset", 0, 1_000_000))
            .take(count(p, "newest", 10, DIGESTS).max(1))
            .map(|e| e.name)
            .collect();
    }
    let sensitivity = review_sensitivity(core);
    let began = Instant::now();
    let (mut rows, mut unread, mut damaged) = (Vec::new(), Vec::new(), Vec::new());
    for name in files {
        let (entry, path) = resolve(core, &name)?;
        let key = key_of(&path, sensitivity);
        if let Some(row) = cached(&DIGESTED, &key) {
            rows.push(row);
            continue;
        }
        if began.elapsed() > DIGEST_TIME || core.is_stopping() {
            unread.push(name);
            continue;
        }
        let row = read_capped(&path).and_then(|blob| {
            guarded(|| {
                let (review, flight) = if entry.tlog {
                    let review = tlog_review::review_bytes_uncached(&blob, &entry.name, sensitivity);
                    (review.map_err(|e| e.0)?, tlog_review::flight(&blob).map_err(|e| e.0)?)
                } else {
                    flight_review::judged(&blob, &entry.name, sensitivity).map_err(|e| e.0)?
                };
                let end = flight.evidence(array(&review["findings"]));
                Ok(digest(&entry, &review, &end))
            })
        });
        match row {
            Ok(row) => {
                keep(&DIGESTED, key, row.clone(), DIGEST_CACHE);
                rows.push(row);
            }
            Err(r) => damaged.push(json!({"file": entry.name, "error": why(r)})),
        }
    }
    stand_out(&mut rows);
    let total = rows.len();
    let (logs, more) = page(rows, 0, DIGESTS, PAGE_CHARS);
    if let Some(from) = more.as_u64() {
        let from = usize::try_from(from).unwrap_or(total);
        unread.push(format!(
            "{} more rows that did not fit; ask for fewer logs",
            total - from
        ));
    }
    Ok(json!({"logs": logs, "unread": unread, "damaged": damaged}))
}

fn digest(entry: &Entry, review: &Value, end: &Value) -> Value {
    let signals = explore::signals(review);
    let range = flown(review);
    let highest = |key: &str| {
        let (x, y) = plain(review, signals.iter().find(|s| s["key"] == key)?)?;
        let range = range?;
        let top = compare::fact(&x, &y, range, compare::How::Highest)?;
        let ground = x.iter().zip(&y).find(|(x, y)| **x >= range.0 && y.is_finite())?;
        Some(if key == "altitude" { top - ground.1 } else { top })
    };
    let mut worst: Vec<&Value> = serious(review, "critical").collect();
    worst.extend(serious(review, "warning"));
    let (critical, all) = (serious(review, "critical").count(), worst.len());
    let headlines: Vec<&Value> = worst.iter().take(3).map(|f| &f["text"]).collect();
    let mut out = entry.json();
    let flew = !matches!(end["verdict"].as_str(), Some("never_flew"));
    let s = &review["summary"];
    out["vehicle"] = json!([s["airframe"], s["sw"]]);
    out["duration_s"] = s["duration_s"].clone();
    out["armed_s"] = s["armed_s"].clone();
    out["flew"] = flew.into();
    out["max_height_m"] = highest("altitude").map_or(Value::Null, |v| round(v, 1));
    out["max_speed_m_s"] = highest("groundspeed").map_or(Value::Null, |v| round(v, 1));
    out["modes"] = s["modes_flown"].clone();
    out["critical"] = critical.into();
    out["warnings"] = (all - critical).into();
    out["headlines"] = json!(headlines);
    out["end"] = end["verdict"].clone();
    out
}

/// Ranks what is worth looking at among `rows`, each with the reasons why.
fn stand_out(rows: &mut [Value]) {
    let most = |key: &str| {
        let of = |r: &Value| r[key].as_f64().filter(|_| r["flew"] == true);
        let best = rows.iter().filter_map(of).fold(0.0, f64::max);
        // two that share the top do not stand out
        let holders = rows.iter().filter_map(of).filter(|v| *v == best).count();
        (rows.len() > 1 && best > 0.0 && holders == 1).then_some(best)
    };
    let records = [
        ("armed_s", most("armed_s"), "the longest flight of these"),
        ("max_height_m", most("max_height_m"), "the highest of these"),
        ("max_speed_m_s", most("max_speed_m_s"), "the fastest of these"),
    ];
    let twins: Vec<Option<String>> = rows.iter().map(|r| twin(r, rows)).collect();
    for (row, twin) in rows.iter_mut().zip(twins) {
        let mut why: Vec<String> = Vec::new();
        let mut score = match row["end"].as_str() {
            Some("crash") => {
                why.push("it looks like a crash".into());
                100
            }
            Some("hard_landing") => {
                why.push("it came down hard".into());
                60
            }
            Some("ends_in_flight") => {
                why.push("the log ends in the air".into());
                50
            }
            _ => 0,
        };
        let of = |key: &str| row[key].as_u64().unwrap_or(0);
        let (critical, warnings) = (of("critical"), of("warnings"));
        if critical > 0 {
            why.push(counted(critical, "critical finding"));
        }
        if warnings > 0 {
            why.push(counted(warnings, "warning"));
        }
        score += critical.min(3) * 15 + warnings.min(4) * 5;
        for (key, best, text) in &records {
            if best.is_some() && row[*key].as_f64() == *best {
                why.push((*text).into());
                score += 5;
            }
        }
        if row["flew"] != true {
            why = vec!["it never flew".into()];
            score = 0;
        }
        row["interest"] = score.into();
        row["why"] = json!(why);
        if let Some(name) = twin {
            row["probably_same_flight_as"] = name.into();
        }
    }
}

/// The recording of the flight an on-board log is of, or the other way round:
/// armed as long, on the same day.
fn twin(row: &Value, rows: &[Value]) -> Option<String> {
    let armed = |r: &Value| r["armed_s"].as_f64().unwrap_or(0.0);
    let day = |r: &Value| r["date"].as_str().unwrap_or("").chars().take(10).collect::<String>();
    let long = armed(row);
    let other = rows
        .iter()
        .find(|r| long > 10.0 && r["kind"] != row["kind"] && day(r) == day(row) && (armed(r) - long).abs() < 2.0)?;
    other["file"].as_str().map(String::from)
}

// ---------------------------------------------------------------------------
// What one holds
// ---------------------------------------------------------------------------

fn api_overview(core: &Core, req: &Request) -> Response {
    respond(overview(core, req.payload()))
}

fn overview(core: &Core, p: &Payload) -> Answer {
    let log = asked(core, p)?;
    let (review, doc) = (&log.review, &log.doc);
    let s = &review["summary"];
    let findings: Vec<Value> = ["critical", "warning", "note", "info"]
        .iter()
        .flat_map(|l| serious(review, l))
        .map(|f| json!({"level": f["level"], "text": f["text"], "detail": f["detail"], "t": f["t"], "mode": f["mode"]}))
        .collect();
    let spans = |key: &str| -> Vec<Value> { array(&review[key]).iter().take(60).cloned().collect() };
    let modes: Vec<Value> = spans("modes")
        .iter()
        .map(|m| json!([m["mode"], m["start"], m["end"]]))
        .collect();
    let armed: Vec<Value> = spans("armed").iter().map(|a| json!([a["start"], a["end"]])).collect();
    let (findings, more) = page(findings, count(p, "offset", 0, 1000), 100, PAGE_CHARS - 2500);
    let mine = notes::of_log(core, doc["id"].as_str().unwrap_or(""));
    let mut out = log.entry.json();
    out["stack"] = doc["stack"].clone();
    out["vehicle"] = json!({"airframe": s["airframe"], "firmware": s["sw"], "board": s["hw"]});
    out["duration_s"] = s["duration_s"].clone();
    out["armed_s"] = s["armed_s"].clone();
    out["moments"] = doc["moments"].clone();
    out["takeoff_found_by"] = doc["anchor"]["kind"].clone();
    out["end"] =
        json!({"verdict": doc["crash"]["verdict"], "t": doc["crash"]["t"], "evidence": doc["crash"]["evidence"]});
    out["findings"] = json!(findings);
    out["next_offset"] = more;
    out["modes"] = json!(modes);
    out["armed"] = json!(armed);
    out["notes"] = page(mine, 0, 50, 1500).0.into();
    out["holds"] = json!({"messages": array(&review["messages"]).len(), "raw_messages": array(&doc["raw"]).len(),
                          "parameters": doc["params"].as_object().map_or(0, Map::len)});
    Ok(out)
}

fn api_find(core: &Core, req: &Request) -> Response {
    respond(find(core, req.payload()))
}

/// The signals whose name holds every word of `text`; without any, the plain
/// signals and the messages the rest are fields of.
fn find(core: &Core, p: &Payload) -> Answer {
    let log = asked(core, p)?;
    let asked = text(p, "text").to_lowercase();
    let words: Vec<&str> = asked.split_whitespace().collect();
    let fits = |t: &str| {
        let t = t.to_lowercase();
        words.iter().all(|w| t.contains(w))
    };
    let mut rows: Vec<Value> = Vec::new();
    for s in array(&log.doc["signals"]) {
        let of = |k: &str| s[k].as_str().unwrap_or("");
        let own = of("scope") == "log";
        if fits(&format!("{} {} {}", of("key"), of("name"), of("group"))) && (!words.is_empty() || !own) {
            rows.push(json!({"key": s["key"], "name": s["name"], "unit": s["unit"], "group": s["group"]}));
        }
    }
    for m in array(&log.doc["raw"]) {
        let name = message_key(m);
        if words.is_empty() {
            rows.push(json!({"message": name, "samples": m["count"], "fields": array(&m["fields"]).len()}));
            continue;
        }
        for f in array(&m["fields"]) {
            let key = format!("{name}/{}", f[0].as_str().unwrap_or(""));
            if fits(&key) {
                rows.push(json!({"key": key, "unit": f[1], "samples": m["count"]}));
            }
        }
    }
    let total = rows.len();
    let (signals, next) = page(rows, count(p, "offset", 0, 1_000_000), 300, PAGE_CHARS);
    Ok(json!({"file": log.entry.name, "signals": signals, "total": total, "next_offset": next}))
}

fn api_read(core: &Core, req: &Request) -> Response {
    respond(read(core, req.payload()))
}

/// One signal in a stretch of time, as numbers and as a few of its points.
struct Reading {
    key: String,
    head: Value,
    line: explore::Line,
}

/// Every signal of `keys` with all the samples there are.
fn readings(log: &Opened, keys: &[String]) -> Result<Vec<Reading>, Response> {
    let unknown: Vec<&str> = keys
        .iter()
        .filter(|k| log.written(k).is_none())
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        let why = format!("{} has no signal called {}", log.entry.name, unknown.join(", "));
        return Err(Response::not_ok(404, &why));
    }
    let bare = |k: &String| k.strip_prefix(RAW).unwrap_or(k).to_string();
    let raw: Vec<String> = keys.iter().filter(|k| log.signal(k).is_none()).map(bare).collect();
    let mut lines = if raw.is_empty() {
        Vec::new()
    } else {
        let blob = read_capped(&log.path)?;
        guarded(|| explore::samples(&blob, log.entry.tlog, &raw, log.base))?
    }
    .into_iter();
    Ok(keys
        .iter()
        .map(|key| match log.signal(key) {
            Some(s) => Reading {
                key: key.clone(),
                head: json!({"key": key, "name": s["name"], "unit": s["unit"]}),
                line: log.plain(s).unwrap_or_default(),
            },
            None => Reading {
                head: json!({"key": bare(key), "unit": log.raw(key).map_or("", |r| r.1)}),
                key: bare(key),
                line: lines.next().unwrap_or_default(),
            },
        })
        .collect())
}

/// The stretch a request asks about, in the seconds of the log.
fn range_of(log: &Opened, p: &Payload) -> Result<(f64, f64), Response> {
    let at = log.moment(text(p, "around"))?;
    let from = number(p, "from").map_or(f64::NEG_INFINITY, |t| t + at);
    let to = number(p, "to").map_or(f64::INFINITY, |t| t + at);
    if from >= to {
        return Err(refuse("from must be before to"));
    }
    Ok((from, to))
}

fn inside(line: &explore::Line, range: (f64, f64)) -> explore::Line {
    line.0
        .iter()
        .zip(&line.1)
        .filter(|(t, v)| **t >= range.0 && **t <= range.1 && v.is_finite())
        .map(|(t, v)| (*t, *v))
        .unzip()
}

/// Lowest, highest, average, first and last.
fn statistics(line: &explore::Line, out: &mut Value) {
    let all = || line.0.iter().zip(&line.1);
    let point = |p: Option<(&f64, &f64)>| p.map_or(Value::Null, |(t, v)| json!([round(*t, 3), short(*v)]));
    out["samples"] = line.0.len().into();
    if line.0.is_empty() {
        return;
    }
    out["min"] = point(all().min_by(|a, b| a.1.total_cmp(b.1)));
    out["max"] = point(all().max_by(|a, b| a.1.total_cmp(b.1)));
    out["average"] = short(line.1.iter().sum::<f64>() / line.1.len() as f64);
    out["first"] = point(all().next());
    out["last"] = point(all().next_back());
}

/// The stretches in which a signal is past a limit: start, end and the value
/// furthest past it.
fn past(line: &explore::Line, limit: f64, above: bool) -> Vec<[f64; 3]> {
    let mut out: Vec<[f64; 3]> = Vec::new();
    let mut open = false;
    for (t, v) in line.0.iter().zip(&line.1) {
        let over = if above { *v > limit } else { *v < limit };
        match out.last_mut().filter(|_| open && over) {
            Some(span) => {
                span[1] = *t;
                span[2] = if above { span[2].max(*v) } else { span[2].min(*v) };
            }
            None if over => out.push([*t, *t, *v]),
            None => {}
        }
        open = over;
    }
    out
}

fn read(core: &Core, p: &Payload) -> Answer {
    let keys = texts(p, "signals");
    if keys.is_empty() || keys.len() > SIGNALS {
        return Err(refuse(&format!("signals must name 1 to {SIGNALS} signals")));
    }
    let log = asked(core, p)?;
    let range = range_of(&log, p)?;
    let each = count(p, "points", 40, POINTS).min(POINTS / keys.len());
    let limit = [("above", true), ("below", false)]
        .iter()
        .find_map(|(k, up)| Some((number(p, k)?, *up)));
    let mut rows = Vec::new();
    for r in readings(&log, &keys)? {
        let line = inside(&r.line, range);
        let mut row = r.head;
        statistics(&line, &mut row);
        if log.signal(&r.key).is_some() {
            // the review keeps the largest value of each stretch, no more
            row["thinned"] = Value::Bool(r.line.0.len() >= 1000);
        }
        if let Some((limit, up)) = limit {
            let spans = past(&line, limit, up);
            let total: f64 = spans.iter().map(|s| s[1] - s[0]).sum();
            let shown = spans.iter().take(SPANS);
            row["past_limit"] = json!({
                "times": spans.len(), "seconds": round(total, 2),
                "spans": shown.map(|s| json!([round(s[0], 2), round(s[1], 2), short(s[2])])).collect::<Vec<_>>(),
            });
        }
        if each > 0 {
            let (t, v) = explore::thin(line.0, line.1, each);
            let points = t.iter().zip(&v).map(|(t, v)| json!([round(*t, 3), short(*v)]));
            row["points"] = points.collect::<Vec<_>>().into();
        }
        rows.push(row);
    }
    Ok(json!({"file": log.entry.name, "moments": log.doc["moments"], "signals": rows}))
}

fn api_messages(core: &Core, req: &Request) -> Response {
    respond(messages(core, req.payload()))
}

fn messages(core: &Core, p: &Payload) -> Answer {
    let log = asked(core, p)?;
    let range = range_of(&log, p)?;
    let words = text(p, "text").to_lowercase();
    let problems = p.get("problems_only") == Some(&Value::Bool(true));
    let all = array(&log.review["messages"]);
    let rows: Vec<Value> = all
        .iter()
        .filter(|m| {
            let quiet = matches!(m["level"].as_str(), Some("info" | "debug" | "notice"));
            let t = m["t"].as_f64().unwrap_or(0.0);
            let said = m["text"].as_str().unwrap_or("").to_lowercase();
            t >= range.0 && t <= range.1 && said.contains(&words) && !(problems && quiet)
        })
        .map(|m| json!([m["t"], m["level"], m["text"]]))
        .collect();
    let total = rows.len();
    let (rows, next) = page(rows, count(p, "offset", 0, 1_000_000), 300, PAGE_CHARS);
    Ok(
        json!({"file": log.entry.name, "messages": rows, "total": total, "next_offset": next,
              "only_the_last_300_are_kept": all.len() >= 300}),
    )
}

fn api_params(core: &Core, req: &Request) -> Response {
    respond(params(core, req.payload()))
}

fn params(core: &Core, p: &Payload) -> Answer {
    let log = asked(core, p)?;
    let words = text(p, "text").to_lowercase();
    let rows: Vec<Value> = log.doc["params"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(n, _)| n.to_lowercase().contains(&words))
        .map(|(n, v)| json!([n, v]))
        .collect();
    let total = rows.len();
    let (rows, next) = page(rows, count(p, "offset", 0, 1_000_000), 400, PAGE_CHARS);
    Ok(
        json!({"file": log.entry.name, "stack": log.doc["stack"], "parameters": rows,
              "total": total, "next_offset": next}),
    )
}

// ---------------------------------------------------------------------------
// Several against each other, and how one ended
// ---------------------------------------------------------------------------

fn api_compare(core: &Core, req: &Request) -> Response {
    respond(compared(core, req.payload()))
}

/// The logs a request names, each once.
fn asked_logs(core: &Core, p: &Payload, least: usize) -> Result<Vec<Arc<Opened>>, Response> {
    let files = texts(p, "files");
    if files.len() < least || files.len() > compare::MAX_LOGS {
        return Err(refuse(&format!(
            "files must name {least} to {} logs",
            compare::MAX_LOGS
        )));
    }
    let mut out: Vec<Arc<Opened>> = Vec::new();
    for name in &files {
        let log = open(core, name)?;
        if out.iter().any(|o| o.path == log.path) {
            return Err(refuse(&format!("{} is named twice", log.entry.name)));
        }
        out.push(log);
    }
    Ok(out)
}

fn meaning(log: &Opened) -> (&str, &str) {
    let of = |k: &str| log.doc[k].as_str().unwrap_or("");
    (of("stack"), of("kind"))
}

fn compared(core: &Core, p: &Payload) -> Answer {
    let extra = texts(p, "signals");
    if extra.len() > SIGNALS {
        return Err(refuse(&format!("signals must name at most {SIGNALS} signals")));
    }
    let logs = asked_logs(core, p, 2)?;
    // a stretch is counted from takeoff, so it means the same in every log
    let (from, to) = (number(p, "from"), number(p, "to"));
    if from.zip(to).is_some_and(|(a, b)| a >= b) {
        return Err(refuse("from must be before to"));
    }
    let range = |log: &Opened| {
        let at = log.doc["anchor"]["t"].as_f64().unwrap_or(0.0);
        let whole = flown(&log.review).unwrap_or((f64::NEG_INFINITY, f64::INFINITY));
        (from.map_or(whole.0, |t| t + at), to.map_or(whole.1, |t| t + at))
    };
    let heads: Vec<Value> = logs
        .iter()
        .map(|l| {
            let mut head = l.entry.json();
            let listed = |level: &str| serious(&l.review, level).map(brief).collect::<Vec<_>>();
            let problems: Vec<Value> = [listed("critical"), listed("warning")].concat();
            head["stack"] = l.doc["stack"].clone();
            head["firmware"] = l.review["summary"]["sw"].clone();
            head["armed_s"] = l.review["summary"]["armed_s"].clone();
            head["takeoff"] = json!([l.doc["anchor"]["t"], l.doc["anchor"]["kind"]]);
            head["modes"] = l.review["summary"]["modes_flown"].clone();
            head["end"] = l.doc["crash"]["verdict"].clone();
            head["problems"] = page(problems, 0, 12, 1200).0.into();
            head
        })
        .collect();
    let mut facts = Vec::new();
    for (name, key, how) in compare::FACTS {
        let mut first: Option<(&Opened, &Value)> = None;
        let values: Vec<Value> = logs
            .iter()
            .map(|l| {
                let Some(s) = l.signal(key) else {
                    return Value::Null;
                };
                let (base, _) = *first.get_or_insert((l, s));
                if !compare::comparable(s["scope"].as_str().unwrap_or(""), meaning(base), meaning(l)) {
                    return Value::Null;
                }
                let line = l.plain(s).unwrap_or_default();
                compare::fact(&line.0, &line.1, range(l), how).map_or(Value::Null, short)
            })
            .collect();
        if values.iter().filter(|v| !v.is_null()).count() > 1 {
            let unit = first.map_or(Value::Null, |f| f.1["unit"].clone());
            facts.push(json!({"name": name, "unit": unit, "values": values}));
        }
    }
    let mut signals = Vec::new();
    for key in &extra {
        let mut of = Vec::new();
        for l in &logs {
            if l.written(key).is_none() {
                of.push(Value::Null);
                continue;
            }
            for r in readings(l, std::slice::from_ref(key))? {
                let mut row = json!({"unit": r.head["unit"]});
                statistics(&inside(&r.line, range(l)), &mut row);
                of.push(row);
            }
        }
        signals.push(json!({"key": key, "of_each_log": of}));
    }
    let (changed, total) = changed(&logs);
    let (changed, next) = page(changed, count(p, "offset", 0, 100_000), 200, 3500);
    Ok(json!({
        "logs": heads, "facts": facts, "signals": signals,
        "parameters": {"changed": changed, "total": total, "next_offset": next},
        "values_are_in_the_order_of": "logs",
    }))
}

/// The parameters that differ between the logs of the first one's autopilot,
/// and how many; `None` when no two can be compared.
fn changed(logs: &[Arc<Opened>]) -> (Vec<Value>, Value) {
    let of = |l: &Opened| l.doc["params"].as_object().filter(|p| !p.is_empty()).cloned();
    let Some(first) = logs.first() else {
        return (Vec::new(), Value::Null);
    };
    let sets: Vec<Option<Payload>> = logs
        .iter()
        .map(|l| of(l).filter(|_| l.doc["stack"] == first.doc["stack"]))
        .collect();
    let known: Vec<&Payload> = sets.iter().flatten().collect();
    if sets.first().is_none_or(Option::is_none) || known.len() < 2 {
        return (Vec::new(), Value::Null);
    }
    let mut names: Vec<&String> = known.iter().flat_map(|p| p.keys()).collect();
    names.sort();
    names.dedup();
    let rows: Vec<Value> = names
        .into_iter()
        .filter_map(|n| {
            let values: Vec<f64> = known.iter().filter_map(|p| p.get(n)?.as_f64()).collect();
            let first = values.first()?;
            let same = !values.iter().any(|v| compare::differ(*first, *v));
            (!same).then(|| {
                let each = sets.iter().map(|s| s.as_ref()?.get(n).cloned());
                json!([n, each.collect::<Vec<Option<Value>>>()])
            })
        })
        .collect();
    let total = rows.len().into();
    (rows, total)
}

fn api_crash(core: &Core, req: &Request) -> Response {
    respond(asked(core, req.payload()).map(|log| {
        let mut out = log.doc["crash"].clone();
        if !out.is_object() {
            out = json!({"verdict": "unknown", "evidence": ["This log could not be read for how the flight ended."]});
        }
        // a long finding list would push the answer past what is read
        for (list, room) in [("leads", 3000), ("timeline", 4000)] {
            let rows = array(&out[list]).to_vec();
            out[list] = page(rows, 0, 40, room).0.into();
        }
        out["file"] = log.entry.name.clone().into();
        out["kind"] = kind(log.entry.tlog).into();
        out["stack"] = log.doc["stack"].clone();
        out["date"] = date(log.entry.at);
        out
    }))
}

/// Adds a note to a log by its name, or removes one by its number.
fn api_note(core: &Core, req: &Request) -> Response {
    let p = req.payload();
    let log = match asked(core, p) {
        Ok(log) => log,
        Err(r) => return r,
    };
    let mut change = json!({"id": log.doc["id"], "log": log.entry.name});
    if let Some(gone) = p.get("remove").and_then(Value::as_i64) {
        let mine = notes::of_log(core, log.doc["id"].as_str().unwrap_or(""));
        if !mine.iter().any(|n| n["id"] == gone) {
            return Response::not_ok(404, "this log has no note with that number");
        }
        change["remove"] = gone.into();
    } else {
        let at = match log.moment(text(p, "around")) {
            Ok(at) => at,
            Err(r) => return r,
        };
        let moment = |key: &str| number(p, key).map_or(Value::Null, |t| num(t + at));
        change["note"] = json!({"from": moment("from"), "to": moment("to"), "text": p.get("text")});
    }
    change
        .as_object()
        .map_or_else(|| refuse("not a note"), |c| notes::change(core, c))
}

// ---------------------------------------------------------------------------
// Putting it on the screen
// ---------------------------------------------------------------------------

fn counted(n: u64, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Whether the Compare view offers `key`: two of the logs hold it and mean the
/// same by it, or there is only one log.
fn drawn_together(logs: &[Arc<Opened>], key: &str) -> bool {
    let held: Vec<(&Arc<Opened>, &str)> = logs
        .iter()
        .filter_map(|l| Some((l, l.signal(key)?["scope"].as_str().unwrap_or(""))))
        .collect();
    let pair = |i: usize| {
        let (a, scope) = held[i];
        held[i + 1..]
            .iter()
            .any(|(b, _)| compare::comparable(scope, meaning(a), meaning(b)))
    };
    (0..held.len()).any(pair) || (logs.len() == 1 && !held.is_empty())
}

fn api_show(core: &Core, req: &Request) -> Response {
    respond(show(core, req.payload()))
}

/// Asks the windows to open logs in the Review, Plot or Compare view. Seconds
/// are those of the log, or from takeoff where several stand in one diagram.
fn show(core: &Core, p: &Payload) -> Answer {
    let logs = asked_logs(core, p, 1)?;
    let mut keys = texts(p, "signals");
    let mut window = p.clone();
    let name = text(p, "template");
    if !name.is_empty() {
        let all = notes::templates(core);
        let Some(t) = all.iter().find(|t| t["name"] == name) else {
            return Err(Response::not_ok(404, &format!("there is no template called {name}")));
        };
        if keys.is_empty() {
            keys = texts(t.as_object().unwrap_or(p), "signals");
        }
        if number(p, "from").is_none() && number(p, "to").is_none() {
            for k in ["from", "to", "around"] {
                window.insert(k.into(), t["window"][k].clone());
            }
        }
    }
    let view = match text(p, "view") {
        "" if logs.len() > 1 => "compare",
        "" if keys.is_empty() => "review",
        "" => "plot",
        v @ ("review" | "plot" | "compare") => v,
        _ => return Err(refuse("view must be review, plot or compare")),
    };
    if view != "compare" && logs.len() > 1 {
        return Err(refuse("only the compare view takes more than one log"));
    }
    if keys.len() > SIGNALS {
        return Err(refuse(&format!("at most {SIGNALS} signals at once")));
    }
    let mut signals = Vec::new();
    let mut missing = Vec::new();
    for key in &keys {
        // the Compare view draws what the logs share, never a raw signal
        let found = if view == "compare" {
            drawn_together(&logs, key).then(|| key.clone())
        } else {
            logs.iter().find_map(|l| l.written(key))
        };
        match found {
            Some(k) => signals.push(k),
            None => missing.push(key.clone()),
        }
    }
    if signals.is_empty() && !keys.is_empty() {
        let why = if view == "compare" {
            format!(
                "the Compare view cannot draw {}: it takes plain signals that at least two of the logs share",
                missing.join(", ")
            )
        } else {
            format!("none of these signals is in the log: {}", missing.join(", "))
        };
        return Err(Response::not_ok(404, &why));
    }
    let Some(first) = logs.first() else {
        return Err(refuse("files must name a log"));
    };
    let (from, to) = (number(&window, "from"), number(&window, "to"));
    let range = match from.zip(to) {
        Some((a, b)) if a >= b => return Err(refuse("from must be before to")),
        Some((a, b)) => {
            let takeoff = first.doc["anchor"]["t"].as_f64().unwrap_or(0.0);
            let at = match text(&window, "around") {
                "" if view == "compare" => takeoff,
                around => first.moment(around)?,
            };
            if view == "compare" {
                Some(json!([num(a + at - takeoff), num(b + at - takeoff)]))
            } else {
                // no empty room before and after the log
                let end = first.review["summary"]["duration_s"].as_f64().unwrap_or(f64::INFINITY);
                let (a, b) = ((a + at).max(0.0), (b + at).min(end));
                if a >= b {
                    return Err(refuse(&format!("the log has nothing there, it is {end:.0} s long")));
                }
                Some(json!([num(a), num(b)]))
            }
        }
        None => None,
    };
    let files: Vec<Value> = logs
        .iter()
        .map(|l| json!({"file": l.entry.name, "kind": kind(l.entry.tlog)}))
        .collect();
    let event = json!({"type": "logs", "files": files, "view": view, "signals": signals,
                       "template": name, "range": range});
    let Some(windows) = core.service::<crate::drawings::DrawingsService>() else {
        return Err(Response::not_ok(503, "there is no window to show it in"));
    };
    windows.tell(&event);
    Ok(json!({"shown": event["files"], "view": view, "signals": signals, "missing": missing, "range": event["range"]}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_ends_where_the_next_begins() {
        let rows: Vec<Value> = (0..50).map(|i| json!(format!("row {i:03}"))).collect();
        let (first, next) = page(rows.clone(), 0, 100, 100);
        assert_eq!((first.len(), next.as_u64()), (10, Some(10)));
        let (last, next) = page(rows, 45, 100, 100);
        assert_eq!((last.len(), next), (5, Value::Null));
        // a row too long for the page still comes, or the reader never gets past it
        assert_eq!(page(vec![json!("x".repeat(500))], 0, 9, 100).0.len(), 1);
    }

    #[test]
    fn a_date_is_read_from_the_name() {
        let at = stamp_of("log_003_2026-09-10_14-32.ulg").unwrap();
        assert_eq!(date(at), "2026-09-10 14:32:00");
        assert_eq!(stamp_of("00000012.BIN"), None);
        assert_eq!(stamp_of("2026-09-1"), None);
    }

    #[test]
    fn a_limit_gives_the_stretches_past_it() {
        let line = ((0..6).map(f64::from).collect(), vec![0.0, 5.0, 7.0, 1.0, 6.0, 0.0]);
        assert_eq!(past(&line, 4.0, true), [[1.0, 2.0, 7.0], [4.0, 4.0, 6.0]]);
        assert_eq!(past(&line, 0.5, false), [[0.0, 0.0, 0.0], [5.0, 5.0, 0.0]]);
    }

    #[test]
    fn numbers_are_short_at_any_size() {
        assert_eq!(short(1234567.8), json!(1234568.0));
        assert_eq!(short(0.000123456), json!(0.00012346));
        assert_eq!(short(-48.123456), json!(-48.123));
        assert_eq!(short(f64::NAN), Value::Null);
    }

    #[test]
    fn the_worst_flight_stands_out() {
        let row = |file: &str, end: &str, armed: f64, warnings: u64| {
            json!({"file": file, "kind": "log", "date": "2026-09-10 14:32:00", "end": end, "flew": end != "never_flew",
                   "armed_s": armed, "critical": 0, "warnings": warnings})
        };
        let mut rows = vec![
            row("long", "none", 900.0, 0),
            row("bad", "crash", 60.0, 2),
            row("bench", "never_flew", 2000.0, 3),
        ];
        rows.push(
            json!({"file": "rec", "kind": "tlog", "date": "2026-09-10 15:00:00", "end": "none", "flew": true,
                         "armed_s": 900.6, "critical": 0, "warnings": 0}),
        );
        stand_out(&mut rows);
        assert_eq!(rows[1]["interest"], 110);
        assert_eq!(rows[2]["interest"], 0);
        assert_eq!(rows[3]["why"], json!(["the longest flight of these"]));
        assert_eq!(rows[0]["probably_same_flight_as"], "rec");
        assert!(rows[1].get("probably_same_flight_as").is_none());
    }
}
