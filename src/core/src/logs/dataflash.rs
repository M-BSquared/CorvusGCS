//! ArduPilot's on-board log (DataFlash, `.bin`) for the Flight Review.
//!
//! Two steps. [`scan`] reads the container: the FMT records name every message
//! and its columns, so a column is looked up by name and a firmware that added
//! or moved one still reads. [`read`] then lays the messages out as the topics
//! of [`ULog`], in the units the review expects, so both stacks share one set
//! of plots and findings.

use std::collections::{BTreeMap, HashMap};

use super::ulog::{Col, LogMessage, ULog, UlogError, DATAFLASH_MAGIC, MAX_FILE_BYTES};
use crate::dialect::{ardupilot_log_mav_type, dialect_for_stack, vehicle_class, Stack, VehicleClass};

const FMT_TYPE: u8 = 128;
const FMT_LEN: usize = 89;
const HEADER: usize = 3;
/// The state between two events is repeated this often, so that a flight in
/// one mode has a length and a failsafe has a duration.
const STATUS_STEP_US: i128 = 200_000;
const MAX_STATUS_POINTS: i128 = 100_000;
/// How long a value of one message stands beside the samples of another.
const HOLD_US: i128 = 500_000;

/// The messages the review reads and the columns it needs of each.
const WANTED: &[(&str, &[&str])] = &[
    ("MODE", &["ModeNum", "Rsn"]),
    ("ARM", &["ArmState"]),
    ("EV", &["Id"]),
    ("ERR", &["Subsys", "ECode"]),
    ("ATT", &["DesRoll", "Roll", "DesPitch", "Pitch", "DesYaw", "Yaw"]),
    ("RATE", &["RDes", "R", "PDes", "P", "YDes", "Y"]),
    ("IMU", &["I", "GyrX", "GyrY", "GyrZ", "T"]),
    ("VIBE", &["IMU", "VibeX", "VibeY", "VibeZ", "Clip"]),
    ("MAG", &["I", "MagX", "MagY", "MagZ"]),
    ("BARO", &["I", "Alt", "AltAMSL", "Temp"]),
    (
        "GPS",
        &["I", "Status", "NSats", "Lat", "Lng", "Alt", "Spd", "GCrs", "U"],
    ),
    ("GPA", &["I", "HAcc", "VAcc", "SAcc"]),
    ("BAT", &["Inst", "Instance", "Volt", "Curr", "CurrTot", "RemPct"]),
    ("POS", &["Alt"]),
    ("ORGN", &["Type", "Lat", "Lng", "Alt"]),
    ("XKF1", EKF1),
    ("NKF1", EKF1),
    ("XKF2", &["C", "VWN", "VWE"]),
    ("NKF2", &["C", "VWN", "VWE"]),
    ("XKF4", EKF4),
    ("NKF4", EKF4),
    ("PSCN", &["TPN", "TVN"]),
    ("PSCE", &["TPE", "TVE"]),
    ("PSCD", &["TPD", "TVD"]),
    ("CTUN", &["ThO"]),
    ("THR", &["ThrOut"]),
    ("RCIN", &["C1", "C2", "C3", "C4", "C5", "C6", "C7", "C8"]),
    ("RCOU", RCOU),
    ("RSSI", &["RXRSSI"]),
    ("ESC", &["Instance", "RPM"]),
    ("ARSP", &["I", "Airspeed"]),
    ("RFND", &["Instance", "Dist", "Stat"]),
    ("PM", &["Load"]),
    ("DSF", &["Dp"]),
];
const EKF1: &[&str] = &["C", "VN", "VE", "VD", "PN", "PE", "PD", "GX", "GY", "GZ"];
const EKF4: &[&str] = &["C", "SV", "SP", "SH", "SM", "SVT", "PI"];
const RCOU: &[&str] = &[
    "C1", "C2", "C3", "C4", "C5", "C6", "C7", "C8", "C9", "C10", "C11", "C12", "C13", "C14",
];

/// What a review of a DataFlash log needs beside the topics.
#[derive(Debug, Default, Clone)]
pub struct Dataflash {
    pub stack: &'static str,
    pub mode_names: BTreeMap<i128, String>,
    /// The modes the autopilot also selects by itself.
    pub recovery_modes: Vec<String>,
    /// The message names found, for the summary.
    pub messages: Vec<String>,
    /// Records the logger had to drop.
    pub dropped: u64,
    pub vehicle: String,
}

// ---------------------------------------------------------------------------
// The container
// ---------------------------------------------------------------------------

struct Field {
    kind: u8,
    offset: usize,
    name: String,
}

struct Format {
    kind: u8,
    len: usize,
    name: String,
    fields: Vec<Field>,
    /// The table it fills, and for each column of that table the field.
    table: Option<(&'static str, Vec<Option<usize>>)>,
    time: Option<usize>,
}

/// One message over time; every column is as long as `t`, NaN where absent.
#[derive(Default)]
struct Table {
    names: &'static [&'static str],
    t: Vec<i128>,
    cols: Vec<Vec<f64>>,
}

#[derive(Default)]
struct Scan {
    tables: HashMap<&'static str, Table>,
    params: BTreeMap<String, f64>,
    texts: Vec<(i128, String)>,
    firmware: String,
    build: i64,
    first: Option<i128>,
    last: i128,
    messages: std::collections::BTreeSet<String>,
    truncated: bool,
}

/// The bytes of a format character; `None` for one nobody defined.
fn width(kind: u8) -> Option<usize> {
    Some(match kind {
        b'b' | b'B' | b'M' => 1,
        b'h' | b'H' | b'c' | b'C' | b'g' => 2,
        b'i' | b'I' | b'e' | b'E' | b'f' | b'L' | b'n' => 4,
        b'd' | b'q' | b'Q' => 8,
        b'N' => 16,
        b'Z' | b'a' => 64,
        _ => return None,
    })
}

fn bytes<const N: usize>(raw: &[u8], at: usize) -> Option<[u8; N]> {
    raw.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn half(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((bits >> 10) & 0x1F);
    let fraction = f64::from(bits & 0x3FF) / 1024.0;
    match exponent {
        0 => sign * fraction * 2f64.powi(-14),
        31 if fraction == 0.0 => sign * f64::INFINITY,
        31 => f64::NAN,
        e => sign * (1.0 + fraction) * 2f64.powi(e - 15),
    }
}

/// A numeric field, scaled the way its format character says. The FMTU
/// multipliers describe the same scaling and are not applied on top.
fn number(kind: u8, raw: &[u8], at: usize) -> Option<f64> {
    Some(match kind {
        b'b' => f64::from(i8::from_le_bytes(bytes(raw, at)?)),
        b'B' | b'M' => f64::from(*raw.get(at)?),
        b'h' => f64::from(i16::from_le_bytes(bytes(raw, at)?)),
        b'H' => f64::from(u16::from_le_bytes(bytes(raw, at)?)),
        b'c' => f64::from(i16::from_le_bytes(bytes(raw, at)?)) / 100.0,
        b'C' => f64::from(u16::from_le_bytes(bytes(raw, at)?)) / 100.0,
        b'g' => half(u16::from_le_bytes(bytes(raw, at)?)),
        b'i' => f64::from(i32::from_le_bytes(bytes(raw, at)?)),
        b'I' => f64::from(u32::from_le_bytes(bytes(raw, at)?)),
        b'e' => f64::from(i32::from_le_bytes(bytes(raw, at)?)) / 100.0,
        b'E' => f64::from(u32::from_le_bytes(bytes(raw, at)?)) / 100.0,
        b'L' => f64::from(i32::from_le_bytes(bytes(raw, at)?)) / 1e7,
        b'f' => f64::from(f32::from_le_bytes(bytes(raw, at)?)),
        b'd' => f64::from_le_bytes(bytes(raw, at)?),
        b'q' => i64::from_le_bytes(bytes(raw, at)?) as f64,
        b'Q' => u64::from_le_bytes(bytes(raw, at)?) as f64,
        _ => return None,
    })
}

fn text(raw: &[u8]) -> String {
    let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).trim().to_string()
}

