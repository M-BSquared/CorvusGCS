//! The flown track as a function of time: a path, a speed, and a model that
//! says where the aircraft is, how it lies in the air and how far its battery
//! is down. Paths are made around a home point in a flat local frame, good to
//! centimetres over a field. It is no flight dynamics: the attitude follows
//! from the path.

use std::f64::consts::PI;

use serde_json::Value;

const G: f64 = 9.80665;
/// Where the pictures' hop across the field begins and ends, `(lat, lon)`.
pub const HOP_START: (f64, f64) = (48.075718, 11.642051);
pub const HOP_END: (f64, f64) = (48.076507, 11.644507);
/// How far the hop sags right of the straight line, as a share of its length.
const HOP_SAG: f64 = 0.084;

/// Metres per degree of latitude and of longitude.
fn metres(lat: f64) -> (f64, f64) {
    let r = lat.to_radians();
    (
        111132.92 - 559.82 * (2.0 * r).cos() + 1.175 * (4.0 * r).cos(),
        111412.84 * r.cos() - 93.5 * (3.0 * r).cos(),
    )
}

/// `home` moved `north` and `east` metres.
pub fn offset(home: (f64, f64), north: f64, east: f64) -> (f64, f64) {
    let (mn, me) = metres(home.0);
    (home.0 + north / mn, home.1 + east / me)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub lat: f64,
    pub lon: f64,
    pub alt: f64,
}

#[derive(Debug, Clone)]
pub struct Path {
    pub parked: bool,
    pub points: Vec<Point>,
    pub speed: f64,
    pub looped: bool,
    /// Speeds spread evenly along the path, eased from one to the next, in
    /// place of `speed` (`path_options.speeds`): a track to colour by speed.
    pub speeds: Vec<f64>,
    /// At the end of a path flown once: down to the ground and disarmed
    /// (`path_options.land`), so the flight is over.
    pub lands: bool,
}

/// Metres a second the aircraft comes down at to land.
const DESCENT: f64 = 1.5;
/// Seconds it holds over the end before it comes down.
const HOLD: f64 = 2.0;

fn ring(home: (f64, f64), n: usize, alt: f64, at: impl Fn(f64) -> (f64, f64)) -> Vec<Point> {
    (0..n)
        .map(|i| {
            let (north, east) = at(2.0 * PI * i as f64 / n as f64);
            let (lat, lon) = offset(home, north, east);
            Point { lat, lon, alt }
        })
        .collect()
}

