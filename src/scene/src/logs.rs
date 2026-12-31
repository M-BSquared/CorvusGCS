//! The other flights beside the kit's own (`data/sortie.ulg.xz`): the same hop
//! worked over record by record, so that there is something to compare and a
//! crash to look into. `hop` is the flight as it is, `tuned` follows its
//! setpoints more closely, `loose_prop` shakes, and `crash` loses a motor on
//! the way home. None of them was flown.

use std::collections::HashMap;

pub const KINDS: [&str; 4] = ["hop", "tuned", "loose_prop", "crash"];

/// When the motor of `crash` stops and when the aircraft is on the ground, in
/// seconds of the log's own clock.
const FAILS: f64 = 97.0;
const HITS: f64 = 100.3;
const HEADER: usize = 16;
const M_PER_DEG: f64 = 111_320.0;

/// The fields of a message with their place in a record's body.
type Fields = HashMap<String, (usize, &'static str, usize)>;

fn size(kind: &str) -> Option<(usize, &'static str)> {
    Some(match kind {
        "uint64_t" => (8, "u64"),
        "double" => (8, "f64"),
        "float" => (4, "f32"),
        "uint32_t" => (4, "u32"),
        "int32_t" => (4, "i32"),
        "uint16_t" => (2, "u16"),
        "uint8_t" | "bool" => (1, "u8"),
        _ => return None,
    })
}

/// Reads `name:type field;type[3] field;`, as far as the plain types go.
fn fields(format: &str) -> (String, Fields) {
    let (name, list) = format.split_once(':').unwrap_or((format, ""));
    let (mut at, mut out) = (0, Fields::new());
    for f in list.split(';').filter(|f| !f.is_empty()) {
        let Some((kind, field)) = f.split_once(' ') else { break };
        let (kind, n) = match kind.split_once('[') {
            Some((k, n)) => (k, n.trim_end_matches(']').parse().unwrap_or(1)),
            None => (kind, 1),
        };
        let Some((bytes, what)) = size(kind) else { break };
        out.insert(field.to_string(), (at, what, n));
        at += bytes * n;
    }
    (name.to_string(), out)
}

/// One data record, read and changed by the names of its fields.
struct Record<'a> {
    fields: &'a Fields,
    body: &'a mut [u8],
}

impl Record<'_> {
    fn place(&self, name: &str, i: usize) -> Option<(usize, &'static str)> {
        let (at, kind, n) = *self.fields.get(name)?;
        let bytes = match kind {
            "u64" | "f64" => 8,
            "u16" => 2,
            "u8" => 1,
            _ => 4,
        };
        (i < n && at + bytes * (i + 1) <= self.body.len()).then_some((at + bytes * i, kind))
    }

    fn get(&self, name: &str, i: usize) -> f64 {
        let Some((at, kind)) = self.place(name, i) else {
            return 0.0;
        };
        let b = &self.body[at..];
        match kind {
            "u64" => u64::from_le_bytes(b[..8].try_into().unwrap()) as f64,
            "f64" => f64::from_le_bytes(b[..8].try_into().unwrap()),
            "f32" => f64::from(f32::from_le_bytes(b[..4].try_into().unwrap())),
            "u32" => f64::from(u32::from_le_bytes(b[..4].try_into().unwrap())),
            "i32" => f64::from(i32::from_le_bytes(b[..4].try_into().unwrap())),
            "u16" => f64::from(u16::from_le_bytes(b[..2].try_into().unwrap())),
            _ => f64::from(b[0]),
        }
    }

    fn set(&mut self, name: &str, i: usize, v: f64) {
        let Some((at, kind)) = self.place(name, i) else { return };
        let b = &mut self.body[at..];
        match kind {
            "u64" => b[..8].copy_from_slice(&(v as u64).to_le_bytes()),
            "f64" => b[..8].copy_from_slice(&v.to_le_bytes()),
            "f32" => b[..4].copy_from_slice(&(v as f32).to_le_bytes()),
            "u32" => b[..4].copy_from_slice(&(v as u32).to_le_bytes()),
            "i32" => b[..4].copy_from_slice(&(v.round() as i32).to_le_bytes()),
            "u16" => b[..2].copy_from_slice(&(v as u16).to_le_bytes()),
            _ => b[0] = v as u8,
        }
    }

    fn scale(&mut self, name: &str, i: usize, by: f64) {
        self.set(name, i, self.get(name, i) * by);
    }

    fn add(&mut self, name: &str, i: usize, by: f64) {
        self.set(name, i, self.get(name, i) + by);
    }
}