impl Format {
    /// The body of a FMT record: type, length, name[4], format[16], columns[64].
    fn parse(body: &[u8]) -> Option<(u8, Format)> {
        let (kind, len) = (*body.first()?, usize::from(*body.get(1)?));
        let name = text(body.get(2..6)?);
        let kinds = text(body.get(6..22)?);
        let columns = text(body.get(22..86)?);
        if len < HEADER || name.is_empty() {
            return None;
        }
        let mut fields = Vec::new();
        let mut offset = HEADER;
        let mut known = true;
        for (kind, name) in kinds.bytes().zip(columns.split(',')) {
            let Some(size) = width(kind) else {
                known = false;
                break;
            };
            fields.push(Field {
                kind,
                offset,
                name: name.trim().to_string(),
            });
            offset += size;
        }
        // A definition that does not add up can still be stepped over.
        if !known || offset != len {
            fields.clear();
        }
        let time = fields
            .iter()
            .find(|f| f.name == "TimeUS" && f.kind == b'Q')
            .map(|f| f.offset);
        let table = WANTED.iter().find(|(n, _)| *n == name).map(|(n, columns)| {
            let slots = columns
                .iter()
                .map(|c| fields.iter().position(|f| f.name == *c))
                .collect();
            (*n, slots)
        });
        Some((
            kind,
            Format {
                kind,
                len,
                name,
                fields,
                table,
                time,
            },
        ))
    }

    fn number(&self, record: &[u8], name: &str) -> Option<f64> {
        let f = self.fields.iter().find(|f| f.name == name)?;
        number(f.kind, record, f.offset)
    }

    fn string(&self, record: &[u8], name: &str) -> Option<String> {
        let f = self.fields.iter().find(|f| f.name == name)?;
        if !matches!(f.kind, b'n' | b'N' | b'Z') {
            return None;
        }
        Some(text(record.get(f.offset..f.offset + width(f.kind)?)?))
    }
}

/// Does a record end where the next one starts, or where the log does?
fn lands_on_a_record(blob: &[u8], end: usize) -> bool {
    match blob.get(end..end + 2) {
        Some(next) => next == DATAFLASH_MAGIC || next == [0, 0] || next == [0xFF, 0xFF],
        None => true,
    }
}

fn scan(blob: &[u8]) -> Result<Scan, UlogError> {
    let mut out = Scan::default();
    out.truncated = each_record(blob, |format, record| out.take(format, record))?;
    if out.first.is_none() {
        return Err(UlogError(
            "this DataFlash log holds no records with a time stamp Corvus can read".into(),
        ));
    }
    Ok(out)
}

/// Hands every record with a known definition to `on`; true when the last one
/// was cut short.
fn each_record(blob: &[u8], mut on: impl FnMut(&Format, &[u8])) -> Result<bool, UlogError> {
    if blob.len() > MAX_FILE_BYTES {
        return Err(UlogError("log is too large to review".into()));
    }
    let mut truncated = false;
    let mut formats: Vec<Option<Format>> = (0..256).map(|_| None).collect();
    let mut defined = false;
    let mut at = 0;
    while at + HEADER <= blob.len() {
        if &blob[at..at + 2] != DATAFLASH_MAGIC {
            at += 1;
            continue;
        }
        let kind = blob[at + 2];
        let len = if kind == FMT_TYPE {
            FMT_LEN
        } else {
            match &formats[usize::from(kind)] {
                Some(f) => f.len,
                None => {
                    at += 1;
                    continue;
                }
            }
        };
        let end = at + len;
        if end > blob.len() {
            truncated = true;
            break;
        }
        if !lands_on_a_record(blob, end) {
            at += 1;
            continue;
        }
        let record = &blob[at..end];
        at = end;
        if kind == FMT_TYPE {
            if let Some((kind, format)) = Format::parse(&record[HEADER..]) {
                defined = true;
                if kind != FMT_TYPE {
                    formats[usize::from(kind)] = Some(format);
                }
            }
        } else if let Some(format) = &formats[usize::from(kind)] {
            on(format, record);
        }
    }
    if !defined {
        return Err(UlogError(
            "this DataFlash log is damaged: it holds no message definitions".into(),
        ));
    }
    Ok(truncated)
}

/// One sensor of one message, without its data.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageInfo {
    pub name: String,
    pub instance: Option<i64>,
    pub count: u64,
    /// The numeric columns and their units, empty where the log names none.
    pub fields: Vec<(String, String)>,
}

/// The columns that number a sensor, in a log that does not mark them.
const INSTANCE_COLUMNS: [&str; 5] = ["I", "IMU", "Instance", "Inst", "C"];

/// Units as the log itself names them (`FMTU`, `UNIT`).
#[derive(Default)]
struct Units {
    labels: HashMap<u8, String>,
    of: HashMap<u8, (Vec<u8>, Vec<u8>)>,
}

impl Units {
    fn learn(&mut self, format: &Format, record: &[u8]) {
        match format.name.as_str() {
            "UNIT" => {
                if let (Some(id), Some(label)) = (format.number(record, "Id"), format.string(record, "Label")) {
                    self.labels.insert(id as u8, label);
                }
            }
            "FMTU" => {
                if let (Some(kind), Some(units), Some(mults)) = (
                    format.number(record, "FmtType"),
                    format.string(record, "UnitIds"),
                    format.string(record, "MultIds"),
                ) {
                    self.of.insert(kind as u8, (units.into_bytes(), mults.into_bytes()));
                }
            }
            _ => {}
        }
    }

    /// The column that tells the sensors of a message apart.
    fn instance<'f>(&self, format: &'f Format) -> Option<&'f Field> {
        match self.of.get(&format.kind) {
            Some((units, _)) => format
                .fields
                .iter()
                .zip(units)
                .find(|(_, u)| **u == b'#')
                .map(|(f, _)| f),
            None => INSTANCE_COLUMNS
                .iter()
                .find_map(|n| format.fields.iter().find(|f| f.name == *n && f.kind == b'B')),
        }
    }

    /// The unit of a column as `number` returns it. A multiplier the reader
    /// does not apply would make the label wrong, so the unit is left out.
    fn label(&self, format_kind: u8, index: usize, field_kind: u8) -> String {
        let Some((units, mults)) = self.of.get(&format_kind) else {
            return String::new();
        };
        let scaled = matches!(field_kind, b'c' | b'C' | b'e' | b'E' | b'L');
        if !scaled && !matches!(mults.get(index), Some(b'-' | b'0' | b'?')) {
            return String::new();
        }
        let label = units
            .get(index)
            .and_then(|u| self.labels.get(u))
            .map_or("", |l| l.as_str());
        match label {
            "m/s/s" => "m/s\u{b2}".into(),
            "degC" => "\u{b0}C".into(),
            other => other.into(),
        }
    }
}

fn plottable(field: &Field) -> bool {
    field.name != "TimeUS" && !matches!(field.kind, b'n' | b'N' | b'Z' | b'a')
}

