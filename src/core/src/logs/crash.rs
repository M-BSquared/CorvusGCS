//! What a log says about how its flight ended: whether the vehicle came down
//! hard, when, and what went wrong in the seconds before.
//!
//! It reads the log at the rate it was written, not the thinned plots of the
//! review: an impact is over in a tenth of a second. What it gives is evidence
//! in the order it happened, never a verdict on the cause: the first thing that
//! left its normal course is usually the reason, and the reader can see it.

use serde_json::{json, Map, Value};

use crate::dialect::{CrashSign, Dialect};
use crate::json::num;

/// Seconds before the end that are looked at.
const BEFORE_S: f64 = 30.0;
const AFTER_S: f64 = 10.0;
/// A fall of this many metres in a second that stops at once is an impact when
/// something else says so too.
const FALL_M: f64 = 3.0;
/// The same without anything else to say so.
const HARD_FALL_M: f64 = 4.0;
/// Speed lost within a second against something in the way.
const STOPPED_M_S: f64 = 6.0;
/// Four times gravity.
const SPIKE_M_S2: f64 = 40.0;
/// No vehicle that is not meant to tilts this far.
const TIPPED_DEG: f64 = 65.0;
/// How far an angle is off what was asked before it counts as lost.
const ASTRAY_DEG: f64 = 20.0;
/// Height over the ground it was armed on that counts as flying.
const FLYING_M: f64 = 3.0;
const MAX_TIMELINE: usize = 40;

/// One quantity over the flight, in the order of time.
#[derive(Debug, Default, Clone)]
pub struct Line {
    pub t: Vec<f64>,
    pub v: Vec<f64>,
}