/// How far the aircraft is from where the hop had it, in metres north, east
/// and up, at `t` and `height` above the ground.
fn aside(kind: &str, t: f64, height: f64) -> (f64, f64, f64) {
    // nothing at the ends, where every flight stands on the same pad
    let away = (height / 20.0).clamp(0.0, 1.0);
    match kind {
        "tuned" => (1.6 * (t / 9.0).sin() * away, -1.2 * (t / 11.0).cos() * away, 0.0),
        "loose_prop" => (
            (5.0 + 2.2 * (t / 3.1).sin()) * away,
            (-7.0 + 2.6 * (t / 2.3).cos()) * away,
            -0.16 * height + 0.7 * (t / 1.7).sin() * away,
        ),
        _ => (0.0, 0.0, 0.0),
    }
}

/// Of a fall that began `s` seconds ago: how much of the height is gone, 0 to 1.
fn fallen(s: f64) -> f64 {
    (s / (HITS - FAILS)).clamp(0.0, 1.0).powf(1.7)
}

/// The roll and pitch of the tumbling aircraft, in radians.
fn tumble(s: f64) -> (f64, f64) {
    let s = s.clamp(0.0, HITS - FAILS);
    let settle = 1.0 - (-s * 1.6).exp();
    (
        2.5 * settle + 0.35 * (s * 5.0).sin() * settle,
        -0.8 * settle * (s * 1.9).cos(),
    )
}

fn quaternion(roll: f64, pitch: f64, yaw: f64) -> [f64; 4] {
    let ((sr, cr), (sp, cp), (sy, cy)) = ((roll / 2.0).sin_cos(), (pitch / 2.0).sin_cos(), (yaw / 2.0).sin_cos());
    [
        cr * cp * cy + sr * sp * sy,
        sr * cp * cy - cr * sp * sy,
        cr * sp * cy + sr * cp * sy,
        cr * cp * sy - sr * sp * cy,
    ]
}

/// A noise between -1 and 1 that is the same every time.
fn noise(seed: u64) -> f64 {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5DEE_CE66;
    x ^= x >> 29;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 32;
    (x % 20_001) as f64 / 10_000.0 - 1.0
}

/// Parameters flown with, where they are not the hop's.
fn parameters(kind: &str) -> &'static [(&'static str, f32)] {
    match kind {
        "tuned" => &[
            ("MC_ROLL_P", 7.5),
            ("MC_PITCH_P", 7.5),
            ("MC_ROLLRATE_P", 0.19),
            ("MC_PITCHRATE_P", 0.19),
            ("MC_ROLLRATE_D", 0.0045),
            ("MC_PITCHRATE_D", 0.0045),
            ("MPC_XY_VEL_P_ACC", 2.2),
        ],
        "loose_prop" => &[("MPC_XY_P", 0.8), ("MPC_XY_VEL_P_ACC", 1.6)],
        _ => &[],
    }
}

struct Change<'a> {
    kind: &'a str,
    /// Time and height above the ground through the flight.
    heights: &'a [(f64, f64)],
    /// The last attitude setpoint seen.
    want: [f64; 4],
    rates: [f64; 3],
    clipped: f64,
}