/// What a log holds: its messages, without keeping their data, and the
/// parameters the vehicle flew with.
pub fn catalog(blob: &[u8]) -> Result<(Vec<MessageInfo>, BTreeMap<String, f64>), UlogError> {
    struct Seen {
        kind: u8,
        fields: Vec<(usize, u8, String)>,
        counts: BTreeMap<Option<i64>, u64>,
    }
    let mut units = Units::default();
    let mut seen: BTreeMap<String, Seen> = BTreeMap::new();
    let mut params = BTreeMap::new();
    each_record(blob, |format, record| {
        units.learn(format, record);
        if format.name == "PARM" {
            if let (Some(name), Some(value)) = (format.string(record, "Name"), format.number(record, "Value")) {
                params.insert(name, value);
            }
        }
        if format.time.is_none() || matches!(format.name.as_str(), "FMTU" | "UNIT" | "MULT" | "PARM") {
            return;
        }
        let instance = units
            .instance(format)
            .and_then(|f| number(f.kind, record, f.offset))
            .map(|v| v as i64);
        if let Some(s) = seen.get_mut(&format.name) {
            *s.counts.entry(instance).or_default() += 1;
            return;
        }
        let fields = format
            .fields
            .iter()
            .enumerate()
            .filter(|(_, f)| plottable(f))
            .map(|(i, f)| (i, f.kind, f.name.clone()))
            .collect();
        seen.insert(
            format.name.clone(),
            Seen {
                kind: format.kind,
                fields,
                counts: BTreeMap::from([(instance, 1)]),
            },
        );
    })?;
    let mut out = Vec::new();
    for (name, s) in seen {
        if s.fields.is_empty() {
            continue;
        }
        let fields: Vec<(String, String)> = s
            .fields
            .iter()
            .map(|(i, kind, n)| (n.clone(), units.label(s.kind, *i, *kind)))
            .collect();
        for (instance, count) in s.counts {
            out.push(MessageInfo {
                name: name.clone(),
                instance,
                count,
                fields: fields.clone(),
            });
        }
    }
    Ok((out, params))
}

/// Time stamps in microseconds and the values at them.
pub type Column = (Vec<i128>, Vec<f64>);

/// The columns asked for as `(message, sensor, column)`, each as time stamps
/// in microseconds and values.
pub fn columns(blob: &[u8], wanted: &[(String, Option<i64>, String)]) -> Result<Vec<Column>, UlogError> {
    let mut out = vec![(Vec::new(), Vec::new()); wanted.len()];
    let mut units = Units::default();
    each_record(blob, |format, record| {
        units.learn(format, record);
        for ((name, instance, column), (t, v)) in wanted.iter().zip(&mut out) {
            if *name != format.name {
                continue;
            }
            let Some(time) = format.time.and_then(|at| bytes(record, at)).map(u64::from_le_bytes) else {
                continue;
            };
            let of = units
                .instance(format)
                .and_then(|f| number(f.kind, record, f.offset))
                .map(|v| v as i64);
            if of != *instance {
                continue;
            }
            if let Some(value) = format.number(record, column) {
                t.push(i128::from(time));
                v.push(value);
            }
        }
    })?;
    Ok(out)
}

impl Scan {
    fn take(&mut self, format: &Format, record: &[u8]) {
        let Some(time) = format.time.and_then(|at| bytes(record, at)).map(u64::from_le_bytes) else {
            return;
        };
        let time = i128::from(time);
        self.first = Some(self.first.map_or(time, |f| f.min(time)));
        self.last = self.last.max(time);
        if !self.messages.contains(&format.name) {
            self.messages.insert(format.name.clone());
        }
        match format.name.as_str() {
            "PARM" => {
                if let (Some(name), Some(value)) = (format.string(record, "Name"), format.number(record, "Value")) {
                    self.params.insert(name, value);
                }
            }
            "MSG" => {
                if let Some(text) = format.string(record, "Message").filter(|t| !t.is_empty()) {
                    self.texts.push((time, text));
                }
            }
            "VER" => {
                self.firmware = format.string(record, "FWS").unwrap_or_default();
                self.build = format.number(record, "BU").unwrap_or(0.0) as i64;
            }
            _ => {}
        }
        let Some((name, slots)) = &format.table else {
            return;
        };
        if format.fields.is_empty() {
            return;
        }
        let table = self.tables.entry(name).or_insert_with(|| {
            let names = WANTED.iter().find(|(n, _)| n == name).map_or(&[][..], |(_, c)| *c);
            Table {
                names,
                t: Vec::new(),
                cols: vec![Vec::new(); names.len()],
            }
        });
        table.t.push(time);
        for (column, slot) in table.cols.iter_mut().zip(slots) {
            let value = slot.and_then(|i| {
                let f = &format.fields[i];
                number(f.kind, record, f.offset)
            });
            column.push(value.filter(|v| v.is_finite()).unwrap_or(f64::NAN));
        }
    }

    /// The rows of `name` that pass `keep`; `None` when none do.
    fn rows(&self, name: &str, keep: impl Fn(&Table, usize) -> bool) -> Option<Rows<'_>> {
        let table = self.tables.get(name)?;
        let index: Vec<usize> = (0..table.t.len()).filter(|i| keep(table, *i)).collect();
        if index.is_empty() {
            return None;
        }
        Some(Rows { table, index })
    }

    fn all(&self, name: &str) -> Option<Rows<'_>> {
        self.rows(name, |_, _| true)
    }

    /// The rows of one sensor. A message without the column is one sensor.
    fn sensor(&self, name: &str, column: &str, instance: f64) -> Option<Rows<'_>> {
        self.rows(name, |t, i| {
            let v = t.at(column, i);
            v.is_nan() || v == instance
        })
    }

    /// The sensors a message was logged for, lowest first.
    fn instances(&self, name: &str, column: &str) -> Vec<f64> {
        let Some(table) = self.tables.get(name) else {
            return Vec::new();
        };
        let mut out: Vec<f64> = Vec::new();
        for i in 0..table.t.len() {
            let v = table.at(column, i);
            let v = if v.is_nan() { 0.0 } else { v };
            if !out.contains(&v) {
                out.push(v);
            }
        }
        out.sort_by(f64::total_cmp);
        out
    }

    fn first_sensor(&self, name: &str, column: &str) -> Option<Rows<'_>> {
        self.sensor(name, column, *self.instances(name, column).first()?)
    }

    fn param(&self, names: &[&str]) -> Option<f64> {
        names.iter().find_map(|n| self.params.get(*n).copied())
    }
}

impl Table {
    fn at(&self, column: &str, row: usize) -> f64 {
        self.names
            .iter()
            .position(|n| *n == column)
            .and_then(|c| self.cols[c].get(row))
            .copied()
            .unwrap_or(f64::NAN)
    }
}

struct Rows<'a> {
    table: &'a Table,
    index: Vec<usize>,
}

impl Rows<'_> {
    fn t(&self) -> Vec<i128> {
        self.index.iter().map(|i| self.table.t[*i]).collect()
    }

    /// One column; `None` when this log never carried a value in it.
    fn col(&self, name: &str) -> Option<Vec<f64>> {
        let at = self.table.names.iter().position(|n| *n == name)?;
        let out: Vec<f64> = self.index.iter().map(|i| self.table.cols[at][*i]).collect();
        out.iter().any(|v| !v.is_nan()).then_some(out)
    }

    /// A column whose writer leaves zeros in it when it has nothing to say.
    fn used(&self, name: &str) -> Option<Vec<f64>> {
        self.col(name).filter(|c| c.iter().any(|v| !v.is_nan() && *v != 0.0))
    }
}

// ---------------------------------------------------------------------------
// The topics
// ---------------------------------------------------------------------------

/// The last value at or before each moment of `axis`, NaN once it is older
/// than `max_age`.
fn hold(axis: &[i128], t: &[i128], v: &[f64], max_age: Option<i128>) -> Vec<f64> {
    let mut next = 0;
    let mut last: Option<(i128, f64)> = None;
    axis.iter()
        .map(|&now| {
            while next < t.len() && t[next] <= now {
                last = Some((t[next], v[next]));
                next += 1;
            }
            match last {
                Some((at, value)) if max_age.is_none_or(|age| now - at <= age) => value,
                _ => f64::NAN,
            }
        })
        .collect()
}

