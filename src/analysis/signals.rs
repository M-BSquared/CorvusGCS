//! What a log holds beside its review (`/api/logs/explore`): the signals that
//! can be drawn, the moment of takeoff, the parameters and the notes. The Plot
//! and Compare views and the export read it.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{json, Value};

use super::plot::{Mark, Plot, Series};
use super::review::ReviewData;
use crate::net::http::{self, Server};

/// The most signals drawn at once; the backend reads no more in one request.
pub const MAX_SIGNALS: usize = 16;
/// The colours of the plots repeat after this many series.
pub const SERIES_PER_PLOT: usize = 5;
const WAIT: Duration = Duration::from_secs(300);

/// Where a log is read from.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// The download folder.
    Saved(String),
    /// The folder Corvus records telemetry into.
    Tlog(String),
    /// Anywhere on this computer. The bytes are posted, so the backend never
    /// opens a path of its own accord.
    File(String),
}

impl Source {
    pub fn label(&self) -> String {
        match self {
            Source::Saved(n) | Source::Tlog(n) => n.clone(),
            Source::File(p) => {
                let name = std::path::Path::new(p).file_name();
                name.map_or_else(|| "the selected log".to_string(), |n| n.to_string_lossy().into_owned())
            }
        }
    }

    /// Asks one of the log routes (`review`, `explore`, `signals`) about this
    /// log. Blocks; it runs on a thread of its own.
    pub fn ask(&self, server: &Server, what: &str, query: &str) -> Result<Value, String> {
        let name = |n: &str| http::encode_component(n);
        match self {
            Source::Saved(n) => http::get_json_wait(server, &format!("/api/logs/{what}?file={}{query}", name(n)), WAIT),
            Source::Tlog(n) => {
                let what = if what == "review" { "tlog-review" } else { what };
                let path = format!("/api/logs/{what}?kind=tlog&file={}{query}", name(n));
                http::get_json_wait(server, &path, WAIT)
            }
            Source::File(p) => {
                let bytes = std::fs::read(p).map_err(|_| "Could not send that file".to_string())?;
                let path = format!("/api/logs/{what}/upload?name={}{query}", name(&self.label()));
                let v = http::post_bytes(server, &path, &bytes, Duration::from_secs(600))?;
                if v.get("ok").and_then(Value::as_bool) == Some(false) {
                    return Err(v.get("error").and_then(Value::as_str).unwrap_or("Rejected").to_string());
                }
                Ok(v)
            }
        }
    }
}

/// How far a plain signal may be compared.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scope {
    All,
    /// Only between logs of one autopilot: each measures it in its own way.
    Stack,
    /// Only between logs of one autopilot and one format.
    Log,
}

/// A series of the review under a plain name.
#[derive(Debug, Clone, PartialEq)]
pub struct Signal {
    pub key: String,
    pub name: String,
    pub group: String,
    pub unit: String,
    pub scope: Scope,
    plot: usize,
    series: usize,
    scale: f64,
}

/// One message of the log with everything it carries.
#[derive(Debug, Clone, PartialEq)]
pub struct RawMessage {
    /// The name with its sensor, `IMU#1`.
    pub name: String,
    pub count: u64,
    /// Field and unit.
    pub fields: Vec<(String, String)>,
}

/// The moment a log is lined up at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Anchor {
    Takeoff,
    Armed,
    Start,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Details {
    pub id: String,
    pub stack: String,
    pub kind: String,
    pub base: i64,
    pub anchor: (f64, Anchor),
    /// Start, takeoff, impact and end, those the log has.
    pub moments: BTreeMap<String, f64>,
    pub signals: Vec<Signal>,
    pub raw: Vec<RawMessage>,
    pub params: BTreeMap<String, f64>,
}