impl Change<'_> {
    fn height(&self, t: f64) -> f64 {
        let i = self.heights.partition_point(|h| h.0 < t).min(self.heights.len() - 1);
        self.heights[i].1.max(0.0)
    }

    fn record(&mut self, topic: &str, r: &mut Record) {
        let t = r.get("timestamp", 0) / 1e6;
        let height = self.height(t);
        let (north, east, up) = aside(self.kind, t, height);
        let since = (self.kind == "crash" && t >= FAILS).then_some(t - FAILS);
        let down = since.map_or(0.0, |s| -height * fallen(s));
        // the way it still carries on, drag taking the speed
        let up = up + down;
        let flying = height > 0.5;
        match topic {
            "vehicle_local_position" => {
                r.add("x", 0, north);
                r.add("y", 0, east);
                r.add("z", 0, -up);
                if let Some(s) = since {
                    let left = if t >= HITS { 0.0 } else { (-s * 0.7).exp() };
                    r.scale("vx", 0, left);
                    r.scale("vy", 0, left);
                    let speed = height * (fallen(s + 0.05) - fallen(s - 0.05)) / 0.1;
                    r.set("vz", 0, if t >= HITS { 0.0 } else { speed });
                }
            }
            "vehicle_global_position" => {
                let lat = r.get("lat", 0);
                r.add("lat", 0, north / M_PER_DEG);
                r.add("lon", 0, east / (M_PER_DEG * lat.to_radians().cos()));
                r.add("alt", 0, up);
            }
            "vehicle_gps_position" => {
                let lat = r.get("lat", 0) / 1e7;
                r.add("lat", 0, north / M_PER_DEG * 1e7);
                r.add("lon", 0, east / (M_PER_DEG * lat.to_radians().cos()) * 1e7);
                r.add("alt", 0, up * 1000.0);
            }
            "vehicle_air_data" => r.add("baro_alt_meter", 0, up),
            "vehicle_attitude_setpoint" => self.want = [0, 1, 2, 3].map(|i| r.get("q_d", i)),
            "vehicle_attitude" => {
                let mut q = [0, 1, 2, 3].map(|i| r.get("q", i));
                if let Some(s) = since {
                    let yaw = 2.0 * self.want[3].atan2(self.want[0]) + s * 1.4;
                    let (roll, pitch) = tumble(s);
                    q = quaternion(roll, pitch, yaw);
                } else if flying && self.kind != "hop" && self.kind != "crash" {
                    // the same side of the sphere, then nearer to or further from what was asked
                    let dot: f64 = q.iter().zip(&self.want).map(|(a, b)| a * b).sum();
                    let k = if self.kind == "tuned" { 0.55 } else { -1.1 };
                    for (a, b) in q.iter_mut().zip(self.want) {
                        *a += (b * dot.signum() - *a) * k;
                    }
                    let length = q.iter().map(|v| v * v).sum::<f64>().sqrt();
                    q = q.map(|v| v / length);
                }
                for (i, v) in q.into_iter().enumerate() {
                    r.set("q", i, v);
                }
            }
            "vehicle_rates_setpoint" => self.rates = ["roll", "pitch", "yaw"].map(|a| r.get(a, 0)),
            "vehicle_angular_velocity" => {
                for i in 0..3 {
                    let v = r.get("xyz", i);
                    r.set(
                        "xyz",
                        i,
                        match (self.kind, since) {
                            (_, Some(_)) if t >= HITS => 0.0,
                            (_, Some(s)) => {
                                [4.2, -1.8, 1.4][i] * (-s * 0.4).exp() + 0.6 * noise(t.to_bits() + i as u64)
                            }
                            ("tuned", _) => v + (self.rates[i] - v) * 0.5,
                            ("loose_prop", _) if flying => v + 0.16 * noise(t.to_bits() + i as u64),
                            _ => v,
                        },
                    );
                }
            }
            "actuator_motors" => match since {
                // the mixer asks all it can of the motor that no longer answers
                Some(_) if t < HITS + 0.2 => {
                    for (i, v) in [0.18, 0.93, 1.0, 0.12].into_iter().enumerate() {
                        r.set("control", i, v);
                    }
                }
                Some(_) => (0..4).for_each(|i| r.set("control", i, 0.0)),
                None if self.kind == "loose_prop" && flying => {
                    for i in 0..4 {
                        let more = if i == 1 { 0.07 } else { 0.01 };
                        r.add("control", i, more + 0.035 * noise(t.to_bits() + i as u64));
                    }
                }
                None => {}
            },
            "vehicle_imu_status" => {
                let (shake, clip) = match self.kind {
                    "tuned" => (0.8, 0.0),
                    "loose_prop" if flying => (9.5 + 2.0 * noise(t.to_bits()), 3.0),
                    "crash" if t >= HITS => (18.0, 40.0),
                    "crash" if since.is_some() => (4.0, 1.0),
                    _ => (1.0, 0.0),
                };
                r.scale("accel_vibration_metric", 0, shake);
                r.scale("gyro_vibration_metric", 0, shake.sqrt());
                self.clipped += clip;
                r.add("accel_clipping", 2, self.clipped.floor());
            }
            "battery_status" => {
                let by = match self.kind {
                    "tuned" => 0.94,
                    "loose_prop" => 1.17,
                    _ => 1.0,
                };
                r.scale("current_a", 0, by);
                r.scale("current_filtered_a", 0, by);
                r.scale("discharged_mah", 0, by);
                let used = (1.0 - r.get("remaining", 0)) * by;
                r.set("remaining", 0, 1.0 - used);
            }
            "estimator_status" if since.is_some() => {
                for n in ["vel_test_ratio", "pos_test_ratio", "hgt_test_ratio"] {
                    r.scale(n, 0, 4.0);
                }
            }
            // what PX4's failure detector says once the angle is lost: roll
            "vehicle_status" if since.is_some_and(|s| s > 0.7) => r.set("failure_detector_status", 0, 1.0),
            _ => {}
        }
    }
}

fn message(level: u8, t: f64, text: &str) -> Vec<u8> {
    let mut out = ((9 + text.len()) as u16).to_le_bytes().to_vec();
    out.extend([b'L', b'0' + level]);
    out.extend(((t * 1e6) as u64).to_le_bytes());
    out.extend(text.as_bytes());
    out
}