fn map(values: Vec<f64>, f: impl Fn(f64) -> f64) -> Vec<f64> {
    values.into_iter().map(f).collect()
}

fn triples(a: &[f64], b: &[f64], c: &[f64]) -> Col {
    Col::Arr(a.iter().zip(b).zip(c).map(|((a, b), c)| vec![*a, *b, *c]).collect())
}

fn put(log: &mut ULog, topic: &str, multi: u8, t: Vec<i128>, fields: Vec<(&str, Option<Col>)>) {
    let mut out: HashMap<String, Col> = fields
        .into_iter()
        .filter_map(|(name, col)| Some((name.to_string(), col?)))
        .collect();
    if out.is_empty() || t.is_empty() {
        return;
    }
    out.insert("timestamp".into(), Col::Int(t));
    log.data.entry(topic.into()).or_default().insert(multi, out);
}

/// Euler angles in degrees as the quaternion the review reads.
fn quaternion(roll: f64, pitch: f64, yaw: f64) -> Vec<f64> {
    let half = |deg: f64| (deg.to_radians() / 2.0).sin_cos();
    let ((sr, cr), (sp, cp), (sy, cy)) = (half(roll), half(pitch), half(yaw));
    vec![
        cr * cp * cy + sr * sp * sy,
        sr * cp * cy - cr * sp * sy,
        cr * sp * cy + sr * cp * sy,
        cr * cp * sy - sr * sp * cy,
    ]
}

/// ERR as a sentence: subsystem and code are `LogErrorSubsystem` and
/// `LogErrorCode` of ArduPilot. In two of them the code is not an error: the
/// refused mode's number, and the number of the EKF core that took over.
fn error_text(subsystem: i64, code: i64, mode: impl Fn(i128) -> String) -> (&'static str, String) {
    match subsystem {
        10 => return ("warning", format!("Mode change to {} refused", mode(i128::from(code)))),
        24 => return ("warning", format!("EKF primary core changed to {code}")),
        // The code is the set of fences breached.
        9 if code != 0 => {
            let fences = [
                (1, "maximum altitude"),
                (2, "circle"),
                (4, "polygon"),
                (8, "minimum altitude"),
            ];
            let hit: Vec<&str> = fences.iter().filter(|(b, _)| code & b != 0).map(|(_, n)| *n).collect();
            return ("error", format!("Fence breach: {}", hit.join(", ")));
        }
        _ => {}
    }
    let name = match subsystem {
        1 => "Main loop",
        2 => "Radio",
        3 => "Compass",
        4 => "Optical flow",
        5 => "Radio failsafe",
        6 => "Battery failsafe",
        7 => "GPS failsafe",
        8 => "Ground station failsafe",
        9 => "Fence breach",
        11 => "GPS",
        12 => "Crash check",
        13 => "Flip",
        14 => "Autotune",
        15 => "Parachute",
        16 => "EKF check",
        17 => "EKF failsafe",
        18 => "Barometer",
        19 => "CPU",
        20 => "ADS-B failsafe",
        21 => "Terrain data",
        22 => "Navigation",
        23 => "Terrain failsafe",
        25 => "Thrust loss check",
        26 => "Sensor failsafe",
        27 => "Leak failsafe",
        28 => "Pilot input",
        29 => "Vibration compensation",
        30 => "Internal error",
        31 => "Dead reckoning failsafe",
        other => return ("error", format!("Error in subsystem {other}, code {code}")),
    };
    if code == 0 {
        return ("info", format!("{name}: resolved"));
    }
    let what = match (subsystem, code) {
        (12, 1) => "crash detected",
        (12, 2) => "loss of control",
        (11, 2) => "glitch",
        (16, 2) => "bad variance",
        (18, 2) => "glitch",
        (18, 3) => "bad depth",
        (15, 2) => "not released, too low",
        (15, 3) => "not released, landed",
        (21, 2) => "missing",
        (22, 2) => "destination not accepted",
        (22, 3) => "return restarted",
        (22, 4) => "circle not started",
        (22, 5) => "destination outside the fence",
        (22, 6) => "no rangefinder for the return",
        (5..=8 | 17 | 19 | 20 | 23 | 26 | 27 | 29 | 31, 1) => "triggered",
        (25, 1) => "a motor may have lost thrust",
        (1, 1) => "inertial sensor delay",
        (2 | 3, 1) => "failed to initialise",
        (_, 4) => "unhealthy",
        _ => return ("error", format!("{name}: code {code}")),
    };
    ("error", format!("{name}: {what}"))
}

/// The subsystems whose ERR code 1 puts the vehicle into a failsafe.
const FAILSAFES: [i64; 9] = [5, 6, 7, 8, 17, 23, 26, 27, 31];

/// The ERR subsystem behind a mode change the autopilot made in a failsafe
/// (`ModeReason`). A plane and a rover write no ERR for theirs, so the reason
/// is the only trace of it. The general one has no subsystem of its own.
fn failsafe_reason(reason: i64) -> Option<i64> {
    Some(match reason {
        3 => 5,
        4 => 6,
        5 => 8,
        6 => 17,
        11 => 23,
        29 => 27,
        50 => 31,
        25 | 51 => 0,
        _ => return None,
    })
}

/// Bits of `failure_detector_status` for ArduPilot's own verdicts.
pub const FAILURE_BITS: [(i128, &str); 3] = [
    (1, "the crash check saw a crash"),
    (2, "the crash check saw a loss of control"),
    (4, "a motor may have lost thrust"),
];

const FRAME_CLASSES: [&str; 18] = [
    "",
    "Quad",
    "Hexa",
    "Octa",
    "OctaQuad",
    "Y6",
    "Helicopter",
    "Tricopter",
    "Single",
    "Coaxial",
    "Tailsitter",
    "Dual helicopter",
    "Dodecahexa",
    "Quad helicopter",
    "Deca",
    "Scripted",
    "Scripted",
    "Scripted",
];