impl Line {
    /// Only what is a number, and only while time moves on.
    pub fn new(t: &[f64], v: &[f64]) -> Line {
        let mut out = Line::default();
        for (t, v) in t.iter().zip(v) {
            if t.is_finite() && v.is_finite() && out.t.last().is_none_or(|last| t >= last) {
                out.t.push(*t);
                out.v.push(*v);
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.t.is_empty()
    }

    /// The samples from `from` to `to`, both included.
    fn part(&self, from: f64, to: f64) -> (&[f64], &[f64]) {
        let a = self.t.partition_point(|t| *t < from);
        let b = self.t.partition_point(|t| *t <= to).max(a);
        (&self.t[a..b], &self.v[a..b])
    }

    /// The last value at or before `t` that is not older than `age`.
    fn at(&self, t: f64, age: f64) -> Option<f64> {
        let i = self.t.partition_point(|x| *x <= t).checked_sub(1)?;
        (t - self.t[i] <= age).then(|| self.v[i])
    }

    /// The value furthest from zero in a stretch, and when.
    fn peak(&self, from: f64, to: f64) -> Option<(f64, f64)> {
        let (t, v) = self.part(from, to);
        t.iter()
            .zip(v)
            .map(|(t, v)| (*t, *v))
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
    }

    fn lowest(&self, from: f64, to: f64) -> Option<(f64, f64)> {
        let (t, v) = self.part(from, to);
        t.iter()
            .zip(v)
            .map(|(t, v)| (*t, *v))
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }

    fn median(&self, from: f64, to: f64) -> Option<f64> {
        let mut v = self.part(from, to).1.to_vec();
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied()
    }

    /// The first moment from `from` on where `wrong` holds for `hold` seconds.
    fn first_held(&self, from: f64, to: f64, hold: f64, wrong: impl Fn(f64, f64) -> bool) -> Option<f64> {
        let (t, v) = self.part(from, to);
        let mut since: Option<f64> = None;
        for (t, v) in t.iter().zip(v) {
            if !wrong(*t, *v) {
                since = None;
                continue;
            }
            let start = *since.get_or_insert(*t);
            if t - start >= hold {
                return Some(start);
            }
        }
        None
    }
}

/// A flight as the evidence is gathered from, whatever kind of log it came in.
pub struct Flight {
    pub dialect: Dialect,
    /// Metres, up is positive.
    pub altitude: Line,
    pub speed: Line,
    pub roll: Line,
    pub pitch: Line,
    pub roll_setpoint: Line,
    pub pitch_setpoint: Line,
    /// Percent.
    pub throttle: Line,
    pub voltage: Line,
    /// The length of the acceleration, m/s².
    pub acceleration: Line,
    pub armed: Vec<(f64, f64)>,
    /// Name, start, end.
    pub modes: Vec<(String, f64, f64)>,
    /// Time, level, text.
    pub messages: Vec<(f64, String, String)>,
    /// The autopilot's own failure detector: when, and what it said.
    pub detector: Option<(f64, Vec<&'static str>)>,
    /// The log ends while the vehicle is still armed.
    pub open: bool,
    /// The file stops in the middle of a record.
    pub cut: bool,
}

struct Impact {
    t: f64,
    /// Metres lost in the second before, or metres per second when it ran into something.
    force: f64,
    fell: bool,
}

/// What the evidence comes to, the worst last.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
enum Verdict {
    NeverFlew,
    Unknown,
    None,
    EndsInFlight,
    HardLanding,
    Crash,
}

impl Verdict {
    fn id(self) -> &'static str {
        match self {
            Verdict::NeverFlew => "never_flew",
            Verdict::Unknown => "unknown",
            Verdict::None => "none",
            Verdict::EndsInFlight => "ends_in_flight",
            Verdict::HardLanding => "hard_landing",
            Verdict::Crash => "crash",
        }
    }
}

fn r(v: f64, digits: i32) -> Value {
    let k = 10f64.powi(digits);
    num((v * k).round() / k)
}

fn opt(v: Option<f64>, digits: i32) -> Value {
    v.map_or(Value::Null, |v| r(v, digits))
}

fn nothing(verdict: Verdict, why: &str) -> Value {
    json!({"verdict": verdict.id(), "t": null, "sure": verdict == Verdict::NeverFlew,
           "evidence": [why], "leads": [], "timeline": [], "before": []})
}

fn serious(finding: &Value) -> bool {
    matches!(finding["level"].as_str(), Some("critical" | "warning"))
}

impl Flight {
    /// Everything the log says about its end. `findings` are the review's own.
    /// A log with several flights is about the worst of them.
    pub fn evidence(&self, findings: &[Value]) -> Value {
        let mut worst: Option<(Verdict, Value)> = None;
        for (i, (from, to)) in self.armed.iter().enumerate() {
            let last = i + 1 == self.armed.len();
            let next = self.armed.get(i + 1).map_or(f64::INFINITY, |n| n.0);
            let leg = Leg {
                flight: self,
                from: *from,
                to: *to,
                until: next.min(to + AFTER_S),
                open: self.open && last,
                cut: self.cut && last,
            };
            let (verdict, evidence) = leg.evidence(findings);
            if worst.as_ref().is_none_or(|w| verdict >= w.0) {
                worst = Some((verdict, evidence));
            }
        }
        worst.map_or_else(
            || nothing(Verdict::NeverFlew, "The vehicle was never armed in this log."),
            |w| w.1,
        )
    }

    fn mode_at(&self, t: f64) -> &str {
        self.modes
            .iter()
            .rev()
            .find(|m| t >= m.1)
            .or(self.modes.first())
            .map_or("", |m| m.0.as_str())
    }
}

/// One time the vehicle was armed, to its disarming.
struct Leg<'a> {
    flight: &'a Flight,
    from: f64,
    to: f64,
    /// Until here something still belongs to it: a vehicle disarmed in the air
    /// hits the ground after it.
    until: f64,
    open: bool,
    cut: bool,
}

impl std::ops::Deref for Leg<'_> {
    type Target = Flight;

    fn deref(&self) -> &Flight {
        self.flight
    }
}

