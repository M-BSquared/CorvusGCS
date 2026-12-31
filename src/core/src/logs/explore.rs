//! What the review's Plot and Compare views need beside the review itself:
//! which signals a log holds, which of them mean the same in every log, the
//! moment of takeoff, the parameters, and the data of a raw signal.
//!
//! A signal under a plain name is a series of the review's own plots, which the
//! interface already has. A raw signal is named `message#sensor/field[index]`
//! and read from the log when it is asked for.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use super::flight_review::xs;
use super::ulog::{Col, DATAFLASH_MAGIC};
use super::{dataflash, flight_review, tlog_review, ulog};
use crate::dialect::{dialect_for_id, dialect_for_stack, Stack};
use crate::json::num;
use crate::link::plain::param_value::decode_value;
use crate::link::plain::Value as Mv;

/// The most signals one request reads.
pub const MAX_KEYS: usize = 16;
/// Points of one raw signal: the lowest and the highest of each stretch.
pub const MAX_POINTS: usize = 8000;
/// A field with more elements than this is a buffer, not a signal.
const MAX_ELEMENTS: usize = 32;
const TAKEOFF_CLIMB_M: f64 = 1.0;
const TAKEOFF_HOLD_S: f64 = 2.0;
const HEAD_BYTES: usize = 1 << 20;
const TLOG_HEAD_BYTES: usize = 64 * 1024;

/// A signal that means the same in every kind of log.
struct Common {
    key: &'static str,
    name: &'static str,
    unit: &'static str,
    /// The stacks measure it in their own way, so it is only compared within one.
    one_stack: bool,
    /// Plot id, series name and factor, the first one a log has.
    from: &'static [(&'static str, &'static str, f64)],
}

const fn common(
    key: &'static str,
    name: &'static str,
    unit: &'static str,
    from: &'static [(&'static str, &'static str, f64)],
) -> Common {
    Common {
        key,
        name,
        unit,
        one_stack: false,
        from,
    }
}

const COMMON: &[Common] = &[
    common(
        "altitude",
        "Altitude",
        "m",
        &[("altitude", "Altitude (local)", 1.0), ("altitude", "Above home", 1.0)],
    ),
    common(
        "groundspeed",
        "Ground speed",
        "m/s",
        &[("velocity", "Ground speed", 1.0), ("speed", "Groundspeed", 1.0)],
    ),
    common(
        "climb",
        "Climb rate",
        "m/s",
        &[("velocity", "Climb rate", 1.0), ("climb", "Climb rate", 1.0)],
    ),
    common(
        "airspeed",
        "Airspeed",
        "m/s",
        &[("airspeed", "Indicated", 1.0), ("speed", "Airspeed", 1.0)],
    ),
    common(
        "roll",
        "Roll",
        "deg",
        &[("att_roll", "Roll estimate", 1.0), ("attitude", "Roll", 1.0)],
    ),
    common(
        "roll_setpoint",
        "Roll setpoint",
        "deg",
        &[("att_roll", "Roll setpoint", 1.0), ("attitude", "Roll setpoint", 1.0)],
    ),
    common(
        "pitch",
        "Pitch",
        "deg",
        &[("att_pitch", "Pitch estimate", 1.0), ("attitude", "Pitch", 1.0)],
    ),
    common(
        "pitch_setpoint",
        "Pitch setpoint",
        "deg",
        &[
            ("att_pitch", "Pitch setpoint", 1.0),
            ("attitude", "Pitch setpoint", 1.0),
        ],
    ),
    common(
        "yaw",
        "Yaw",
        "deg",
        &[("att_yaw", "Yaw estimate", 1.0), ("heading", "Yaw", 1.0)],
    ),
    common(
        "throttle",
        "Throttle",
        "%",
        &[
            ("thrust", "Thrust", 100.0),
            ("thrust", "Throttle", 100.0),
            ("throttle", "Throttle", 1.0),
        ],
    ),
    Common {
        key: "vibration",
        name: "Vibration",
        unit: "m/s²",
        one_stack: true,
        from: &[("vibration", "Accel IMU 0", 1.0)],
    },
    common("voltage", "Battery voltage", "V", &[("battery", "Voltage", 1.0)]),
    common(
        "current",
        "Battery current",
        "A",
        &[("battery", "Current", 1.0), ("battery_draw", "Current", 1.0)],
    ),
    common(
        "remaining",
        "Battery remaining",
        "%",
        &[("power", "Remaining", 1.0), ("battery_remaining", "Remaining", 1.0)],
    ),
    common(
        "satellites",
        "GPS satellites",
        "count",
        &[("gps", "Satellites", 1.0), ("gps_sats", "Satellites", 1.0)],
    ),
    common("wind", "Wind speed", "m/s", &[("wind", "Wind speed", 1.0)]),
    common(
        "cpu",
        "CPU load",
        "%",
        &[("cpu", "CPU load", 1.0), ("cpu", "Load", 1.0)],
    ),
];