/// The flight called `kind`, as a ULog.
pub fn flight(kind: &str) -> Result<Vec<u8>, String> {
    if !KINDS.contains(&kind) {
        return Err(format!("no flight called {kind}: there are {}", KINDS.join(", ")));
    }
    let hop = crate::data::flight_log();
    if kind == "hop" {
        return Ok(hop);
    }
    let mut formats: HashMap<String, Fields> = HashMap::new();
    let mut topics: HashMap<u16, String> = HashMap::new();
    let mut heights = Vec::new();
    let mut spans = Vec::new();
    let mut at = HEADER;
    while let Some(head) = hop.get(at..at + 3) {
        let n = usize::from(u16::from_le_bytes([head[0], head[1]]));
        let Some(body) = hop.get(at + 3..at + 3 + n) else { break };
        match head[2] {
            b'F' => {
                let (name, f) = fields(&String::from_utf8_lossy(body));
                formats.insert(name, f);
            }
            b'A' => {
                topics.insert(
                    u16::from_le_bytes([body[1], body[2]]),
                    String::from_utf8_lossy(&body[3..]).into(),
                );
            }
            b'D' if topics
                .get(&u16::from_le_bytes([body[0], body[1]]))
                .is_some_and(|t| t == "vehicle_local_position") =>
            {
                let mut copy = body[2..].to_vec();
                let r = Record {
                    fields: &formats["vehicle_local_position"],
                    body: &mut copy,
                };
                heights.push((r.get("timestamp", 0) / 1e6, -r.get("z", 0)));
            }
            _ => {}
        }
        spans.push((at, head[2], n));
        at += 3 + n;
    }
    if heights.is_empty() {
        return Err("the kit's flight has no height".into());
    }
    let mut change = Change {
        kind,
        heights: &heights,
        want: [1.0, 0.0, 0.0, 0.0],
        rates: [0.0; 3],
        clipped: 0.0,
    };
    let mut said = vec![
        (FAILS + 0.4, 2, "Motor failure detected: motor 3"),
        (FAILS + 0.9, 2, "Attitude failure (roll)"),
        (FAILS + 1.0, 2, "Critical failure detected: flight termination"),
    ];
    if kind != "crash" {
        said.clear();
    }
    let mut out = hop[..HEADER].to_vec();
    for (at, what, n) in spans {
        let mut whole = hop[at..at + 3 + n].to_vec();
        let mut now = None;
        match what {
            b'D' => {
                let topic = &topics[&u16::from_le_bytes([whole[3], whole[4]])];
                let mut r = Record {
                    fields: &formats[topic],
                    body: &mut whole[5..],
                };
                now = Some(r.get("timestamp", 0) / 1e6);
                change.record(topic, &mut r);
            }
            b'L' => now = Some(u64::from_le_bytes(whole[4..12].try_into().unwrap()) as f64 / 1e6),
            b'P' => {
                let length = usize::from(whole[3]);
                let name = String::from_utf8_lossy(&whole[4..4 + length]).into_owned();
                let own = parameters(kind).iter().find(|p| name.ends_with(&format!(" {}", p.0)));
                if let Some((_, v)) = own {
                    whole[4 + length..8 + length].copy_from_slice(&v.to_le_bytes());
                }
            }
            _ => {}
        }
        if let Some(t) = now {
            // the log stops with the aircraft
            if kind == "crash" && t > HITS + 1.3 {
                break;
            }
            while said.first().is_some_and(|s| s.0 <= t) {
                let (at, level, text) = said.remove(0);
                out.extend(message(level, at, text));
            }
        }
        out.extend(whole);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_flight_is_a_log_and_no_two_are_alike() {
        let all: Vec<Vec<u8>> = KINDS.iter().map(|k| flight(k).unwrap()).collect();
        for (i, a) in all.iter().enumerate() {
            assert_eq!(&a[..4], b"ULog");
            assert!(all[..i].iter().all(|b| a != b), "{}", KINDS[i]);
        }
        assert_eq!(all[0].len(), all[1].len(), "only values change");
        assert!(all[3].len() < all[0].len(), "the crash ends early");
        assert!(flight("nope").is_err());
        assert_eq!(flight("crash").unwrap(), all[3], "made the same every time");
    }

    #[test]
    fn a_format_is_read_with_its_places() {
        let (name, f) = fields("a:uint64_t timestamp;float[3] v;bool ok;other x;float z;");
        assert_eq!(name, "a");
        assert_eq!((f["v"], f["ok"]), ((8, "f32", 3), (20, "u8", 1)));
        assert!(!f.contains_key("z"), "what follows an unknown type has no known place");
    }
}