impl Leg<'_> {
    /// The last thing heard of the vehicle in this stretch.
    fn end(&self) -> f64 {
        [&self.altitude, &self.roll, &self.speed]
            .iter()
            .filter_map(|l| l.part(self.from, self.until).0.last().copied())
            .fold(self.from, f64::max)
    }

    fn height(&self, t: f64) -> Option<f64> {
        let ground = self.altitude.part(self.from, self.until).1.first()?;
        Some(self.altitude.at(t, 5.0)? - ground)
    }

    fn tilt(&self, from: f64, to: f64) -> Option<(f64, f64)> {
        [&self.roll, &self.pitch]
            .iter()
            .filter_map(|l| l.peak(from, to))
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
    }

    fn spike(&self, t: f64) -> Option<(f64, f64)> {
        self.acceleration.peak(t - 1.5, t + 1.0).filter(|p| p.1 >= SPIKE_M_S2)
    }

    /// The moment a fall or a run ended at once, and the vehicle stayed there.
    fn impact(&self) -> Option<Impact> {
        if let Some((t, force)) = self.stop_of(&self.altitude, FALL_M) {
            return Some(Impact { t, force, fell: true });
        }
        let (t, force) = self.stop_of(&self.speed, STOPPED_M_S)?;
        // a run only counts when nothing is left of the speed
        let stood = self.speed.at(t + 1.0, 3.0).is_none_or(|v| v < 1.5);
        stood.then_some(Impact { t, force, fell: false })
    }

    /// The last time `line` dropped by `least` within a second and then stood still.
    fn stop_of(&self, line: &Line, least: f64) -> Option<(f64, f64)> {
        let (times, values) = line.part(self.from, self.until);
        let mut found: Option<(f64, f64)> = None;
        let falls = std::ptr::eq(line, &self.altitude);
        let ground = values.first().copied().unwrap_or(0.0);
        for (t, v) in times.iter().zip(values) {
            if found.is_some_and(|(last, _)| t - last <= AFTER_S) {
                continue;
            }
            let by = match line.at(t - 1.0, 1.5) {
                Some(before) if before - v >= least => before - v,
                _ => continue,
            };
            let stood = |to: f64| line.part(*t, to).1.iter().all(|a| a - v <= 3.0 && v - a <= 5.0);
            let slack = (0.3 * by).max(1.0);
            let still = line.part(t + 0.1, t + 1.5).1.iter().all(|a| (a - v).abs() <= slack);
            // the estimate drifts after a real blow, so only without one it has to stay for good
            if !still || !stood(t + 3.0) || (self.spike(*t).is_none() && !stood(self.until.min(t + 60.0))) {
                continue;
            }
            let rest = line.median(t + 0.5, t + 1.5).unwrap_or(*v);
            // High up, without a blow and with the flight going on, it is the
            // height estimate that was reset and not the vehicle that fell.
            if falls && self.spike(*t).is_none() && rest - ground > 5.0 && self.until - t > 15.0 {
                continue;
            }
            let (after, heights) = line.part(*t, t + 1.0);
            let down = after.iter().zip(heights).find(|(_, a)| *a - rest <= 0.15 * by);
            found = Some((down.map_or(*t, |d| *d.0), by));
        }
        found
    }

    fn own_word(&self) -> Option<(f64, CrashSign, String)> {
        let within = |t: f64| t >= self.from && t <= self.until;
        let said = self.messages.iter().find_map(|(t, _, text)| {
            let sign = self.dialect.crash_sign(text)?;
            (within(*t) && sign != CrashSign::LostThrust).then(|| (*t, sign, text.clone()))
        });
        let flagged = self.detector.as_ref().filter(|d| within(d.0)).and_then(|(t, labels)| {
            let telling = |l: &&&str| l.contains("crash") || l.contains("loss of control") || l.contains("limit");
            let label = labels.iter().find(telling)?;
            Some((*t, CrashSign::LostControl, (*label).to_string()))
        });
        match (said, flagged) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (a, b) => a.or(b),
        }
    }

    /// When an angle left what was asked of it, before `t`: which, and how far at most.
    fn astray(&self, t: f64) -> Option<(f64, &'static str, f64)> {
        let mut first: Option<(f64, &'static str, f64)> = None;
        for (name, is, want) in [
            ("roll", &self.roll, &self.roll_setpoint),
            ("pitch", &self.pitch, &self.pitch_setpoint),
        ] {
            let off = |t: f64, v: f64| want.at(t, 1.0).map(|w| (v - w).abs());
            let from = (t - BEFORE_S).max(self.from);
            let Some(at) = is.first_held(from, t, 0.2, |t, v| off(t, v).is_some_and(|d| d > ASTRAY_DEG)) else {
                continue;
            };
            let (times, values) = is.part(at, t);
            let worst = times.iter().zip(values).filter_map(|(t, v)| off(*t, *v));
            let worst = worst.fold(0.0, f64::max);
            if first.is_none_or(|f| at < f.0) {
                first = Some((at, name, worst));
            }
        }
        first
    }

    /// The first moment it tipped over without being asked to, up to `t`.
    fn tipped(&self, t: f64) -> Option<f64> {
        [(&self.roll, &self.roll_setpoint), (&self.pitch, &self.pitch_setpoint)]
            .iter()
            .filter_map(|(is, want)| {
                is.first_held(self.from, t, 0.2, |t, v| {
                    v.abs() > TIPPED_DEG && want.at(t, 1.0).is_none_or(|w| w.abs() < TIPPED_DEG - ASTRAY_DEG)
                })
            })
            .reduce(f64::min)
    }

    /// Whether the vehicle did anything but stand there.
    fn moved(&self) -> bool {
        let up = self.altitude.part(self.from, self.to).1;
        let highest = up.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        up.first().is_some_and(|ground| highest - ground > 1.0)
            || self.speed.peak(self.from, self.to).is_some_and(|p| p.1 > 2.0)
    }

    fn evidence(&self, findings: &[Value]) -> (Verdict, Value) {
        let end = self.end();
        let own = self.own_word();
        let mut signs: Vec<String> = Vec::new();
        let (mut verdict, mut at) = (Verdict::None, None);

        if let Some(i) = self.impact() {
            let spike = self.spike(i.t);
            let t = spike.map_or(i.t, |p| p.0);
            let mut backed = 0;
            signs.push(if i.fell {
                format!("It fell {:.1} m within one second and stopped at once.", i.force)
            } else {
                format!(
                    "It lost {:.1} m/s of its speed within one second and stood still.",
                    i.force
                )
            });
            if let Some((_, a)) = spike {
                signs.push(format!("The accelerometer read {:.0} g at that moment.", a / 9.81));
                backed += 1;
            }
            if let Some((_, tilt)) = self.tilt(t - 2.0, t + 3.0).filter(|p| p.1.abs() >= 45.0) {
                signs.push(format!("It was tilted by {:.0} degrees.", tilt.abs()));
                backed += 2;
            }
            if own.as_ref().is_some_and(|o| (o.0 - t).abs() <= AFTER_S) {
                backed += 2;
            }
            if end - t < 2.0 && (self.open || self.cut) {
                signs.push("The log ends right there, with the vehicle still armed.".into());
                backed += 2;
            }
            if backed >= 2 {
                verdict = Verdict::Crash;
            } else if backed == 1 || i.force >= HARD_FALL_M {
                verdict = Verdict::HardLanding;
            } else {
                signs.clear();
            }
            at = (verdict != Verdict::None).then_some(t);
        }
        if let Some((t, sign, text)) = &own {
            // an alarm about control is not a crash: something has to have come of it
            let near = |other: f64| (other - t).abs() <= AFTER_S;
            let ended = (self.open || self.cut) && near(end);
            let hit = at.is_some_and(near)
                || self
                    .acceleration
                    .peak(*t, t + AFTER_S)
                    .is_some_and(|p| p.1 >= SPIKE_M_S2);
            let unmeasured = [&self.altitude, &self.speed, &self.roll, &self.pitch]
                .iter()
                .all(|l| l.is_empty());
            let over = self.open || self.to - t < AFTER_S;
            signs.push(if *sign == CrashSign::Crash {
                format!("The autopilot said so itself: \u{201c}{text}\u{201d}.")
            } else {
                format!("The autopilot reported at {t:.1} s: \u{201c}{text}\u{201d}.")
            });
            if *sign == CrashSign::Crash || (over && (hit || ended || unmeasured)) {
                verdict = Verdict::Crash;
                at = at.filter(|a| (a - t).abs() <= AFTER_S).or(Some(*t));
            }
        }
        // over on its side with nobody asking for it, and it never got up again
        let tipped = self.tipped(end).filter(|t| self.to - t < AFTER_S);
        if let Some(t) = tipped.filter(|_| verdict != Verdict::Crash) {
            let height = self.height(t).unwrap_or(0.0);
            signs.push(if height < 1.0 {
                "It tipped over on the ground.".into()
            } else {
                format!("It tipped over at {height:.0} m and was not flown on.")
            });
            verdict = Verdict::Crash;
            at = Some(t);
        }
        let height = self.height(end).unwrap_or(0.0);
        if verdict == Verdict::None && (self.open || self.cut) && height > FLYING_M {
            verdict = Verdict::EndsInFlight;
            at = Some(end);
            signs.push(format!(
                "The log ends at {height:.0} m above where it was armed, with the vehicle still armed."
            ));
        }
        if verdict == Verdict::None {
            let (verdict, why) = if self.moved() {
                (
                    verdict,
                    "Nothing in this log looks like a crash: no hard stop and no loss of control, and the autopilot reported none.",
                )
            } else if self.altitude.is_empty() && self.speed.is_empty() {
                (
                    Verdict::Unknown,
                    "This log holds neither height nor speed, so it cannot tell how the flight ended.",
                )
            } else {
                (
                    Verdict::NeverFlew,
                    "The vehicle was armed but did not leave the ground.",
                )
            };
            let mut out = nothing(verdict, why);
            if !signs.is_empty() {
                // what the autopilot reported is told, though nothing came of it
                let why = match verdict {
                    Verdict::None => {
                        "Nothing came of it in this log: no hard stop, and it was not left lying on its side."
                    }
                    _ => why,
                };
                signs.push(why.into());
                out["evidence"] = signs.into();
            }
            return (verdict, out);
        }
        let t = at.unwrap_or(end);
        let shown = [
            ("altitude", &self.altitude),
            ("roll", &self.roll),
            ("roll_setpoint", &self.roll_setpoint),
            ("pitch", &self.pitch),
            ("pitch_setpoint", &self.pitch_setpoint),
            ("throttle", &self.throttle),
            ("voltage", &self.voltage),
        ];
        let signals: Vec<&str> = shown.iter().filter(|s| !s.1.is_empty()).map(|s| s.0).collect();
        let evidence = json!({
            "verdict": verdict.id(),
            "t": r(t, 2),
            "sure": verdict == Verdict::Crash && signs.len() > 1,
            "mode": self.mode_at(t - 0.5),
            "evidence": signs,
            "leads": self.leads(t, verdict, findings),
            "timeline": self.timeline(t, findings),
            "before": self.table(t),
            "show": {"signals": signals, "from": r((t - 10.0).max(0.0), 1), "to": r(t + 5.0, 1)},
        });
        (verdict, evidence)
    }

    /// The numbers in the seconds up to `t`.
    fn table(&self, t: f64) -> Vec<Value> {
        let lines = [
            ("speed_m_s", &self.speed, 1),
            ("roll", &self.roll, 0),
            ("roll_setpoint", &self.roll_setpoint, 0),
            ("pitch", &self.pitch, 0),
            ("pitch_setpoint", &self.pitch_setpoint, 0),
            ("throttle_pct", &self.throttle, 0),
            ("voltage", &self.voltage, 2),
        ];
        let row = |before: &f64| {
            let now = t - before;
            let mut row = Map::new();
            row.insert("t".into(), r(now, 2));
            row.insert("height_m".into(), opt(self.height(now), 1));
            for (name, line, digits) in &lines {
                if !line.is_empty() {
                    row.insert((*name).into(), opt(line.at(now, 2.0), *digits));
                }
            }
            Value::Object(row)
        };
        [10.0, 5.0, 3.0, 2.0, 1.0, 0.5, 0.0].iter().map(row).collect()
    }

    /// What happened around the end, in order.
    fn timeline(&self, t: f64, findings: &[Value]) -> Vec<Value> {
        let within = |x: f64| x >= t - BEFORE_S && x <= t + AFTER_S;
        let mut out: Vec<(f64, &str, String)> = Vec::new();
        for (name, start, _) in self.modes.iter().filter(|m| within(m.1)) {
            out.push((*start, "mode", name.clone()));
        }
        for (at, level, text) in self.messages.iter().filter(|m| within(m.0)) {
            let telling = !matches!(level.as_str(), "info" | "debug" | "notice");
            if telling || self.dialect.crash_sign(text).is_some() {
                out.push((*at, "message", text.clone()));
            }
        }
        for f in findings.iter().filter(|f| serious(f)) {
            if let (Some(at), Some(text)) = (f["t"].as_f64().filter(|at| within(*at)), f["text"].as_str()) {
                out.push((at, "finding", text.to_string()));
            }
        }
        if let Some((at, axis, worst)) = self.astray(t) {
            let text = format!("{axis} leaves its setpoint, by up to {worst:.0} degrees");
            out.push((at, "control", text));
        }
        if let Some(at) = self.falling(t) {
            out.push((at, "fall", "the height starts to drop fast".into()));
        }
        if within(self.to) && !self.open {
            out.push((self.to, "disarm", "disarmed".into()));
        }
        out.push((t, "end", "the moment this is about".into()));
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.dedup_by(|a, b| a.1 == b.1 && a.2 == b.2);
        // the end stays when there is too much of it
        let skip = out.len().saturating_sub(MAX_TIMELINE);
        out.into_iter()
            .skip(skip)
            .map(|(at, kind, text)| json!({"t": r(at, 2), "before_s": r(t - at, 2), "kind": kind, "text": text}))
            .collect()
    }

    /// The start of the fast fall that ended at `t`.
    fn falling(&self, t: f64) -> Option<f64> {
        let (times, _) = self.altitude.part((t - BEFORE_S).max(self.from), t - 0.2);
        let mut start = None;
        for x in times.iter().rev() {
            let (Some(now), Some(before)) = (self.altitude.at(*x, 1.5), self.altitude.at(x - 0.5, 1.5)) else {
                break;
            };
            if before - now < 1.0 {
                break;
            }
            start = Some(*x - 0.5);
        }
        start
    }

    /// What may have caused it, the earliest first.
    fn leads(&self, t: f64, verdict: Verdict, findings: &[Value]) -> Vec<Value> {
        let near = |x: f64| x <= t + 0.5 && t - x <= BEFORE_S;
        let mut out: Vec<(f64, &str, String)> = Vec::new();
        for (at, _, text) in self.messages.iter().filter(|m| near(m.0)) {
            if self.dialect.crash_sign(text) == Some(CrashSign::LostThrust) {
                let text = format!("The autopilot saw a motor lose thrust: \u{201c}{text}\u{201d}.");
                out.push((*at, "thrust", text));
            }
            if let Some(e) = self.dialect.vehicle_event(text).filter(|e| e.kind != "unkill") {
                out.push((*at, "motors_stopped", format!("{}.", e.message)));
            }
        }
        let height = self.height(self.to).unwrap_or(0.0);
        if !self.open && near(self.to) && self.to < t - 0.3 && height > FLYING_M {
            let text = format!("It was disarmed at {height:.0} m, which stops the motors.");
            out.push((self.to, "motors_stopped", text));
        }
        // a pack under load sags, so the flight itself is the measure
        let usual = self.voltage.median(self.from, t - 5.0).filter(|v| *v > 1.0);
        let low = self.voltage.lowest((t - BEFORE_S).max(self.from), t);
        if let (Some(usual), Some((at, low))) = (usual, low) {
            if low < usual * 0.85 {
                let text = format!("The battery fell to {low:.1} V, from {usual:.1} V for most of the flight.");
                out.push((at, "battery", text));
            }
        }
        if let Some(at) = self
            .throttle
            .first_held((t - 15.0).max(self.from), t, 0.5, |_, v| v >= 95.0)
        {
            let text = "The throttle was at its limit: more thrust was wanted than there was.";
            out.push((at, "thrust", text.into()));
        }
        if let Some((at, axis, worst)) = self.astray(t) {
            let text = format!(
                "The {axis} angle left its setpoint, by up to {worst:.0} degrees: the vehicle no longer did what it was told."
            );
            out.push((at, "control", text));
        } else if verdict != Verdict::EndsInFlight && !self.roll_setpoint.is_empty() {
            let text = "Roll and pitch followed their setpoints to the end: the vehicle did what it was told. Look at the mode, the mission, the sticks and the height it believed it had.";
            out.push((t, "commanded", text.into()));
        }
        for f in findings.iter().filter(|f| serious(f)) {
            if let (Some(at), Some(text)) = (f["t"].as_f64().filter(|at| near(*at)), f["text"].as_str()) {
                out.push((at, "finding", format!("{text}.")));
            }
        }
        if self.cut {
            let text =
                "The file stops in the middle of a record: the flight controller lost power, before or at the impact.";
            out.push((t, "power", text.into()));
        }
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.dedup_by(|a, b| a.2 == b.2);
        out.truncate(12);
        out.into_iter()
            .map(|(at, kind, text)| {
                json!({"t": r(at, 2), "before_s": r((t - at).max(0.0), 2), "kind": kind, "text": text})
            })
            .collect()
    }
}