/// Reads a DataFlash log as the topics of the review.
pub fn read(blob: &[u8]) -> Result<ULog, UlogError> {
    let scan = scan(blob)?;
    let first = scan.first.unwrap_or(0);
    let dialect = dialect_for_stack(Stack::ArduPilot);
    let firmware = if scan.firmware.is_empty() {
        scan.texts
            .iter()
            .map(|(_, t)| t)
            .find(|t| ardupilot_log_mav_type(0, t).is_some())
            .cloned()
            .unwrap_or_default()
    } else {
        scan.firmware.clone()
    };
    let kind = ardupilot_log_mav_type(scan.build, &firmware);
    let class = kind.map_or(VehicleClass::Other, vehicle_class);

    let mut log = ULog {
        start_timestamp: u64::try_from(first).unwrap_or(0),
        truncated: scan.truncated,
        ..ULog::default()
    };

    let mode_name = |number: i128| {
        let raw = kind.map(|k| dialect.decode_mode(i64::try_from(number).unwrap_or(-1), 1, k));
        match raw {
            Some(name) if !name.is_empty() && !name.starts_with("MODE_") => dialect.mode_label(&name),
            _ => format!("Mode {number}"),
        }
    };

    messages(&scan, &mut log, mode_name);
    status(&scan, &mut log, first);
    attitude(&scan, &mut log);
    imu(&scan, &mut log);
    estimator(&scan, &mut log);
    setpoints(&scan, &mut log);
    gps(&scan, &mut log);
    motors(&scan, &mut log);
    sensors(&scan, &mut log);
    throttle(&scan, &mut log, class);
    pilot(&scan, &mut log);

    let vehicle = match class {
        VehicleClass::Copter => {
            let frame = scan.param(&["FRAME_CLASS"]).unwrap_or(0.0) as usize;
            match FRAME_CLASSES.get(frame) {
                Some(name) if !name.is_empty() => format!("Copter ({name})"),
                _ => "Copter".into(),
            }
        }
        VehicleClass::Plane if scan.param(&["Q_ENABLE"]).unwrap_or(0.0) >= 1.0 => "Plane (VTOL)".into(),
        VehicleClass::Plane => "Plane".into(),
        VehicleClass::Rover => "Rover".into(),
        VehicleClass::Sub => "Sub".into(),
        VehicleClass::Other => String::new(),
    };
    for (key, value) in [
        ("ver_sw", firmware),
        ("ver_hw", board(&scan)),
        ("sys_name", dialect.label().into()),
    ] {
        log.info.insert(key.into(), super::ulog::Scalar::Str(value));
    }
    let numbers: std::collections::BTreeSet<i128> = scan
        .all("MODE")
        .and_then(|r| r.col("ModeNum"))
        .unwrap_or_default()
        .iter()
        .filter(|v| !v.is_nan())
        .map(|v| *v as i128)
        .collect();
    log.dataflash = Some(Dataflash {
        stack: dialect.label(),
        mode_names: numbers.into_iter().map(|n| (n, mode_name(n))).collect(),
        recovery_modes: ["RTL", "SMART_RTL", "AUTO_RTL", "QRTL"]
            .iter()
            .map(|m| dialect.mode_label(m))
            .collect(),
        messages: scan.messages.iter().cloned().collect(),
        dropped: scan
            .all("DSF")
            .and_then(|r| r.col("Dp"))
            .map_or(0, |d| d.iter().copied().fold(0.0, f64::max) as u64),
        vehicle,
    });
    Ok(log)
}

/// The board, from the system id line ArduPilot prints at the start of every
/// log: a name and three words of eight hex digits.
fn board(scan: &Scan) -> String {
    let id = scan.texts.iter().find_map(|(_, t)| {
        let words: Vec<&str> = t.split_whitespace().collect();
        let hex = |w: &&str| w.len() == 8 && w.chars().all(|c| c.is_ascii_hexdigit());
        (words.len() == 4 && words[1..].iter().all(hex)).then(|| words[0].to_string())
    });
    id.unwrap_or_default()
}

fn messages(scan: &Scan, log: &mut ULog, mode: impl Fn(i128) -> String) {
    let stamp = |t: i128| u64::try_from(t).unwrap_or(0);
    // MSG carries no severity, so the text stands as information; what went
    // wrong is in ERR.
    for (t, text) in &scan.texts {
        log.messages.push(LogMessage {
            t: stamp(*t),
            level: "info",
            text: text.clone(),
        });
    }
    for (t, subsystem, code) in errors(scan) {
        let (level, text) = error_text(subsystem, code, &mode);
        log.messages.push(LogMessage {
            t: stamp(t),
            level,
            text,
        });
    }
    log.messages.sort_by_key(|m| m.t);
}

fn errors(scan: &Scan) -> Vec<(i128, i64, i64)> {
    let Some(rows) = scan.all("ERR") else {
        return Vec::new();
    };
    let (Some(subsystem), Some(code)) = (rows.col("Subsys"), rows.col("ECode")) else {
        return Vec::new();
    };
    rows.t()
        .into_iter()
        .zip(subsystem.iter().zip(&code))
        .map(|(t, (s, c))| (t, *s as i64, *c as i64))
        .collect()
}

/// When the vehicle was armed or disarmed: ARM, or the two events of a
/// firmware that logs no ARM.
fn arming(scan: &Scan) -> Vec<(i128, bool)> {
    if let Some(rows) = scan.all("ARM") {
        if let Some(state) = rows.col("ArmState") {
            return rows.t().into_iter().zip(state).map(|(t, s)| (t, s >= 1.0)).collect();
        }
    }
    let Some(rows) = scan.rows("EV", |t, i| matches!(t.at("Id", i) as i64, 10 | 11)) else {
        return Vec::new();
    };
    let ids = rows.col("Id").unwrap_or_default();
    rows.t().into_iter().zip(ids).map(|(t, id)| (t, id == 10.0)).collect()
}

/// MODE, ARM and ERR are written when something changes. The review reads a
/// state that is sampled, so it is written out between the changes, up to the
/// last record of the log.
fn status(scan: &Scan, log: &mut ULog, first: i128) {
    let modes: Vec<(i128, f64)> = scan
        .all("MODE")
        .map(|r| r.t().into_iter().zip(r.col("ModeNum").unwrap_or_default()).collect())
        .unwrap_or_default();
    let reasons: Vec<Option<i64>> = scan
        .all("MODE")
        .and_then(|r| r.col("Rsn"))
        .unwrap_or_default()
        .iter()
        .map(|r| failsafe_reason(*r as i64))
        .collect();
    let arming = arming(scan);
    let errors = errors(scan);
    let step = STATUS_STEP_US.max((scan.last - first) / MAX_STATUS_POINTS);
    let mut axis: Vec<i128> = Vec::new();
    let mut now = first;
    while now < scan.last {
        axis.push(now);
        now += step;
    }
    axis.push(scan.last);
    axis.extend(modes.iter().map(|m| m.0));
    axis.extend(arming.iter().map(|a| a.0));
    axis.extend(errors.iter().map(|e| e.0));
    axis.sort_unstable();
    axis.dedup();

    let mut mode = modes.first().map_or(0, |m| m.1 as i128);
    // A log that opens with a disarm began in the air.
    let mut armed = arming.first().is_some_and(|a| !a.1);
    let mut active: Vec<i64> = Vec::new();
    let mut by_mode: Option<i64> = None;
    let mut failure = 0i128;
    let (mut m, mut a, mut e) = (0, 0, 0);
    let (mut nav, mut arm, mut failsafe, mut failures, mut radio) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for &now in &axis {
        while m < modes.len() && modes[m].0 <= now {
            mode = modes[m].1 as i128;
            by_mode = reasons.get(m).copied().flatten();
            m += 1;
        }
        while e < errors.len() && errors[e].0 <= now {
            let (_, subsystem, code) = errors[e];
            if FAILSAFES.contains(&subsystem) {
                active.retain(|s| *s != subsystem);
                if code != 0 {
                    active.push(subsystem);
                }
            }
            failure |= match (subsystem, code) {
                (12, 1) => 1,
                (12, 2) => 2,
                (25, 1) => 4,
                _ => 0,
            };
            e += 1;
        }
        while a < arming.len() && arming[a].0 <= now {
            // A battery failsafe is never reported as resolved; it ends with
            // the flight.
            if armed && !arming[a].1 {
                active.clear();
                by_mode = None;
            }
            armed = arming[a].1;
            a += 1;
        }
        nav.push(mode);
        arm.push(if armed { 2 } else { 1 });
        failsafe.push(i128::from(!active.is_empty() || by_mode.is_some()));
        failures.push(failure);
        radio.push(f64::from(u8::from(active.contains(&5) || by_mode == Some(5))));
    }
    // Only a firmware that reports a radio failsafe can say there was none.
    let reported = errors.iter().any(|e| e.1 == 5) || reasons.contains(&Some(5));
    let lost = reported.then_some(Col::Float(radio));
    let rssi = scan.all("RSSI").and_then(|r| Some((r.t(), r.used("RXRSSI")?)));
    let rssi = rssi.map(|(t, v)| Col::Float(hold(&axis, &t, &v, Some(2_000_000))));
    put(
        log,
        "input_rc",
        0,
        axis.clone(),
        vec![("rssi", rssi), ("rc_lost", lost)],
    );
    put(
        log,
        "vehicle_status",
        0,
        axis,
        vec![
            ("nav_state", (!modes.is_empty()).then_some(Col::Int(nav))),
            ("arming_state", (!arming.is_empty()).then_some(Col::Int(arm))),
            ("failsafe", Some(Col::Int(failsafe))),
            ("failure_detector_status", Some(Col::Int(failures))),
        ],
    );
}