/// The unit of a series whose plot carries two.
fn unit_of(plot: &str, series: &str, unit: &str) -> String {
    let own = match (plot, series) {
        ("vibration", s) if s.starts_with("Accel") => "m/s²",
        ("vibration", s) if s.starts_with("Gyro") => "rad/s",
        ("gps", "Horizontal accuracy (m)") => "m",
        ("gps_accuracy", "Speed variance") => "m/s",
        (_, "Discharged (mAh)" | "Consumed (mAh)") => "mAh",
        ("power", _) => "%",
        ("baro", "Baro altitude") => "m",
        ("baro", _) => "°C",
        ("rc", "RC signal") => "rssi",
        ("rc", s) if s.starts_with("Signal lost") => "flag",
        ("gps_sats", "Fix type") => "fix",
        _ if unit == "degrees" => "deg",
        _ => unit,
    };
    own.to_string()
}

/// Every series over time in a review, the ones all logs share first.
pub fn signals(review: &Value) -> Vec<Value> {
    let plots = review["plots"].as_array().map_or(&[][..], Vec::as_slice);
    let mut shared: BTreeMap<usize, Value> = BTreeMap::new();
    let mut own = Vec::new();
    for (p, plot) in plots.iter().enumerate() {
        if plot
            .get("xlabel")
            .and_then(Value::as_str)
            .is_some_and(|x| !x.is_empty())
        {
            continue;
        }
        let id = plot["id"].as_str().unwrap_or("");
        for (s, series) in plot["series"].as_array().into_iter().flatten().enumerate() {
            let name = series["name"].as_str().unwrap_or("");
            let entry = |key: &str, label: &str, unit: &str, scope: &str, scale: f64| {
                json!({"key": key, "name": label, "group": plot["title"], "unit": unit,
                       "plot": p, "series": s, "scale": num(scale), "scope": scope})
            };
            let found = COMMON.iter().enumerate().find_map(|(at, c)| {
                let (_, _, scale) = c.from.iter().find(|f| f.0 == id && f.1 == name)?;
                Some((at, c, *scale))
            });
            match found {
                Some((at, c, scale)) if !shared.contains_key(&at) => {
                    let scope = if c.one_stack { "stack" } else { "all" };
                    shared.insert(at, entry(c.key, c.name, c.unit, scope, scale));
                }
                _ => {
                    let unit = unit_of(id, name, plot["unit"].as_str().unwrap_or(""));
                    own.push(entry(&format!("plot:{id}/{name}"), name, &unit, "log", 1.0));
                }
            }
        }
    }
    shared.into_values().chain(own).collect()
}