impl Details {
    pub fn from_json(v: &Value) -> Details {
        let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let index = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
        let signals = list("signals")
            .iter()
            .filter_map(|s| {
                Some(Signal {
                    key: text(s, "key"),
                    name: text(s, "name"),
                    group: text(s, "group"),
                    unit: text(s, "unit"),
                    scope: match s.get("scope").and_then(Value::as_str) {
                        Some("all") => Scope::All,
                        Some("stack") => Scope::Stack,
                        _ => Scope::Log,
                    },
                    plot: index(s, "plot")?,
                    series: index(s, "series")?,
                    scale: s.get("scale").and_then(Value::as_f64).unwrap_or(1.0),
                })
            })
            .collect();
        let raw = list("raw")
            .iter()
            .map(|m| {
                let sensor = m.get("instance").and_then(Value::as_str);
                let pair = |f: &Value| Some((f.get(0)?.as_str()?.to_string(), f.get(1)?.as_str()?.to_string()));
                RawMessage {
                    name: format!(
                        "{}{}",
                        text(m, "name"),
                        sensor.map_or(String::new(), |s| format!("#{s}"))
                    ),
                    count: m.get("count").and_then(Value::as_u64).unwrap_or(0),
                    fields: m
                        .get("fields")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(pair).collect())
                        .unwrap_or_default(),
                }
            })
            .collect();
        let anchor = v.get("anchor").cloned().unwrap_or(Value::Null);
        Details {
            id: text(v, "id"),
            stack: text(v, "stack"),
            kind: text(v, "kind"),
            base: v.get("base").and_then(Value::as_i64).unwrap_or(0),
            anchor: (
                anchor.get("t").and_then(Value::as_f64).unwrap_or(0.0),
                match anchor.get("kind").and_then(Value::as_str) {
                    Some("takeoff") => Anchor::Takeoff,
                    Some("armed") => Anchor::Armed,
                    _ => Anchor::Start,
                },
            ),
            moments: v
                .get("moments")
                .and_then(Value::as_object)
                .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect())
                .unwrap_or_default(),
            signals,
            raw,
            params: v
                .get("params")
                .and_then(Value::as_object)
                .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect())
                .unwrap_or_default(),
        }
    }

    pub fn signal(&self, key: &str) -> Option<&Signal> {
        self.signals.iter().find(|s| s.key == key)
    }

    /// The unit of a raw signal, empty when the log names none.
    pub fn raw_unit(&self, key: &str) -> Option<&str> {
        let (message, field) = key.split_once('/')?;
        let m = self.raw.iter().find(|m| m.name == message)?;
        m.fields.iter().find(|f| f.0 == field).map(|f| f.1.as_str())
    }

    /// Whether this log's `signal` and one of `other` under the same key can
    /// stand in one diagram.
    pub fn comparable(&self, signal: &Signal, other: &Details) -> bool {
        let scope = match signal.scope {
            Scope::All => "all",
            Scope::Stack => "stack",
            Scope::Log => "log",
        };
        corvus_core::logs::compare::comparable(scope, (&self.stack, &self.kind), (&other.stack, &other.kind))
    }
}

/// The samples of a plain signal, taken from the review's own plot.
pub fn samples(data: &ReviewData, signal: &Signal) -> Option<Series> {
    let s = data.plots.get(signal.plot)?.series.get(signal.series)?;
    let mut s = s.clone();
    if signal.scale != 1.0 {
        s.y.iter_mut().for_each(|y| *y *= signal.scale);
    }
    s.name = signal.name.clone();
    Some(s)
}

/// One line waiting for its diagram.
#[derive(Debug, Clone)]
pub struct Line {
    pub series: Series,
    pub unit: String,
    /// What a signal without a unit is drawn together with.
    pub group: String,
}

/// Lines of one unit share a diagram, in the order they were picked, and a
/// full diagram is followed by another.
pub fn diagrams(lines: Vec<Line>) -> Vec<Plot> {
    let mut out: Vec<(String, Plot)> = Vec::new();
    for line in lines {
        let together = if line.unit.is_empty() {
            format!("\u{0}{}", line.group)
        } else {
            line.unit.clone()
        };
        let free = out
            .iter_mut()
            .find(|(t, p)| *t == together && p.series.len() < SERIES_PER_PLOT);
        match free {
            Some((_, p)) => p.series.push(line.series),
            None => out.push((
                together,
                Plot {
                    title: String::new(),
                    group: String::new(),
                    unit: line.unit,
                    xlabel: String::new(),
                    ylabel: String::new(),
                    equal: false,
                    threshold: None,
                    note: String::new(),
                    origin: None,
                    series: vec![line.series],
                },
            )),
        }
    }
    out.into_iter()
        .map(|(_, mut p)| {
            let names: Vec<&str> = p.series.iter().map(|s| s.name.as_str()).collect();
            p.title = names.join(", ");
            p
        })
        .collect()
}

/// The time all of `plots` cover together.
pub fn span(plots: &[Plot]) -> Option<(f64, f64)> {
    plots
        .iter()
        .filter_map(Plot::extent)
        .map(|e| (e.0, e.1))
        .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
        .map(|(a, b)| if b > a { (a, b) } else { (a - 1.0, a + 1.0) })
}

/// A note of the operator at a moment, or over a stretch, of one log.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub id: i64,
    pub from: f64,
    pub to: f64,
    pub text: String,
}

/// The notes in a backend answer, in the order of the flight.
pub fn notes_from(v: &Value) -> Vec<Note> {
    let one = |n: &Value| {
        let from = n.get("from")?.as_f64()?;
        Some(Note {
            id: n.get("id")?.as_i64()?,
            from,
            to: n.get("to").and_then(Value::as_f64).unwrap_or(from),
            text: n.get("text")?.as_str()?.to_string(),
        })
    };
    v.get("notes")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(one).collect())
        .unwrap_or_default()
}

/// The notes as the plots draw them, numbered from 1.
pub fn marks(notes: &[Note]) -> Vec<Mark> {
    notes
        .iter()
        .enumerate()
        .map(|(i, n)| Mark {
            from: n.from,
            to: n.to,
            number: (i + 1).to_string(),
            text: n.text.clone(),
            color: None,
        })
        .collect()
}