fn attitude(scan: &Scan, log: &mut ULog) {
    if let Some(rows) = scan.all("ATT") {
        if let (Some(r), Some(p), Some(y)) = (rows.col("Roll"), rows.col("Pitch"), rows.col("Yaw")) {
            let q = (0..r.len()).map(|i| quaternion(r[i], p[i], y[i])).collect();
            put(log, "vehicle_attitude", 0, rows.t(), vec![("q", Some(Col::Arr(q)))]);
        }
        // An axis the vehicle does not command is logged as zero: the yaw of a
        // plane, the roll of a rover.
        let target = |name: &str| {
            rows.used(name)
                .map(|c| Col::Float(map(c, |d| ((d + 180.0).rem_euclid(360.0) - 180.0).to_radians())))
        };
        put(
            log,
            "vehicle_attitude_setpoint",
            0,
            rows.t(),
            vec![
                ("roll_body", target("DesRoll")),
                ("pitch_body", target("DesPitch")),
                ("yaw_body", target("DesYaw")),
            ],
        );
    }
    if let Some(rows) = scan.all("RATE") {
        let radians = |name: &str| rows.col(name).map(|c| map(c, f64::to_radians));
        if let (Some(r), Some(p), Some(y)) = (radians("R"), radians("P"), radians("Y")) {
            put(
                log,
                "vehicle_angular_velocity",
                0,
                rows.t(),
                vec![("xyz", Some(triples(&r, &p, &y)))],
            );
            let target = |name: &str| rows.used(name).map(|c| Col::Float(map(c, f64::to_radians)));
            put(
                log,
                "vehicle_rates_setpoint",
                0,
                rows.t(),
                vec![
                    ("roll", target("RDes")),
                    ("pitch", target("PDes")),
                    ("yaw", target("YDes")),
                ],
            );
            return;
        }
    }
    if let Some(rows) = scan.first_sensor("IMU", "I") {
        if let (Some(x), Some(y), Some(z)) = (rows.col("GyrX"), rows.col("GyrY"), rows.col("GyrZ")) {
            put(
                log,
                "sensor_combined",
                0,
                rows.t(),
                vec![("gyro_rad", Some(triples(&x, &y, &z)))],
            );
        }
    }
}

fn imu(scan: &Scan, log: &mut ULog) {
    let mut ids = scan.instances("VIBE", "IMU");
    let from_vibe = !ids.is_empty();
    if !from_vibe {
        ids = scan.instances("IMU", "I");
    }
    for id in ids {
        let imu = scan.sensor("IMU", "I", id);
        let temperature = imu.as_ref().and_then(|r| Some((r.t(), r.used("T")?)));
        let multi = id.clamp(0.0, 255.0) as u8;
        if !from_vibe {
            if let Some((t, v)) = temperature {
                put(
                    log,
                    "vehicle_imu_status",
                    multi,
                    t,
                    vec![("temperature_accel", Some(Col::Float(v)))],
                );
            }
            continue;
        }
        let Some(rows) = scan.sensor("VIBE", "IMU", id) else {
            continue;
        };
        // The limits are per axis, so the worst axis is the level.
        let level = match (rows.col("VibeX"), rows.col("VibeY"), rows.col("VibeZ")) {
            (Some(x), Some(y), Some(z)) => Some(Col::Float((0..x.len()).map(|i| x[i].max(y[i]).max(z[i])).collect())),
            _ => None,
        };
        let axis = rows.t();
        let temperature = temperature.map(|(t, v)| Col::Float(hold(&axis, &t, &v, Some(2_000_000))));
        put(
            log,
            "vehicle_imu_status",
            multi,
            axis,
            vec![
                ("accel_vibration_metric", level),
                ("accel_clipping_count", rows.col("Clip").map(Col::Float)),
                ("temperature_accel", temperature),
            ],
        );
    }
}

/// Where the EKF put its origin, or home when it logged none: latitude,
/// longitude, altitude.
fn origin(scan: &Scan) -> Option<(f64, f64, f64)> {
    [0.0, 1.0].iter().find_map(|kind| {
        let rows = scan.rows("ORGN", |t, i| t.at("Type", i) == *kind)?;
        let (lat, lon, alt) = (rows.col("Lat")?, rows.col("Lng")?, rows.col("Alt")?);
        let at = (0..lat.len()).find(|i| lat[*i] != 0.0 || lon[*i] != 0.0)?;
        Some((lat[at], lon[at], alt[at]))
    })
}

fn estimator(scan: &Scan, log: &mut ULog) {
    let ekf3 = ["XKF1", "XKF2", "XKF4"];
    let ekf2 = ["NKF1", "NKF2", "NKF4"];
    let prefer2 = scan.param(&["AHRS_EKF_TYPE"]) == Some(2.0);
    let order = if prefer2 { [ekf2, ekf3] } else { [ekf3, ekf2] };
    let names = order
        .into_iter()
        .find(|n| scan.tables.contains_key(n[0]))
        .unwrap_or(ekf3);

    // Every core logs; the vehicle flies on the primary one.
    let primary = scan.all(names[2]).and_then(|r| Some((r.t(), r.col("PI")?)));
    let flown = |name: &str| {
        let table = scan.tables.get(name)?;
        let lead = match &primary {
            Some((t, v)) => hold(&table.t, t, v, None),
            None => Vec::new(),
        };
        let start = primary.as_ref().and_then(|p| p.1.first()).copied().unwrap_or(0.0);
        scan.rows(name, |t, i| {
            let core = t.at("C", i);
            let lead = lead.get(i).copied().filter(|v| !v.is_nan()).unwrap_or(start);
            core.is_nan() || core == lead.max(0.0)
        })
    };

    if let Some(rows) = flown(names[2]) {
        let ratio = |name: &str| rows.used(name).map(Col::Float);
        put(
            log,
            "estimator_status",
            0,
            rows.t(),
            vec![
                ("vel_test_ratio", ratio("SV")),
                ("pos_test_ratio", ratio("SP")),
                ("hgt_test_ratio", ratio("SH")),
                ("mag_test_ratio", ratio("SM")),
                ("tas_test_ratio", ratio("SVT")),
            ],
        );
    }
    if let Some(rows) = flown(names[0]) {
        let t = rows.t();
        let col = |name: &str| rows.col(name).map(Col::Float);
        let reference = origin(scan);
        let fixed = |v: Option<f64>| v.map(|v| Col::Float(vec![v; t.len()]));
        let counter = |id: f64| {
            let events = scan
                .rows("EV", |e, i| e.at("Id", i) == id)
                .map(|r| r.t())
                .unwrap_or_default();
            Some(Col::Int(
                t.iter()
                    .map(|now| i128::try_from(events.partition_point(|e| e <= now)).unwrap_or(0))
                    .collect(),
            ))
        };
        put(
            log,
            "vehicle_local_position",
            0,
            t.clone(),
            vec![
                ("x", col("PN")),
                ("y", col("PE")),
                ("z", col("PD")),
                ("vx", col("VN")),
                ("vy", col("VE")),
                ("vz", col("VD")),
                ("ref_lat", fixed(reference.map(|r| r.0))),
                ("ref_lon", fixed(reference.map(|r| r.1))),
                ("ref_alt", fixed(reference.map(|r| r.2))),
                ("z_reset_counter", counter(60.0)),
                ("heading_reset_counter", counter(62.0)),
            ],
        );
        if let (Some(x), Some(y), Some(z)) = (rows.col("GX"), rows.col("GY"), rows.col("GZ")) {
            let rad = |v: Vec<f64>| map(v, f64::to_radians);
            let bias = triples(&rad(x), &rad(y), &rad(z));
            put(
                log,
                "estimator_sensor_bias",
                0,
                t.clone(),
                vec![("gyro_bias", Some(bias))],
            );
        }
    }
    if let Some(rows) = flown(names[1]) {
        if let (Some(n), Some(e)) = (rows.used("VWN"), rows.used("VWE")) {
            put(
                log,
                "wind",
                0,
                rows.t(),
                vec![
                    ("windspeed_north", Some(Col::Float(n))),
                    ("windspeed_east", Some(Col::Float(e))),
                ],
            );
        }
    }
    if let Some(rows) = scan.all("POS") {
        put(
            log,
            "vehicle_global_position",
            0,
            rows.t(),
            vec![("alt", rows.col("Alt").map(Col::Float))],
        );
    }
}