/// The path `kind` around `home`; `opts` are its numbers by name.
pub fn path(kind: &str, home: (f64, f64), opts: &Value) -> Result<Path, String> {
    let n = |k: &str, d: f64| opts[k].as_f64().unwrap_or(d);
    let end = opts["end"]
        .as_array()
        .and_then(|a| Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?)));
    let end = end.unwrap_or(HOP_END);
    let (mn, me) = metres(home.0);
    let (dn, de) = ((end.0 - home.0) * mn, (end.1 - home.1) * me);
    let length = dn.hypot(de).max(1e-9);
    let made = |points, speed, looped| Path {
        parked: kind == "parked",
        points,
        speed,
        looped,
        speeds: Vec::new(),
        lands: false,
    };
    let mut p = match kind {
        "parked" => made(ring(home, 6, 0.0, |a| (0.02 * a.sin(), 0.02 * a.cos())), 0.002, true),
        "hover" => {
            let drift = n("drift", 3.0);
            made(
                ring(home, 12, n("alt", 30.0), |a| (drift * a.sin(), drift * a.cos())),
                1.2,
                true,
            )
        }
        "orbit" => {
            let r = n("radius", 120.0);
            made(
                ring(home, 48, n("alt", 60.0), |a| (r * a.cos(), -r * a.sin())),
                9.0,
                true,
            )
        }
        "figure_eight" => {
            let size = n("size", 150.0);
            let at = |t: f64| {
                let d = 1.0 + t.sin() * t.sin();
                (size * t.cos() / d, size * t.sin() * t.cos() / d)
            };
            made(ring(home, 720, n("alt", 50.0), at), 10.0, true)
        }
        "survey" => {
            let (w, h, alt) = (n("width", 300.0), n("height", 200.0), n("alt", 80.0));
            let legs = ((h / n("spacing", 45.0)) as usize + 1).max(2);
            let rot = n("heading", 0.0).to_radians();
            let mut points = Vec::new();
            for i in 0..legs {
                let y = -h / 2.0 + i as f64 * (h / (legs - 1) as f64);
                let xs = if i % 2 == 0 {
                    [-w / 2.0, w / 2.0]
                } else {
                    [w / 2.0, -w / 2.0]
                };
                for x in xs {
                    let (lat, lon) = offset(home, x * rot.sin() + y * rot.cos(), x * rot.cos() - y * rot.sin());
                    points.push(Point { lat, lon, alt });
                }
            }
            made(points, 12.0, true)
        }
        // From home to the end along a gentle curve, flown once and held there.
        "swoop" => {
            let bulge = opts["bulge"].as_f64().unwrap_or(-HOP_SAG * length);
            let (cn, ce) = (
                dn / 2.0 + 2.0 * bulge * de / length,
                de / 2.0 - 2.0 * bulge * dn / length,
            );
            let count = n("points", 24.0).max(2.0) as usize;
            let points = (0..=count)
                .map(|i| {
                    let u = i as f64 / count as f64;
                    let (lat, lon) = offset(
                        home,
                        2.0 * (1.0 - u) * u * cn + u * u * dn,
                        2.0 * (1.0 - u) * u * ce + u * u * de,
                    );
                    Point {
                        lat,
                        lon,
                        alt: n("alt", 40.0),
                    }
                })
                .collect();
            made(points, n("speed", 6.0), false)
        }
        // A rover's snaking lines from home to the end, at no height.
        "slalom" => {
            let amplitude = n("amplitude", 6.0);
            let waves = (length / n("wavelength", 26.0)).round().max(1.0);
            let count = waves as usize * 24;
            let (an, ae) = (dn / length, de / length);
            let points = (0..=count)
                .map(|i| {
                    let u = i as f64 / count as f64;
                    let side = amplitude * (2.0 * PI * waves * u).sin();
                    let (lat, lon) = offset(home, u * dn + side * ae, u * de - side * an);
                    Point { lat, lon, alt: 0.0 }
                })
                .collect();
            made(points, n("speed", 2.5), false)
        }
        other => return Err(format!("no path called {other}")),
    };
    if p.parked {
        return Ok(p);
    }
    if opts["once"].as_bool() == Some(true) && p.looped {
        // A round flown once begins where it passes closest to home, so the
        // aircraft does not jump there after its climb.
        let (mn, me) = metres(home.0);
        let from_home = |q: &Point| ((q.lat - home.0) * mn).hypot((q.lon - home.1) * me);
        let nearest = p
            .points
            .iter()
            .enumerate()
            .min_by(|a, b| from_home(a.1).total_cmp(&from_home(b.1)))
            .map_or(0, |(i, _)| i);
        p.points.rotate_left(nearest);
        p.looped = false;
    }
    if let Some(v) = opts["speeds"].as_array() {
        p.speeds = v.iter().filter_map(Value::as_f64).collect();
        if p.speeds.is_empty() || p.speeds.iter().any(|s| !s.is_finite() || *s < 0.1) {
            return Err("path_options.speeds: speeds of 0.1 m/s or more".into());
        }
    }
    p.lands = opts["land"].as_bool() == Some(true) && !p.looped;
    Ok(p)
}

/// One instant of a flight.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    pub alt_agl: f64,
    /// Degrees.
    pub heading: f64,
    pub ground_speed: f64,
    pub climb: f64,
    /// Radians.
    pub roll: f64,
    pub pitch: f64,
    pub vx: f64,
    pub vy: f64,
    pub landed: bool,
    pub takeoff: bool,
    /// Back on the ground at the end of the flight, to be disarmed.
    pub touched_down: bool,
}

/// `path` flown from `home`.
#[derive(Debug, Clone)]
pub struct Model {
    pub path: Path,
    pub home: (f64, f64),
    /// Seconds spent climbing before the path begins.
    pub takeoff: f64,
    legs: Vec<(Point, Point, f64)>,
    length: f64,
    /// With `speeds`: the seconds to each whole metre along the path.
    clock: Vec<f64>,
}

/// Metres a step of the clock is.
const STEP: f64 = 1.0;