/// Everything about one log, read in one go for the comparison.
pub fn read_all(server: &Server, source: &Source) -> Result<Value, String> {
    let review = source.ask(server, "review", "")?;
    let details = source.ask(server, "explore", "")?;
    let id = details.get("id").and_then(Value::as_str).unwrap_or("");
    let notes = http::get_json(server, &format!("/api/logs/notes?id={id}")).unwrap_or(Value::Null);
    Ok(json!({"review": review, "details": details, "notes": notes}))
}

/// The raw signals `keys` of a log.
pub fn read_raw(server: &Server, source: &Source, base: i64, keys: &[String]) -> Result<Value, String> {
    let query = format!("&base={base}&keys={}", http::encode_component(&keys.join("\n")));
    source.ask(server, "signals", &query)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn line(name: &str, unit: &str, group: &str) -> Line {
        Line {
            series: Series {
                name: name.into(),
                x: vec![0.0, 10.0],
                y: vec![1.0, 2.0],
                markers: false,
                step: false,
                speed: Vec::new(),
            },
            unit: unit.into(),
            group: group.into(),
        }
    }

    pub fn details(stack: &str, kind: &str) -> Value {
        json!({
            "id": "ab", "stack": stack, "kind": kind, "base": 5, "anchor": {"t": 12.5, "kind": "takeoff"},
            "signals": [
                {"key": "altitude", "name": "Altitude", "group": "Altitude", "unit": "m", "plot": 0, "series": 0,
                 "scale": 1.0, "scope": "all"},
                {"key": "vibration", "name": "Vibration", "group": "Vibration", "unit": "m/s²", "plot": 1,
                 "series": 0, "scale": 2.0, "scope": "stack"},
                {"key": "plot:x/y", "name": "y", "group": "x", "unit": "", "plot": 9, "series": 0,
                 "scale": 1.0, "scope": "log"}],
            "raw": [{"name": "IMU", "instance": "1", "count": 7, "fields": [["GyrX", "rad/s"]]}],
            "params": {"A": 1.0, "B": 2.0},
        })
    }

    #[test]
    fn one_unit_is_one_diagram_until_it_is_full() {
        let mut lines = vec![line("alt", "m", ""), line("roll", "deg", ""), line("alt sp", "m", "")];
        let p = diagrams(lines.clone());
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].title, "alt, alt sp");
        lines.extend((0..4).map(|i| line(&format!("m{i}"), "m", "")));
        let p = diagrams(lines);
        assert_eq!(p.iter().map(|p| p.series.len()).collect::<Vec<_>>(), [5, 1, 1]);
        // without a unit only fields of one message belong together
        assert_eq!(
            diagrams(vec![line("a", "", "X"), line("b", "", "Y"), line("c", "", "X")]).len(),
            2
        );
    }

    #[test]
    fn the_details_are_read_and_say_what_compares() {
        let px4 = Details::from_json(&details("PX4", "log"));
        let ardu = Details::from_json(&details("ArduPilot", "log"));
        let tlog = Details::from_json(&details("PX4", "tlog"));
        assert_eq!(px4.anchor, (12.5, Anchor::Takeoff));
        assert_eq!(px4.raw[0].name, "IMU#1");
        assert_eq!(px4.raw_unit("IMU#1/GyrX"), Some("rad/s"));
        assert_eq!(px4.raw_unit("IMU/GyrX"), None);
        let ask = |key: &str, other: &Details| px4.comparable(px4.signal(key).unwrap(), other);
        assert!(ask("altitude", &ardu) && ask("altitude", &tlog));
        assert!(!ask("vibration", &ardu) && ask("vibration", &tlog));
        assert!(!ask("plot:x/y", &tlog));
    }

    #[test]
    fn a_signal_is_the_series_of_its_plot_scaled() {
        let review = ReviewData::from_json(&json!({"plots": [
            {"title": "Altitude", "series": [{"name": "Altitude (local)", "x": [0, 1], "y": [3, 4]}]},
            {"title": "Vibration", "series": [{"name": "Accel IMU 0", "x": [0, 1], "y": [1, null]}]}]}));
        let d = Details::from_json(&details("PX4", "log"));
        let s = samples(&review, d.signal("vibration").unwrap()).unwrap();
        assert_eq!((s.name.as_str(), s.y[0]), ("Vibration", 2.0));
        assert!(s.y[1].is_nan());
        assert!(samples(&review, d.signal("plot:x/y").unwrap()).is_none());
    }

    #[test]
    fn notes_are_numbered_in_the_order_of_the_flight() {
        let n = notes_from(&json!({"notes": [
            {"id": 4, "from": 1.0, "to": 2.0, "text": "a"}, {"id": 1, "from": 5.0, "text": "b"}, {"id": 2}]}));
        assert_eq!(n.len(), 2);
        assert_eq!((n[1].from, n[1].to), (5.0, 5.0));
        assert_eq!(marks(&n)[1].number, "2");
    }
}