/// The position controller logs north, east and down apart, and only while it
/// is flying: a gap is a stretch the pilot or another controller flew.
fn setpoints(scan: &Scan, log: &mut ULog) {
    let parts = [scan.all("PSCN"), scan.all("PSCE"), scan.all("PSCD")];
    let mut axis: Vec<i128> = parts.iter().flatten().flat_map(Rows::t).collect();
    axis.sort_unstable();
    axis.dedup();
    let held = |part: usize, name: &str| {
        let rows = parts[part].as_ref()?;
        Some(Col::Float(hold(&axis, &rows.t(), &rows.col(name)?, Some(HOLD_US))))
    };
    let fields = vec![
        ("x", held(0, "TPN")),
        ("y", held(1, "TPE")),
        ("z", held(2, "TPD")),
        ("vx", held(0, "TVN")),
        ("vy", held(1, "TVE")),
        ("vz", held(2, "TVD")),
    ];
    put(log, "vehicle_local_position_setpoint", 0, axis.clone(), fields);
}

fn gps(scan: &Scan, log: &mut ULog) {
    let ids = scan.instances("GPS", "I");
    let used = |id: f64| {
        scan.rows("GPS", |t, i| t.at("I", i) == id && t.at("U", i) == 1.0)
            .map_or(0, |r| r.index.len())
    };
    // The receiver that was flown on for longest, the first one on a tie.
    let mut best: Option<(f64, usize)> = None;
    for id in ids {
        let n = used(id);
        if best.is_none_or(|b| n > b.1) {
            best = Some((id, n));
        }
    }
    let Some((id, _)) = best else {
        return;
    };
    let Some(rows) = scan.sensor("GPS", "I", id) else {
        return;
    };
    let axis = rows.t();
    let accuracy = scan.sensor("GPA", "I", id);
    let quality = |name: &str| {
        let gpa = accuracy.as_ref()?;
        Some(Col::Float(hold(&axis, &gpa.t(), &gpa.used(name)?, Some(2_000_000))))
    };
    let (north, east) = match (rows.col("Spd"), rows.col("GCrs")) {
        (Some(speed), Some(course)) => {
            let part = |f: fn(f64) -> f64| {
                let v = speed.iter().zip(&course).map(|(s, c)| s * f(c.to_radians())).collect();
                Some(Col::Float(v))
            };
            (part(f64::cos), part(f64::sin))
        }
        _ => (None, None),
    };
    let col = |name: &str| rows.col(name).map(Col::Float);
    let fields = vec![
        ("fix_type", col("Status")),
        ("satellites_used", col("NSats")),
        ("lat", col("Lat")),
        ("lon", col("Lng")),
        ("alt", rows.used("Alt").map(Col::Float)),
        ("eph", quality("HAcc")),
        ("epv", quality("VAcc")),
        ("s_variance_m_s", quality("SAcc")),
        ("vel_n_m_s", north),
        ("vel_e_m_s", east),
    ];
    put(log, "vehicle_gps_position", 0, axis.clone(), fields);
}

/// The motor a servo function drives, counted from 0.
fn motor_of(function: f64) -> Option<usize> {
    match function as i64 {
        f @ 33..=40 => usize::try_from(f - 33).ok(),
        f @ 82..=85 => usize::try_from(f - 82 + 8).ok(),
        _ => None,
    }
}

/// RCOU is one column per output pin. Which pin is a motor is a parameter, and
/// a motor's range too: 1 is the most the mixer will ask of it.
fn motors(scan: &Scan, log: &mut ULog) {
    let Some(rows) = scan.all("RCOU") else {
        return;
    };
    let t = rows.t();
    let function = |pin: usize| scan.params.get(&format!("SERVO{}_FUNCTION", pin + 1)).copied();
    // On a helicopter the motor functions are swashplate and tail servos, and
    // on a tricopter motor 7 turns the tail.
    let frame = scan.param(&["FRAME_CLASS"]).unwrap_or(0.0) as i64;
    let helicopter = matches!(frame, 6 | 11 | 13);
    let mut slots: Vec<Option<Vec<f64>>> = vec![None; 12];
    for (pin, name) in RCOU.iter().enumerate() {
        if let Some(motor) = function(pin).and_then(motor_of) {
            if !helicopter && !(frame == 7 && motor == 6) {
                slots[motor] = rows.col(name);
            }
        }
    }
    if slots[0].is_some() {
        let width = slots.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
        let low = scan
            .param(&["MOT_PWM_MIN", "Q_M_PWM_MIN"])
            .filter(|v| *v > 0.0)
            .unwrap_or(1000.0);
        let high = scan
            .param(&["MOT_PWM_MAX", "Q_M_PWM_MAX"])
            .filter(|v| *v > low)
            .unwrap_or(low + 1000.0);
        let limit = scan
            .param(&["MOT_SPIN_MAX", "Q_M_SPIN_MAX"])
            .filter(|v| *v > 0.1)
            .unwrap_or(0.95);
        let control = (0..t.len())
            .map(|i| {
                slots[..width]
                    .iter()
                    .map(|s| {
                        s.as_ref()
                            .map_or(f64::NAN, |c| ((c[i] - low) / (high - low) / limit).clamp(0.0, 1.0))
                    })
                    .collect()
            })
            .collect();
        put(log, "actuator_motors", 0, t, vec![("control", Some(Col::Arr(control)))]);
        return;
    }
    let output = (0..t.len())
        .map(|i| RCOU[..8].iter().map(|n| rows.table.at(n, rows.index[i])).collect())
        .collect();
    put(log, "actuator_outputs", 0, t, vec![("output", Some(Col::Arr(output)))]);
}