/// The moment a log is lined up at: takeoff, else arming, else its start.
/// Takeoff is the first climb of a metre over where the vehicle was armed that
/// is held for two seconds.
pub fn anchor(review: &Value) -> (f64, &'static str) {
    let spans: Vec<(f64, f64)> = review["armed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s["start"].as_f64()?, s["end"].as_f64()?)))
        .collect();
    let altitude = signals(review)
        .into_iter()
        .find(|s| s["key"] == "altitude")
        .and_then(|s| {
            let (p, i) = (s["plot"].as_u64()? as usize, s["series"].as_u64()? as usize);
            let series = &review["plots"][p]["series"][i];
            let y: Vec<f64> = series["y"]
                .as_array()?
                .iter()
                .map(|v| v.as_f64().unwrap_or(f64::NAN))
                .collect();
            Some((xs(series), y))
        });
    if let Some((t, y)) = altitude.filter(|(t, y)| t.len() == y.len()) {
        for (start, end) in &spans {
            let flight: Vec<(f64, f64)> = t
                .iter()
                .zip(&y)
                .filter(|(t, y)| **t >= *start && **t <= *end && y.is_finite())
                .map(|(t, y)| (*t, *y))
                .collect();
            let Some(ground) = flight.first().map(|p| p.1) else {
                continue;
            };
            let up = |p: &(f64, f64)| p.1 > ground + TAKEOFF_CLIMB_M;
            for (i, p) in flight.iter().enumerate() {
                if !up(p) {
                    continue;
                }
                let held = flight[i..].iter().take_while(|q| up(q)).last().map_or(p.0, |q| q.0);
                if held - p.0 >= TAKEOFF_HOLD_S {
                    return (p.0, "takeoff");
                }
            }
        }
    }
    match spans.first() {
        Some((start, _)) => (*start, "armed"),
        None => (0.0, "start"),
    }
}

/// Names a log by its content, so its notes are found again after it was
/// renamed or moved. A recording still being written keeps its name: only its
/// beginning counts, which carries the time it was started.
pub fn fingerprint(blob: &[u8], tlog: bool) -> String {
    use sha1::{Digest, Sha1};
    let mut hash = Sha1::new();
    if tlog {
        hash.update(b"tlog");
        hash.update(&blob[..blob.len().min(TLOG_HEAD_BYTES)]);
    } else {
        hash.update(blob.len().to_le_bytes());
        hash.update(&blob[..blob.len().min(HEAD_BYTES)]);
        hash.update(&blob[blob.len().saturating_sub(HEAD_BYTES)..]);
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// What a raw signal is called where it stands beside the plain ones.
pub const RAW: &str = "raw:";

/// The keys all logs share, with their names.
pub fn plain_keys() -> impl Iterator<Item = (&'static str, &'static str)> {
    COMMON.iter().map(|c| (c.key, c.name))
}

/// A signal as the views and the templates write it; `None` when it cannot be
/// one. A raw signal may come with or without its mark.
pub fn written_key(key: &str) -> Option<String> {
    let bare = key.strip_prefix(RAW).unwrap_or(key);
    if COMMON.iter().any(|c| c.key == key) || key.starts_with("plot:") {
        return Some(key.to_string());
    }
    split_key(bare).map(|_| format!("{RAW}{bare}"))
}

fn elements(name: &str, count: usize) -> Vec<String> {
    match count {
        1 => vec![name.to_string()],
        n if n <= MAX_ELEMENTS => (0..n).map(|i| format!("{name}[{i}]")).collect(),
        _ => Vec::new(),
    }
}

fn message(name: &str, instance: Option<String>, count: u64, fields: Vec<(String, String)>) -> Value {
    json!({
        "name": name, "instance": instance, "count": count,
        "fields": fields.into_iter().map(|(n, u)| json!([n, u])).collect::<Vec<_>>(),
    })
}

type Params = BTreeMap<String, f64>;

fn log_contents(blob: &[u8]) -> Result<(&'static str, Vec<Value>, Params), String> {
    if blob.starts_with(DATAFLASH_MAGIC) {
        let (found, params) = dataflash::catalog(blob).map_err(|e| e.0)?;
        let raw = found
            .into_iter()
            .map(|m| message(&m.name, m.instance.map(|i| i.to_string()), m.count, m.fields))
            .collect();
        return Ok((dialect_for_stack(Stack::ArduPilot).label(), raw, params));
    }
    let (topics, params) = ulog::catalog(blob).map_err(|e| e.0)?;
    let raw = topics
        .iter()
        .map(|t| {
            // A second instance is the exception, so only then is it named.
            let several = topics.iter().filter(|o| o.name == t.name).count() > 1 || t.multi_id > 0;
            let fields = t
                .fields
                .iter()
                .flat_map(|(n, c)| elements(n, *c))
                .map(|n| (n, String::new()))
                .collect();
            message(&t.name, several.then(|| t.multi_id.to_string()), t.count, fields)
        })
        .collect();
    Ok((dialect_for_stack(Stack::Px4).label(), raw, params))
}

/// The sensor a MAVLink message is about, with the component when it is not the
/// autopilot.
fn tlog_instance(component: u8, m: &crate::link::plain::Message) -> Option<String> {
    let number = m
        .def()
        .instance_field
        .and_then(|i| m.def().fields.get(usize::from(i)))
        .and_then(|f| m.get(f.name))
        .and_then(|v| match v {
            Mv::Int(i) => Some(i.to_string()),
            other => other.as_text(),
        });
    match (component, number) {
        (1, n) => n,
        (c, None) => Some(format!("c{c}")),
        (c, Some(n)) => Some(format!("c{c}.{n}")),
    }
}

/// The numbers of a message under their field names.
fn tlog_fields(m: &crate::link::plain::Message, mut on: impl FnMut(&str, Option<usize>, f64)) {
    for f in m.def().fields {
        match m.get(f.name) {
            Some(Mv::Array(values)) if values.len() <= MAX_ELEMENTS => {
                for (i, v) in values.iter().enumerate() {
                    if let Some(v) = v.as_f64() {
                        on(f.name, Some(i), v);
                    }
                }
            }
            Some(v) => {
                if let Some(v) = v.as_f64() {
                    on(f.name, None, v);
                }
            }
            None => {}
        }
    }
}

/// A message of a recording by its name and sensor.
type TlogKey = (&'static str, Option<String>);

fn tlog_contents(blob: &[u8]) -> Result<(&'static str, Vec<Value>, Params), String> {
    const NO_AUTOPILOT: i64 = 8;
    let mut found: BTreeMap<TlogKey, (u64, Vec<(String, String)>)> = BTreeMap::new();
    let mut set: BTreeMap<String, (f64, i64, [u8; 4])> = BTreeMap::new();
    let mut dialect = None;
    tlog_review::each_frame(blob, |_, frame, m| {
        match m.name() {
            "HEARTBEAT" if dialect.is_none() => {
                let id = m.get("autopilot").and_then(Mv::as_i64);
                dialect = id.filter(|i| *i != NO_AUTOPILOT).map(dialect_for_id);
            }
            "PARAM_VALUE" => {
                let name = m.get("param_id").and_then(Mv::as_text).unwrap_or_default();
                let value = m.get("param_value").and_then(Mv::as_f64).unwrap_or(f64::NAN);
                let kind = m.get("param_type").and_then(Mv::as_i64).unwrap_or(0);
                // The value is the first field on the wire; an integer that
                // reads as NaN keeps its bits only there.
                let mut raw = [0u8; 4];
                for (to, from) in raw.iter_mut().zip(&frame.payload) {
                    *to = *from;
                }
                if !name.is_empty() && frame.compid == 1 {
                    set.insert(name, (value, kind, raw));
                }
                return;
            }
            _ => {}
        }
        let entry = found
            .entry((m.name(), tlog_instance(frame.compid, m)))
            .or_insert_with(|| {
                let mut fields = Vec::new();
                tlog_fields(m, |name, at, _| {
                    let name = at.map_or(name.to_string(), |i| format!("{name}[{i}]"));
                    fields.push((name, String::new()));
                });
                (0, fields)
            });
        entry.0 += 1;
    })
    .map_err(|e| e.0)?;
    let dialect = dialect.unwrap_or_else(|| dialect_for_stack(Stack::Generic));
    let params = set
        .into_iter()
        .map(|(n, (v, kind, raw))| (n, decode_value(v, kind, dialect.param_encoding(), Some(&raw))))
        .collect();
    let raw = found
        .into_iter()
        .filter(|(_, (_, fields))| !fields.is_empty())
        .map(|((name, instance), (count, fields))| message(name, instance, count, fields))
        .collect();
    Ok((dialect.label(), raw, params))
}

/// The document the Plot and Compare views are built from. `base` is what the
/// seconds of the review count from, as the raw signals are asked for with it.
pub fn describe(blob: &[u8], tlog: bool, review: &Value, base: i128) -> Result<Value, String> {
    let findings = review["findings"].as_array().map_or(&[][..], Vec::as_slice);
    let (stack, raw, params, flight) = if tlog {
        let (stack, raw, params) = tlog_contents(blob)?;
        (stack, raw, params, tlog_review::flight(blob).ok())
    } else {
        let (stack, raw, params) = log_contents(blob)?;
        (stack, raw, params, flight_review::flight(blob).ok())
    };
    let (at, kind) = anchor(review);
    let crash = flight.map_or(Value::Null, |f| f.evidence(findings));
    let landed = review["armed"].as_array().and_then(|a| a.last()?["end"].as_f64());
    let params: Map<String, Value> = params
        .into_iter()
        .filter(|(_, v)| v.is_finite())
        .map(|(n, v)| (n, num(v)))
        .collect();
    Ok(json!({
        "id": fingerprint(blob, tlog),
        "stack": stack,
        "kind": if tlog { "tlog" } else { "log" },
        "base": i64::try_from(base).unwrap_or(0),
        "anchor": {"t": num(at), "kind": kind},
        "moments": {"start": 0.0, "takeoff": num(at), "impact": crash["t"], "end": landed},
        "crash": crash,
        "signals": signals(review),
        "raw": raw,
        "params": params,
    }))
}

/// `message#sensor/field`, taken apart.
fn split_key(key: &str) -> Option<(&str, Option<&str>, &str)> {
    let (message, field) = key.split_once('/')?;
    if message.is_empty() || field.is_empty() {
        return None;
    }
    Some(match message.split_once('#') {
        Some((name, sensor)) => (name, Some(sensor), field),
        None => (message, None, field),
    })
}

/// `field[index]`, taken apart. A nested field ends in a name, not an index.
fn split_index(field: &str) -> Option<(&str, usize)> {
    let (name, index) = field.strip_suffix(']')?.rsplit_once('[')?;
    Some((name, index.parse().ok()?))
}

/// The lowest and the highest value of each stretch, in the order they came,
/// so that a spike survives.
pub(super) fn thin(x: Vec<f64>, y: Vec<f64>, most: usize) -> (Vec<f64>, Vec<f64>) {
    let n = x.len().min(y.len());
    if n <= most.max(2) {
        return (x, y);
    }
    let stretches = most.max(2) / 2;
    let (mut out_x, mut out_y) = (Vec::with_capacity(most), Vec::with_capacity(most));
    for s in 0..stretches {
        let (from, to) = (s * n / stretches, (s + 1) * n / stretches);
        let (mut low, mut high) = (from, from);
        for i in from..to {
            if y[i] < y[low] || y[low].is_nan() {
                low = i;
            }
            if y[i] > y[high] || y[high].is_nan() {
                high = i;
            }
        }
        for i in [low.min(high), low.max(high)] {
            out_x.push(x[i]);
            out_y.push(y[i]);
        }
    }
    (out_x, out_y)
}

fn seconds(stamps: &[i128], base: i128) -> Vec<f64> {
    stamps.iter().map(|t| (t - base) as f64 / 1e6).collect()
}

pub type Line = (Vec<f64>, Vec<f64>);

fn ulog_lines(blob: &[u8], keys: &[(&str, Option<&str>, &str)], base: i128) -> Result<Vec<Line>, String> {
    let topics: Vec<&str> = keys.iter().map(|k| k.0).collect();
    let log = ulog::read(blob, Some(&topics)).map_err(|e| e.0)?;
    let line = |(topic, instance, field): &(&str, Option<&str>, &str)| -> Option<Line> {
        let instance: u8 = instance.map_or(Ok(0), str::parse).ok()?;
        let fields = log.fields(topic, instance)?;
        let Col::Int(stamps) = fields.get("timestamp")? else {
            return None;
        };
        let values: Vec<f64> = match fields.get(*field) {
            Some(col) => (0..col.len()).map(|i| col.f64_at(i).unwrap_or(f64::NAN)).collect(),
            None => {
                let (name, index) = split_index(field)?;
                let Col::Arr(rows) = fields.get(name)? else {
                    return None;
                };
                rows.iter().map(|r| r.get(index).copied().unwrap_or(f64::NAN)).collect()
            }
        };
        Some((seconds(stamps, base), values))
    };
    Ok(keys.iter().map(|k| line(k).unwrap_or_default()).collect())
}

fn tlog_lines(blob: &[u8], keys: &[(&str, Option<&str>, &str)]) -> Result<Vec<Line>, String> {
    let wanted: Vec<(&str, Option<usize>)> = keys
        .iter()
        .map(|(_, _, field)| split_index(field).map_or((*field, None), |(n, i)| (n, Some(i))))
        .collect();
    let mut out: Vec<Line> = vec![Default::default(); keys.len()];
    tlog_review::each_frame(blob, |now, frame, m| {
        if !keys.iter().any(|k| k.0 == m.name()) {
            return;
        }
        let instance = tlog_instance(frame.compid, m);
        for (i, (name, sensor, _)) in keys.iter().enumerate() {
            if *name != m.name() || *sensor != instance.as_deref() {
                continue;
            }
            let value = match (m.get(wanted[i].0), wanted[i].1) {
                (Some(Mv::Array(values)), Some(at)) => values.get(at).and_then(Mv::as_f64),
                (Some(v), None) => v.as_f64(),
                _ => None,
            };
            if let Some(v) = value {
                out[i].0.push(now);
                out[i].1.push(v);
            }
        }
    })
    .map_err(|e| e.0)?;
    Ok(out)
}

/// Every sample of the raw signals `keys` of a log, in that order. One the log
/// does not have comes back without any.
pub fn samples(blob: &[u8], tlog: bool, keys: &[String], base: i128) -> Result<Vec<Line>, String> {
    let split: Vec<_> = keys
        .iter()
        .map(|k| split_key(k).ok_or_else(|| format!("not a signal: {k}")))
        .collect::<Result<_, _>>()?;
    if tlog {
        return tlog_lines(blob, &split);
    }
    if blob.starts_with(DATAFLASH_MAGIC) {
        let wanted: Vec<(String, Option<i64>, String)> = split
            .iter()
            .map(|(m, i, f)| {
                let instance = i.map(|i| i.parse().map_err(|_| format!("not a sensor: {i}")));
                Ok((m.to_string(), instance.transpose()?, f.to_string()))
            })
            .collect::<Result<_, String>>()?;
        let found = dataflash::columns(blob, &wanted).map_err(|e| e.0)?;
        return Ok(found.into_iter().map(|(t, v)| (seconds(&t, base), v)).collect());
    }
    ulog_lines(blob, &split, base)
}

/// The raw signals `keys` of a log, thinned for a plot.
pub fn lines(blob: &[u8], tlog: bool, keys: &[String], base: i128) -> Result<Vec<Value>, String> {
    let found = samples(blob, tlog, keys, base)?;
    Ok(keys
        .iter()
        .zip(found)
        .map(|(key, (x, y))| {
            let (x, y) = thin(x, y, MAX_POINTS);
            json!({
                "key": key,
                "x": x.into_iter().map(num).collect::<Vec<_>>(),
                "y": y.into_iter().map(|v| if v.is_finite() { num(v) } else { Value::Null }).collect::<Vec<_>>(),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_names_message_sensor_and_field() {
        assert_eq!(split_key("IMU#1/GyrX"), Some(("IMU", Some("1"), "GyrX")));
        assert_eq!(split_key("ATT/Roll"), Some(("ATT", None, "Roll")));
        assert_eq!(split_key("nothing"), None);
        assert_eq!(split_index("q[3]"), Some(("q", 3)));
        assert_eq!(split_index("esc[0].esc_rpm"), None);
    }

    #[test]
    fn thinning_keeps_the_spikes_both_ways() {
        let n = 100_000;
        let x: Vec<f64> = (0..n).map(f64::from).collect();
        let mut y = vec![0.0; n as usize];
        y[1234] = 9.0;
        y[1235] = -9.0;
        let (tx, ty) = thin(x, y, MAX_POINTS);
        assert!(tx.len() <= MAX_POINTS && tx.windows(2).all(|w| w[0] <= w[1]));
        assert!(ty.contains(&9.0) && ty.contains(&-9.0));
    }

    fn flight(alt: &[(f64, f64)], armed: &[(f64, f64)]) -> Value {
        json!({
            "armed": armed.iter().map(|a| json!({"start": a.0, "end": a.1})).collect::<Vec<_>>(),
            "plots": [{"id": "altitude", "title": "Altitude", "unit": "m", "series": [{
                "name": "Altitude (local)",
                "x": alt.iter().map(|p| p.0).collect::<Vec<_>>(),
                "y": alt.iter().map(|p| p.1).collect::<Vec<_>>()}]}]
        })
    }

    #[test]
    fn takeoff_is_a_climb_that_lasts() {
        let climb = |t: f64| if t < 10.0 { 5.0 } else { 5.0 + (t - 10.0) };
        let mut path: Vec<(f64, f64)> = (0..40).map(|t| (f64::from(t), climb(f64::from(t)))).collect();
        assert_eq!(anchor(&flight(&path, &[(4.0, 39.0)])), (12.0, "takeoff"));
        // one wild sample on the ground is not a takeoff
        path[6].1 = 50.0;
        assert_eq!(anchor(&flight(&path, &[(4.0, 39.0)])), (12.0, "takeoff"));
        let ground: Vec<(f64, f64)> = (0..40).map(|t| (f64::from(t), 5.0)).collect();
        assert_eq!(anchor(&flight(&ground, &[(4.0, 39.0)])), (4.0, "armed"));
        assert_eq!(anchor(&flight(&ground, &[])), (0.0, "start"));
    }
}