fn ease(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

fn turn(a: f64, b: f64) -> f64 {
    (a - b + 180.0).rem_euclid(360.0) - 180.0
}

impl Model {
    pub fn new(path: Path, home: (f64, f64), takeoff: f64) -> Model {
        let mut points = path.points.clone();
        if path.looped {
            points.push(points[0]);
        }
        let (mn, me) = metres(home.0);
        let legs: Vec<_> = points
            .windows(2)
            .map(|w| {
                let d = ((w[1].lat - w[0].lat) * mn).hypot((w[1].lon - w[0].lon) * me);
                (w[0], w[1], d)
            })
            .collect();
        let length: f64 = legs.iter().map(|l| l.2).sum();
        let mut m = Model {
            path,
            home,
            takeoff,
            legs,
            length,
            clock: Vec::new(),
        };
        if !m.path.speeds.is_empty() {
            let steps = (length / STEP).ceil().max(1.0) as usize;
            let mut t = 0.0;
            m.clock.push(t);
            for i in 0..steps {
                t += STEP / m.speed_at((i as f64 + 0.5) * STEP);
                m.clock.push(t);
            }
        }
        m
    }

    /// The speed `dist` metres along the path.
    fn speed_at(&self, dist: f64) -> f64 {
        let s = &self.path.speeds;
        match s.len() {
            0 => self.path.speed,
            1 => s[0],
            n => {
                let u = (dist.rem_euclid(self.length.max(1e-9)) / self.length.max(1e-9)) * (n - 1) as f64;
                let i = (u.floor() as usize).min(n - 2);
                s[i] + (s[i + 1] - s[i]) * ease(u - i as f64)
            }
        }
    }

    /// Seconds one pass along the path takes.
    fn pass_time(&self) -> f64 {
        match self.clock.last() {
            Some(t) => *t,
            None => self.length / self.path.speed.max(1e-9),
        }
    }

    /// Metres along the path `t` seconds after it began, laps included.
    fn flown(&self, t: f64) -> f64 {
        if self.clock.len() < 2 {
            return t * self.path.speed;
        }
        let lap = self.pass_time().max(1e-9);
        let laps = (t / lap).floor().max(0.0);
        let rest = t - laps * lap;
        let i = self
            .clock
            .partition_point(|c| *c <= rest)
            .clamp(1, self.clock.len() - 1);
        let (a, b) = (self.clock[i - 1], self.clock[i]);
        let k = if b > a {
            ((rest - a) / (b - a)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        laps * self.length + ((i - 1) as f64 + k) * STEP
    }

    fn bearing(&self, a: (f64, f64), b: (f64, f64)) -> f64 {
        let (mn, me) = metres(self.home.0);
        ((b.1 - a.1) * me)
            .atan2((b.0 - a.0) * mn)
            .to_degrees()
            .rem_euclid(360.0)
    }

    fn leg(&self, dist: f64) -> (Point, Point, f64) {
        let mut left = dist.rem_euclid(self.length.max(1e-6));
        for (a, b, l) in &self.legs {
            if left <= *l || *l <= 0.0 {
                return (*a, *b, if *l > 0.0 { left / l } else { 0.0 });
            }
            left -= l;
        }
        let (a, b, _) = self.legs[self.legs.len() - 1];
        (a, b, 1.0)
    }

    fn at(&self, dist: f64) -> (f64, f64, f64) {
        let dist = if self.path.looped {
            dist
        } else {
            dist.clamp(0.0, self.length * (1.0 - 1e-9))
        };
        let (a, b, k) = self.leg(dist);
        (
            a.lat + (b.lat - a.lat) * k,
            a.lon + (b.lon - a.lon) * k,
            a.alt + (b.alt - a.alt) * k,
        )
    }

    /// The heading at `dist`, from a chord across it: a leg's own bearing steps at every corner.
    fn tangent(&self, dist: f64) -> f64 {
        let (a, b) = (self.at(dist - 1.5), self.at(dist + 1.5));
        if (a.0 - b.0).abs() + (a.1 - b.1).abs() < 1e-12 {
            let (a, b, _) = self.leg(dist);
            return self.bearing((a.lat, a.lon), (b.lat, b.lon));
        }
        self.bearing((a.0, a.1), (b.0, b.1))
    }

    /// The aircraft `t` seconds into the flight.
    pub fn sample(&self, t: f64) -> Fix {
        let first = self.path.points[0];
        if t < self.takeoff {
            let k = (t / self.takeoff.max(0.1)).max(0.0);
            let second = self.path.points[1];
            return Fix {
                lat: self.home.0,
                lon: self.home.1,
                alt_agl: first.alt * ease(k),
                heading: self.bearing((first.lat, first.lon), (second.lat, second.lon)),
                ground_speed: 0.4 * k,
                climb: first.alt / self.takeoff * (1.0 - (2.0 * k - 1.0).abs()) * 1.5,
                pitch: (-1.5_f64).to_radians(),
                landed: t <= 0.5,
                takeoff: t > 0.5,
                ..Fix::default()
            };
        }
        if self.path.parked {
            return Fix {
                lat: first.lat,
                lon: first.lon,
                heading: 62.0,
                roll: 0.004,
                pitch: -0.006,
                landed: true,
                ..Fix::default()
            };
        }
        let mut flown = self.flown(t - self.takeoff);
        let arrived = !self.path.looped && flown >= self.length;
        if arrived {
            flown = self.length * (1.0 - 1e-9);
        }
        let speed = if arrived { 0.0 } else { self.speed_at(flown) };
        let (lat, lon, alt) = self.at(flown);
        if arrived && self.path.lands {
            let down = (t - self.takeoff - self.pass_time() - HOLD).max(0.0) * DESCENT;
            let height = (alt - down).max(0.0);
            return Fix {
                lat,
                lon,
                alt_agl: height,
                heading: self.tangent(flown),
                climb: if down > 0.0 && height > 0.0 { -DESCENT } else { 0.0 },
                pitch: (-1.5_f64).to_radians(),
                landed: height <= 0.0,
                touched_down: height <= 0.0,
                ..Fix::default()
            };
        }
        let heading = self.tangent(flown);
        let rate = turn(self.tangent(flown + speed * 0.5), self.tangent(flown - speed * 0.5));
        let r = heading.to_radians();
        Fix {
            lat,
            lon,
            alt_agl: alt,
            heading,
            ground_speed: speed,
            roll: (rate.to_radians() * speed / G).atan().clamp(-0.6, 0.6),
            pitch: -(2.0 + speed * 0.6).to_radians(),
            vx: speed * r.cos(),
            vy: speed * r.sin(),
            ..Fix::default()
        }
    }

    /// Volts, amperes and percent left after `t` seconds, of a 6S 16 Ah pack.
    pub fn battery(&self, t: f64) -> (f64, f64, i64) {
        let t = t.max(0.0);
        let (drawn, amps) = if self.path.parked {
            (0.9 * t / 3600.0, 0.9)
        } else {
            (38.0 * t / 3600.0, 38.0 * if t < self.takeoff { 0.35 } else { 1.0 })
        };
        let used = (drawn / 16.0).min(1.0);
        let cell = 4.15 - 0.55 * used - 0.25 * used.powi(6);
        (cell * 6.0, amps, ((1.0 - used) * 100.0).round() as i64)
    }

    /// West, south, east and north of the path and its home.
    pub fn bounds(&self) -> [f64; 4] {
        let lats = self.path.points.iter().map(|p| p.lat).chain([self.home.0]);
        let lons = self.path.points.iter().map(|p| p.lon).chain([self.home.1]);
        [
            lons.clone().fold(f64::MAX, f64::min),
            lats.clone().fold(f64::MAX, f64::min),
            lons.fold(f64::MIN, f64::max),
            lats.fold(f64::MIN, f64::max),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn speed_track() -> Model {
        let opts = json!({"size": 90.0, "alt": 40.0, "once": true, "land": true,
            "speeds": [2.0, 5.0, 12.0, 18.0, 18.0, 9.0, 3.0, 1.5, 4.0, 14.0, 20.0, 11.0, 4.0, 2.0]});
        Model::new(path("figure_eight", HOP_START, &opts).unwrap(), HOP_START, 8.0)
    }

    #[test]
    fn a_speed_profile_speeds_up_and_slows_down_along_the_path() {
        let m = speed_track();
        let mut last = 0.0;
        let (mut slowest, mut fastest) = (f64::MAX, 0.0_f64);
        for i in 0..2000 {
            let t = m.takeoff + f64::from(i) * m.pass_time() / 2000.0;
            let f = m.sample(t);
            let flown = m.flown(t - m.takeoff);
            assert!(flown + 1e-9 >= last, "never back: {flown} after {last}");
            last = flown;
            slowest = slowest.min(f.ground_speed);
            fastest = fastest.max(f.ground_speed);
        }
        assert!(slowest < 2.5 && fastest > 19.0, "{slowest} to {fastest}");
        // Slow stretches take longer: the mean over time is below the mean of
        // the speeds named.
        let mean = m.length / m.pass_time();
        assert!((4.0..9.0).contains(&mean), "{mean} m/s on average");
    }

    #[test]
    fn a_path_flown_once_lands_at_its_end_and_is_over_before_its_picture() {
        let m = speed_track();
        let first = m.path.points[0];
        let (mn, me) = metres(HOP_START.0);
        let off = ((first.lat - HOP_START.0) * mn).hypot((first.lon - HOP_START.1) * me);
        assert!(off < 2.0, "it sets off from home, not {off} m away");
        let end = m.takeoff + m.pass_time();
        assert!(!m.sample(end - 1.0).landed);
        let coming_down = m.sample(end + HOLD + 5.0);
        assert!(coming_down.climb < 0.0 && coming_down.alt_agl < 40.0 && coming_down.alt_agl > 0.0);
        let down = end + HOLD + 40.0 / DESCENT + 0.5;
        let f = m.sample(down);
        assert!(f.landed && f.touched_down && f.alt_agl == 0.0 && f.ground_speed == 0.0);
        let settle = crate::scene::all()
            .unwrap()
            .into_iter()
            .find(|s| s.id() == "speed_track")
            .map(|s| s.number("settle"))
            .unwrap();
        assert!(down + 5.0 < settle, "landed at {down} s, the picture at {settle} s");
    }

    #[test]
    fn a_looped_path_never_lands_and_bad_speeds_are_refused() {
        let looped = Model::new(
            path("orbit", HOP_START, &json!({"land": true, "speeds": [5.0, 15.0]})).unwrap(),
            HOP_START,
            8.0,
        );
        assert!(!looped.path.lands);
        assert!(!looped.sample(10_000.0).touched_down);
        assert!(looped.sample(10_000.0).ground_speed >= 5.0);
        assert!(path("swoop", HOP_START, &json!({"speeds": [3.0, 0.0]})).is_err());
        assert!(path("swoop", HOP_START, &json!({"speeds": []})).is_err());
    }

    #[test]
    fn the_hop_lifts_off_flies_its_curve_once_and_holds_at_its_end() {
        let m = Model::new(path("swoop", HOP_START, &json!({})).unwrap(), HOP_START, 8.0);
        assert!(m.sample(0.0).landed && m.sample(4.0).takeoff);
        assert!((m.sample(4.0).alt_agl - 20.0).abs() < 0.1);
        let mid = m.sample(20.0);
        assert!(mid.ground_speed > 5.9 && mid.alt_agl == 40.0);
        let end = m.sample(300.0);
        assert_eq!(end.ground_speed, 0.0);
        assert!((end.lat - HOP_END.0).abs() < 1e-5 && (end.lon - HOP_END.1).abs() < 1e-5);
        assert!(
            (40.0..52.0).contains(&end.heading),
            "it arrives pointing north east: {}",
            end.heading
        );
        let (v, _, left) = m.battery(60.0);
        assert!((24.0..25.0).contains(&v) && left == 96, "{v} {left}");
    }

    #[test]
    fn every_path_is_made_and_flown() {
        for kind in ["parked", "hover", "orbit", "figure_eight", "survey", "swoop", "slalom"] {
            let m = Model::new(path(kind, HOP_START, &json!({})).unwrap(), HOP_START, 1.0);
            for t in 0..200 {
                let f = m.sample(f64::from(t));
                assert!(
                    f.lat.is_finite() && f.lon.is_finite() && f.heading.is_finite() && f.roll.abs() <= 0.6,
                    "{kind}"
                );
            }
        }
        assert!(path("loop", HOP_START, &json!({})).is_err());
    }
}