fn sensors(scan: &Scan, log: &mut ULog) {
    let multi = |id: f64| id.clamp(0.0, 255.0) as u8;
    for id in scan.instances("MAG", "I") {
        let Some(rows) = scan.sensor("MAG", "I", id) else {
            continue;
        };
        let gauss = |name: &str| rows.col(name).map(|c| Col::Float(map(c, |v| v / 1000.0)));
        let fields = vec![("x", gauss("MagX")), ("y", gauss("MagY")), ("z", gauss("MagZ"))];
        put(log, "sensor_mag", multi(id), rows.t(), fields);
    }
    if let Some(rows) = scan.first_sensor("BARO", "I") {
        // Alt counts from the ground. A firmware before AltAMSL is lifted to
        // sea level with the origin, so it stands beside the GPS altitude.
        let altitude = rows.used("AltAMSL").or_else(|| {
            let ground = origin(scan).map_or(0.0, |o| o.2);
            rows.col("Alt").map(|c| map(c, |v| v + ground))
        });
        let fields = vec![
            ("baro_alt_meter", altitude.map(Col::Float)),
            ("baro_temp_celcius", rows.used("Temp").map(Col::Float)),
        ];
        put(log, "vehicle_air_data", 0, rows.t(), fields);
    }
    let instance = if scan.all("BAT").is_some_and(|r| r.col("Inst").is_some()) {
        "Inst"
    } else {
        "Instance"
    };
    if let Some(rows) = scan.first_sensor("BAT", instance) {
        // 255 is a battery without a capacity to count against.
        let remaining = rows
            .col("RemPct")
            .map(|c| map(c, |v| if v > 100.0 { f64::NAN } else { v / 100.0 }))
            .filter(|c| c.iter().any(|v| !v.is_nan()));
        let fields = vec![
            ("voltage_v", rows.col("Volt").map(Col::Float)),
            ("current_a", rows.col("Curr").map(Col::Float)),
            ("discharged_mah", rows.col("CurrTot").map(Col::Float)),
            ("remaining", remaining.map(Col::Float)),
        ];
        put(log, "battery_status", 0, rows.t(), fields);
    }
    if let Some(rows) = scan.first_sensor("ARSP", "I") {
        let speed = rows.used("Airspeed").map(Col::Float);
        put(log, "airspeed", 0, rows.t(), vec![("indicated_airspeed_m_s", speed)]);
    }
    for id in scan.instances("RFND", "Instance") {
        let Some(rows) = scan.sensor("RFND", "Instance", id) else {
            continue;
        };
        // Status 4 is a good reading; the others repeat the last or the limit.
        let status = rows.col("Stat");
        let distance = rows.col("Dist").map(|c| {
            let good = |i: usize| status.as_ref().is_none_or(|s| s[i] == 4.0);
            c.iter()
                .enumerate()
                .map(|(i, v)| if good(i) { *v } else { f64::NAN })
                .collect::<Vec<_>>()
        });
        let distance = distance.filter(|c| c.iter().any(|v| !v.is_nan())).map(Col::Float);
        put(
            log,
            "distance_sensor",
            multi(id),
            rows.t(),
            vec![("current_distance", distance)],
        );
    }
    if let Some(rows) = scan.all("PM") {
        // Tenths of a percent.
        let load = rows.used("Load").map(|c| Col::Float(map(c, |v| v / 1000.0)));
        put(log, "cpuload", 0, rows.t(), vec![("load", load)]);
    }
    let escs: Vec<(usize, Rows<'_>)> = scan
        .instances("ESC", "Instance")
        .into_iter()
        .filter_map(|id| Some((id.clamp(0.0, 255.0) as usize, scan.sensor("ESC", "Instance", id)?)))
        .collect();
    if let Some((_, lead)) = escs.first() {
        let axis = lead.t();
        let names: Vec<(String, Option<Col>)> = escs
            .iter()
            .map(|(id, rows)| {
                let rpm = rows
                    .col("RPM")
                    .map(|c| Col::Float(hold(&axis, &rows.t(), &c, Some(1_000_000))));
                (format!("esc[{id}].esc_rpm"), rpm)
            })
            .collect();
        let count = escs.iter().map(|(id, _)| *id as i128 + 1).max().unwrap_or(0);
        let mut fields: Vec<(&str, Option<Col>)> = names.iter().map(|(n, c)| (n.as_str(), c.clone())).collect();
        fields.push(("esc_count", Some(Col::Int(vec![count; axis.len()]))));
        put(log, "esc_status", 0, axis.clone(), fields);
    }
}

fn throttle(scan: &Scan, log: &mut ULog, class: VehicleClass) {
    let (name, column) = if scan.tables.contains_key("THR") {
        ("THR", "ThrOut")
    } else {
        ("CTUN", "ThO")
    };
    let Some(rows) = scan.all(name) else {
        return;
    };
    let Some(values) = rows.col(column) else {
        return;
    };
    // A copter and a sub log 0 to 1, a plane and a rover percent.
    let percent = match class {
        VehicleClass::Copter | VehicleClass::Sub => false,
        VehicleClass::Plane | VehicleClass::Rover => true,
        VehicleClass::Other => values.iter().any(|v| *v > 1.5),
    };
    let scale = if percent { 0.01 } else { 1.0 };
    let xyz = values.iter().map(|v| vec![0.0, 0.0, -v * scale]).collect();
    put(
        log,
        "vehicle_thrust_setpoint",
        0,
        rows.t(),
        vec![("xyz", Some(Col::Arr(xyz)))],
    );
}

fn pilot(scan: &Scan, log: &mut ULog) {
    let Some(rows) = scan.all("RCIN") else {
        return;
    };
    let stick = |map_name: &str, default: usize, centred: bool| {
        let channel = scan.param(&[map_name]).map_or(default, |v| v.clamp(1.0, 16.0) as usize);
        let p = |what: &str| scan.params.get(&format!("RC{channel}_{what}")).copied();
        let (low, high) = (p("MIN").unwrap_or(1000.0), p("MAX").unwrap_or(2000.0));
        let trim = p("TRIM").unwrap_or(1500.0);
        let sign = if p("REVERSED") == Some(1.0) { -1.0 } else { 1.0 };
        let values = rows.used(&format!("C{channel}"))?;
        if high <= low {
            return None;
        }
        Some(map(values, |pwm| {
            // No receiver, no pulse.
            if pwm < 800.0 {
                f64::NAN
            } else if !centred {
                let v = ((pwm - low) / (high - low)).clamp(0.0, 1.0);
                if sign < 0.0 {
                    1.0 - v
                } else {
                    v
                }
            } else {
                let span = if pwm >= trim { high - trim } else { trim - low };
                sign * ((pwm - trim) / span.max(1.0)).clamp(-1.0, 1.0)
            }
        }))
    };
    // Stick forward is a low pulse on ArduPilot and a positive pitch here.
    let pitch = stick("RCMAP_PITCH", 2, true).map(|c| map(c, |v| -v));
    let fields = vec![
        ("roll", stick("RCMAP_ROLL", 1, true).map(Col::Float)),
        ("pitch", pitch.map(Col::Float)),
        ("yaw", stick("RCMAP_YAW", 4, true).map(Col::Float)),
        ("throttle", stick("RCMAP_THROTTLE", 3, false).map(Col::Float)),
    ];
    put(log, "manual_control_setpoint", 0, rows.t(), fields);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_half_float_reads_as_its_value() {
        assert_eq!(half(0x3C00), 1.0);
        assert_eq!(half(0xC000), -2.0);
        assert_eq!(half(0x3555), 0.333_251_953_125);
        assert_eq!(half(0), 0.0);
        assert!(half(0x7E00).is_nan());
    }

    #[test]
    fn a_held_value_goes_stale() {
        let got = hold(&[0, 10, 20, 40], &[5, 15], &[1.0, 2.0], Some(10));
        assert!(got[0].is_nan() && got[3].is_nan());
        assert_eq!(&got[1..3], &[1.0, 2.0]);
    }

    #[test]
    fn a_code_that_is_a_number_is_not_read_as_an_error() {
        let name = |n: i128| format!("mode {n}");
        assert_eq!(error_text(10, 5, name).0, "warning");
        assert_eq!(
            error_text(24, 0, name),
            ("warning", "EKF primary core changed to 0".into())
        );
        assert_eq!(error_text(5, 0, name), ("info", "Radio failsafe: resolved".into()));
        assert_eq!(error_text(12, 1, name), ("error", "Crash check: crash detected".into()));
        assert_eq!(
            error_text(99, 7, name),
            ("error", "Error in subsystem 99, code 7".into())
        );
    }
}
