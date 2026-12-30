//! The flight view: the 3D map seen from the aircraft (cockpit) or from just
//! behind and above it (chase), the picture following it as it flies.
//!
//! The camera keeps the horizon level and turns with the heading only, so
//! the picture stays calm in wind. Telemetry comes at a few to fifty hertz;
//! `Smoother` carries the aircraft forward between reports and eases into
//! each new one, so the view moves every frame. A drag looks around and lets
//! go back to the direction of flight; the wheel sets the chase distance.
//!
//! The same view flies a planned mission before it is uploaded: `Preview`
//! turns the plan into a timed path and a pose at any moment of it.

use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};
use serde_json::Value;

use crate::data::units::Units;
use crate::map3d::camera::{mercator, Camera, Fly, V3};
use crate::map3d::gpu::{MeshData, FLOATS};
use crate::ui::style::{self, Weight};

/// The sight distances offered, in metres; the second is the default.
pub const SIGHTS: [f64; 5] = [1000.0, 2000.0, 3000.0, 5000.0, 8000.0];
pub const DEFAULT_SIGHT: f64 = 3000.0;
/// The obstacle warning distances offered, in metres.
pub const WARNINGS: [f64; 7] = [5.0, 10.0, 15.0, 20.0, 30.0, 50.0, 100.0];
pub const DEFAULT_WARNING: f64 = 10.0;
/// Metres between the chase camera and the aircraft, by default and at most.
pub const CHASE_DEFAULT: f64 = 12.0;
const CHASE_MIN: f64 = 3.0;
const CHASE_MAX: f64 = 150.0;
/// How far ahead the cockpit camera looks, which sets its centre.
const COCKPIT_LOOK: f64 = 60.0;
/// The cockpit looks this far below the horizon, so the ground ahead is in
/// the picture; the chase camera sits this far above the aircraft.
const COCKPIT_TILT: f64 = -8.0;
const CHASE_RISE: f64 = 16.0;
/// Seconds the look around takes to come back to the direction of flight.
const LOOK_BACK_S: f64 = 0.4;
/// Seconds the shown aircraft takes to settle on a report.
const EASE_S: f64 = 0.12;
/// A report older than this is not carried forward any more.
const CARRY_S: f64 = 0.5;
/// A jump farther than this is taken at once rather than flown to.
const SNAP_M: f64 = 150.0;
/// Metres per degree of latitude.
const M_PER_DEG: f64 = 111_320.0;
/// The direction the model is lit from (as the ground's hillshade).
const LIGHT: [f64; 3] = [-0.2989, 0.6409, std::f64::consts::FRAC_1_SQRT_2];

/// Where the 3D view's camera is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Above the map, as the 3D map has always been.
    #[default]
    Map,
    /// In the aircraft, looking where it heads.
    Cockpit,
    /// Behind and above the aircraft, which is in the picture.
    Chase,
}

impl Mode {
    pub fn flies(self) -> bool {
        self != Mode::Map
    }
}

/// The kind of aircraft, for its model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Craft {
    #[default]
    Multirotor,
    FixedWing,
    Vtol,
    Ground,
}

impl Craft {
    /// The model for a `vehicle_type` of the state (`QUADROTOR`, `FIXED_WING`).
    pub fn of_vehicle(vehicle_type: &str) -> Craft {
        use crate::mission::plan::Aircraft;
        Craft::of_aircraft(Aircraft::of_vehicle(vehicle_type))
    }

    pub fn of_aircraft(a: Option<crate::mission::plan::Aircraft>) -> Craft {
        use crate::mission::plan::Aircraft;
        match a {
            Some(Aircraft::FixedWing) => Craft::FixedWing,
            Some(Aircraft::Vtol) => Craft::Vtol,
            Some(Aircraft::Rover) => Craft::Ground,
            _ => Craft::Multirotor,
        }
    }
}

/// Where the aircraft is and how it lies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub lng: f64,
    pub lat: f64,
    /// Metres above sea level.
    pub amsl: f64,
    /// Degrees clockwise from north.
    pub heading: f64,
    /// Degrees, right wing down and nose up positive.
    pub roll: f64,
    pub pitch: f64,
    /// Metres per second over the ground, and up.
    pub groundspeed: f64,
    pub climb: f64,
    pub in_air: bool,
    pub craft: Craft,
}

fn num(state: &Value, key: &str) -> f64 {
    state
        .get(key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

impl Pose {
    /// The flown aircraft from the state, when it is connected and has a fix.
    pub fn from_state(state: &Value) -> Option<Pose> {
        if state.get("connected") != Some(&Value::Bool(true)) {
            return None;
        }
        let p = state.get("position")?.as_array()?;
        let (lng, lat) = (p.first()?.as_f64()?, p.get(1)?.as_f64()?);
        if !(lng.is_finite() && lat.is_finite()) || (lng == 0.0 && lat == 0.0) || lat.abs() > 85.0 {
            return None;
        }
        let armed = state.get("armed") == Some(&Value::Bool(true));
        let landed = state.get("landed_state").and_then(Value::as_i64).unwrap_or(0);
        Some(Pose {
            lng,
            lat,
            amsl: num(state, "altitude_amsl"),
            heading: num(state, "heading").rem_euclid(360.0),
            roll: num(state, "roll").clamp(-180.0, 180.0),
            pitch: num(state, "pitch").clamp(-90.0, 90.0),
            groundspeed: num(state, "groundspeed").max(0.0),
            climb: num(state, "vspeed"),
            in_air: armed && landed != 1,
            craft: Craft::of_vehicle(state.get("vehicle_type").and_then(Value::as_str).unwrap_or("")),
        })
    }

    /// Metres east, north and up of `other` from this pose.
    fn offset_to(&self, other: &Pose) -> V3 {
        [
            (other.lng - self.lng) * M_PER_DEG * self.lat.to_radians().cos(),
            (other.lat - self.lat) * M_PER_DEG,
            other.amsl - self.amsl,
        ]
    }

    /// This pose moved by `d` metres east, north and up.
    fn moved(&self, d: V3) -> Pose {
        let k = self.lat.to_radians().cos().max(1e-6);
        Pose {
            lng: self.lng + d[0] / (M_PER_DEG * k),
            lat: self.lat + d[1] / M_PER_DEG,
            amsl: self.amsl + d[2],
            ..*self
        }
    }
}

/// A longitude and latitude `east` and `north` metres from `(lng, lat)`.
pub fn shifted(lng: f64, lat: f64, east: f64, north: f64) -> (f64, f64) {
    let k = lat.to_radians().cos().max(1e-6);
    (lng + east / (M_PER_DEG * k), lat + north / M_PER_DEG)
}

/// The angle from `a` to `b` the short way round, in degrees.
fn turn_to(a: f64, b: f64) -> f64 {
    let d = (b - a).rem_euclid(360.0);
    if d > 180.0 {
        d - 360.0
    } else {
        d
    }
}

/// Carries the aircraft forward between reports and eases into each one.
#[derive(Debug, Default, Clone)]
pub struct Smoother {
    /// The last report and when it came.
    raw: Option<(Pose, f64)>,
    /// Metres per second east, north and up, from the last two reports.
    vel: V3,
    shown: Option<(Pose, f64)>,
}

impl Smoother {
    pub fn reset(&mut self) {
        *self = Smoother::default();
    }

    /// The velocity from the reports, metres per second east, north, up.
    pub fn velocity(&self) -> V3 {
        self.vel
    }

    /// The pose to show at `now` (seconds) with `raw` the latest report.
    pub fn feed(&mut self, raw: Pose, now: f64) -> Pose {
        match self.raw {
            Some((last, _)) if last.lng == raw.lng && last.lat == raw.lat && last.amsl == raw.amsl => {
                // The same report again: only what is not its place may change.
                self.raw = self.raw.map(|(_, t)| (raw, t));
            }
            Some((last, t)) => {
                let dt = now - t;
                if dt > 0.01 && dt < 2.0 {
                    let d = last.offset_to(&raw);
                    for (v, d) in self.vel.iter_mut().zip(d) {
                        *v += (d / dt - *v) * 0.5;
                    }
                } else {
                    self.vel = [0.0; 3];
                }
                self.raw = Some((raw, now));
            }
            None => {
                self.vel = [0.0; 3];
                self.raw = Some((raw, now));
            }
        }
        let (base, t) = self.raw.unwrap_or((raw, now));
        let age = now - t;
        let carry = if age > 2.0 * CARRY_S {
            0.0
        } else {
            age.clamp(0.0, CARRY_S)
        };
        let target = base.moved([self.vel[0] * carry, self.vel[1] * carry, self.vel[2] * carry]);
        let shown = match self.shown {
            Some((s, at)) if s.offset_to(&target).iter().map(|v| v * v).sum::<f64>().sqrt() < SNAP_M => {
                let dt = (now - at).clamp(0.0, 0.1);
                let k = 1.0 - (-dt / EASE_S).exp();
                let d = s.offset_to(&target);
                let moved = s.moved([d[0] * k, d[1] * k, d[2] * k]);
                Pose {
                    heading: (s.heading + turn_to(s.heading, target.heading) * k).rem_euclid(360.0),
                    roll: s.roll + (target.roll - s.roll) * k,
                    pitch: s.pitch + (target.pitch - s.pitch) * k,
                    ..Pose {
                        lng: moved.lng,
                        lat: moved.lat,
                        amsl: moved.amsl,
                        ..target
                    }
                }
            }
            _ => target,
        };
        self.shown = Some((shown, now));
        shown
    }

    /// Whether the shown pose is still on its way to the report.
    pub fn moving(&self) -> bool {
        match (self.shown, self.raw) {
            (Some((s, _)), Some((r, _))) => {
                s.offset_to(&r).iter().any(|v| v.abs() > 0.01)
                    || turn_to(s.heading, r.heading).abs() > 0.05
                    || self.vel.iter().any(|v| v.abs() > 0.01)
            }
            _ => false,
        }
    }
}

/// The flight view's state: where the camera sits, how far it sees, what
/// it warns about, and how far the operator has looked away.
#[derive(Debug, Clone)]
pub struct Flight {
    pub mode: Mode,
    /// Metres between the chase camera and the aircraft.
    pub chase: f64,
    /// Metres of ground drawn ahead.
    pub sight: f64,
    /// Whether an obstacle ahead is warned of at all; off until asked for.
    pub warn_on: bool,
    /// Metres to an obstacle ahead that bring up the warning.
    pub warn: f64,
    /// Degrees the operator looks right and up of the direction of flight.
    look: [f64; 2],
    held: bool,
    smoother: Smoother,
    /// The pose the camera was last placed by.
    pub pose: Option<Pose>,
}

impl Default for Flight {
    fn default() -> Self {
        Flight {
            mode: Mode::Map,
            chase: CHASE_DEFAULT,
            sight: DEFAULT_SIGHT,
            warn_on: false,
            warn: DEFAULT_WARNING,
            look: [0.0; 2],
            held: false,
            smoother: Smoother::default(),
            pose: None,
        }
    }
}

impl Flight {
    pub fn flies(&self) -> bool {
        self.mode.flies()
    }

    /// Switches the camera; the look around is dropped.
    pub fn set_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            self.look = [0.0; 2];
            if !mode.flies() {
                self.smoother.reset();
                self.pose = None;
            }
        }
        self.mode = mode;
    }

    /// A drag of `dx`, `dy` pixels: looks around.
    pub fn drag(&mut self, dx: f64, dy: f64) {
        self.held = true;
        self.look[0] = (self.look[0] + dx * 0.25).clamp(-180.0, 180.0);
        self.look[1] = (self.look[1] - dy * 0.2).clamp(-75.0, 60.0);
    }

    /// The drag ended: the view goes back to the direction of flight.
    pub fn release(&mut self) {
        self.held = false;
    }

    /// The wheel or a zoom button: nearer or farther behind the aircraft.
    pub fn zoom(&mut self, by: f64) {
        self.chase = (self.chase * (-by).exp()).clamp(CHASE_MIN, CHASE_MAX);
    }

    /// Whether the view is still moving on its own.
    pub fn moving(&self) -> bool {
        (!self.held && self.look.iter().any(|v| v.abs() > 0.05)) || self.smoother.moving()
    }

    /// The direction the aircraft moves over the ground, degrees from north;
    /// its heading when it hardly moves.
    pub fn course(&self) -> Option<f64> {
        let p = self.pose?;
        let v = self.smoother.velocity();
        if (v[0] * v[0] + v[1] * v[1]).sqrt() > 1.0 {
            Some(v[0].atan2(v[1]).to_degrees().rem_euclid(360.0))
        } else {
            Some(p.heading)
        }
    }

    /// Places `cam` for the aircraft at `raw`, `now` seconds, `dt` since the
    /// last frame. `ground` gives the height above sea level of the ground
    /// (with what stands on it) at a longitude and latitude, when known.
    pub fn place(
        &mut self,
        cam: &mut Camera,
        raw: Pose,
        now: f64,
        dt: f64,
        ground: &dyn Fn(f64, f64) -> Option<f64>,
    ) -> Pose {
        let pose = self.smoother.feed(raw, now);
        self.pose = Some(pose);
        if !self.held {
            let k = (-dt.clamp(0.0, 0.1) / LOOK_BACK_S).exp();
            for v in &mut self.look {
                *v *= k;
                if v.abs() < 0.01 {
                    *v = 0.0;
                }
            }
        }
        cam.fly = Some(Fly {
            sight: self.sight,
            floor: pose.amsl,
        });
        let craft = cam.local_of(pose.lng, pose.lat, pose.amsl);
        let (eye, target) = match self.mode {
            Mode::Chase => {
                let b = (pose.heading + self.look[0]).to_radians();
                let el = (CHASE_RISE + self.look[1]).clamp(-10.0, 85.0).to_radians();
                let d = self.chase;
                let mut eye = [
                    craft[0] - b.sin() * el.cos() * d,
                    craft[1] - b.cos() * el.cos() * d,
                    craft[2] + el.sin() * d + 0.5,
                ];
                let (lng, lat) = cam.geo_of(eye[0], eye[1]);
                if let Some(g) = ground(lng, lat) {
                    eye[2] = eye[2].max(g + 2.0 - cam.ground);
                }
                (eye, [craft[0], craft[1], craft[2] + 0.5])
            }
            _ => {
                let b = (pose.heading + self.look[0]).to_radians();
                let el = (COCKPIT_TILT + self.look[1]).clamp(-85.0, 19.0).to_radians();
                let eye = [craft[0], craft[1], craft[2] + 0.3];
                let ahead = [
                    eye[0] + b.sin() * el.cos() * COCKPIT_LOOK,
                    eye[1] + b.cos() * el.cos() * COCKPIT_LOOK,
                    eye[2] + el.sin() * COCKPIT_LOOK,
                ];
                (eye, ahead)
            }
        };
        let (lng, lat) = cam.geo_of(eye[0], eye[1]);
        let eye_amsl = cam.ground + eye[2];
        cam.aim(eye, target);
        cam.fly = Some(Fly {
            sight: self.sight,
            floor: ground(lng, lat).unwrap_or(eye_amsl - 50.0).min(eye_amsl),
        });
        pose
    }
}

/// The nearest surface ahead of an aircraft at `pose` going `course`
/// (degrees), when it is nearer than `warn` metres: ground, a roof or a tree
/// that `surface` gives the height above sea level of. What lies well below
/// the aircraft is not ahead of it: the ground under a low pass or a landing
/// is not an obstacle.
pub fn obstacle_ahead(pose: &Pose, course: f64, warn: f64, surface: &dyn Fn(f64, f64) -> Option<f64>) -> Option<f64> {
    if !pose.in_air || warn <= 0.0 {
        return None;
    }
    if pose.climb < -0.5 && pose.groundspeed < 1.0 {
        return None;
    }
    let below = 30f64.to_radians().tan();
    let step = (warn / 12.0).max(1.0);
    let mut nearest: Option<f64> = None;
    for spread in [-30.0, -20.0, -10.0, 0.0, 10.0, 20.0, 30.0] {
        let b = (course + spread).to_radians();
        let mut r = step.min(2.0);
        while r <= warn {
            let (lng, lat) = shifted(pose.lng, pose.lat, b.sin() * r, b.cos() * r);
            if let Some(top) = surface(lng, lat) {
                let gap = pose.amsl - top;
                if gap < r * below {
                    let d = (r * r + gap.max(0.0).powi(2)).sqrt();
                    nearest = Some(nearest.map_or(d, |n: f64| n.min(d)));
                }
            }
            r += step;
        }
    }
    nearest.filter(|d| *d < warn)
}

/// Whether `(x, y)` is inside the ring `pts`.
pub fn inside(pts: &[(f64, f64)], x: f64, y: f64) -> bool {
    let mut inside = false;
    let mut j = pts.len().wrapping_sub(1);
    for i in 0..pts.len() {
        let (Some(a), Some(b)) = (pts.get(i), pts.get(j)) else {
            break;
        };
        if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// A simple model of the aircraft: its body in the vehicle's colour, then
/// rotors, wheels and the like in a dark grey, as meshes around `origin`
/// (web mercator metres of the aircraft), heights above sea level.
pub fn model(pose: &Pose) -> (MeshData, MeshData, (f64, f64)) {
    let origin = mercator(pose.lng, pose.lat);
    let k = pose.lat.to_radians().cos().max(1e-6);
    let mut body = Builder::new(pose, k);
    let mut dark = Builder::new(pose, k);
    match pose.craft {
        Craft::Multirotor => {
            body.cube([0.0, 0.02, 0.0], [0.11, 0.15, 0.05], 0.0);
            for a in [45.0f64, 135.0] {
                body.cube([0.0, 0.0, 0.0], [0.02, 0.34, 0.015], a);
            }
            dark.cube([0.0, 0.17, -0.01], [0.04, 0.03, 0.03], 0.0);
            for (x, y) in [(0.24, 0.24), (-0.24, 0.24), (0.24, -0.24), (-0.24, -0.24)] {
                dark.disc([x, y, 0.035], 0.15, 0.012);
                dark.disc([x, y, 0.0], 0.025, 0.07);
            }
        }
        Craft::FixedWing | Craft::Vtol => {
            body.cube([0.0, 0.0, 0.0], [0.08, 0.65, 0.08], 0.0);
            body.cube([0.0, 0.1, 0.03], [1.0, 0.14, 0.02], 0.0);
            body.cube([0.0, -0.55, 0.03], [0.35, 0.1, 0.015], 0.0);
            body.cube([0.0, -0.55, 0.16], [0.012, 0.11, 0.13], 0.0);
            dark.disc_facing([0.0, 0.67, 0.0], 0.16, 0.01);
            if pose.craft == Craft::Vtol {
                for x in [0.45, -0.45] {
                    dark.cube([x, 0.1, 0.0], [0.02, 0.5, 0.02], 0.0);
                    for y in [0.58, -0.38] {
                        dark.disc([x, y, 0.05], 0.18, 0.012);
                    }
                }
            }
        }
        Craft::Ground => {
            body.cube([0.0, 0.0, 0.2], [0.25, 0.38, 0.1], 0.0);
            for (x, y) in [(0.28, 0.25), (-0.28, 0.25), (0.28, -0.25), (-0.28, -0.25)] {
                dark.cube([x, y, 0.1], [0.04, 0.1, 0.1], 0.0);
            }
        }
    }
    (body.done(), dark.done(), origin)
}

/// Builds a model's faces in the body frame (x right, y forward, z up) and
/// turns them to the aircraft's attitude and place.
struct Builder {
    verts: Vec<f32>,
    indices: Vec<u32>,
    /// Body to east, north, up.
    rot: [[f64; 3]; 3],
    amsl: f64,
    k: f64,
}

impl Builder {
    fn new(pose: &Pose, k: f64) -> Builder {
        let (r, p, h) = (
            pose.roll.to_radians(),
            pose.pitch.to_radians(),
            pose.heading.to_radians(),
        );
        // Roll about the nose, then pitch about the right wing, then heading.
        let roll = [[r.cos(), 0.0, r.sin()], [0.0, 1.0, 0.0], [-r.sin(), 0.0, r.cos()]];
        let pitch = [[1.0, 0.0, 0.0], [0.0, p.cos(), -p.sin()], [0.0, p.sin(), p.cos()]];
        let head = [[h.cos(), h.sin(), 0.0], [-h.sin(), h.cos(), 0.0], [0.0, 0.0, 1.0]];
        Builder {
            verts: Vec::new(),
            indices: Vec::new(),
            rot: mul(head, mul(pitch, roll)),
            amsl: pose.amsl,
            k,
        }
    }

    fn turn(&self, v: V3) -> V3 {
        let m = &self.rot;
        [
            m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
            m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
            m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
        ]
    }

    /// One flat face of four body points, wound either way.
    fn face(&mut self, pts: [V3; 4]) {
        let w: Vec<V3> = pts.iter().map(|p| self.turn(*p)).collect();
        let (Some(a), Some(b), Some(c)) = (w.first(), w.get(1), w.get(2)) else {
            return;
        };
        let n = cross(sub(*b, *a), sub(*c, *a));
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-9);
        let lit = ((n[0] * LIGHT[0] + n[1] * LIGHT[1] + n[2] * LIGHT[2]) / len).abs();
        let shade = (0.55 + 0.45 * lit) as f32;
        let base = (self.verts.len() / FLOATS) as u32;
        for p in &w {
            self.verts.extend_from_slice(&[
                (p[0] / self.k) as f32,
                (p[1] / self.k) as f32,
                (p[2] + self.amsl) as f32,
                0.0,
                0.0,
                shade,
            ]);
        }
        self.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    /// A box of half sizes `h` around `c`, turned `yaw` degrees in the body.
    fn cube(&mut self, c: V3, h: V3, yaw: f64) {
        let (s, co) = yaw.to_radians().sin_cos();
        let p = |x: f64, y: f64, z: f64| -> V3 {
            let (x, y) = (x * h[0], y * h[1]);
            [c[0] + x * co + y * s, c[1] - x * s + y * co, c[2] + z * h[2]]
        };
        let faces = [
            [
                p(-1.0, -1.0, 1.0),
                p(1.0, -1.0, 1.0),
                p(1.0, 1.0, 1.0),
                p(-1.0, 1.0, 1.0),
            ],
            [
                p(-1.0, -1.0, -1.0),
                p(-1.0, 1.0, -1.0),
                p(1.0, 1.0, -1.0),
                p(1.0, -1.0, -1.0),
            ],
            [
                p(1.0, -1.0, -1.0),
                p(1.0, 1.0, -1.0),
                p(1.0, 1.0, 1.0),
                p(1.0, -1.0, 1.0),
            ],
            [
                p(-1.0, -1.0, -1.0),
                p(-1.0, -1.0, 1.0),
                p(-1.0, 1.0, 1.0),
                p(-1.0, 1.0, -1.0),
            ],
            [
                p(-1.0, 1.0, -1.0),
                p(-1.0, 1.0, 1.0),
                p(1.0, 1.0, 1.0),
                p(1.0, 1.0, -1.0),
            ],
            [
                p(-1.0, -1.0, -1.0),
                p(1.0, -1.0, -1.0),
                p(1.0, -1.0, 1.0),
                p(-1.0, -1.0, 1.0),
            ],
        ];
        for f in faces {
            self.face(f);
        }
    }

    /// A flat disc of radius `r` and thickness `t` lying level in the body.
    fn disc(&mut self, c: V3, r: f64, t: f64) {
        self.prism(c, r, t, |a, b, z| [a, b, z]);
    }

    /// A disc standing across the nose, as a propeller turns.
    fn disc_facing(&mut self, c: V3, r: f64, t: f64) {
        self.prism(c, r, t, |a, b, z| [a, z, b]);
    }

    fn prism(&mut self, c: V3, r: f64, t: f64, axes: fn(f64, f64, f64) -> V3) {
        const SIDES: usize = 10;
        let at = |i: usize, z: f64| -> V3 {
            let a = i as f64 / SIDES as f64 * std::f64::consts::TAU;
            let l = axes(a.cos() * r, a.sin() * r, z);
            [c[0] + l[0], c[1] + l[1], c[2] + l[2]]
        };
        let centre = |z: f64| -> V3 {
            let l = axes(0.0, 0.0, z);
            [c[0] + l[0], c[1] + l[1], c[2] + l[2]]
        };
        for i in 0..SIDES {
            let j = (i + 1) % SIDES;
            self.face([at(i, -t / 2.0), at(j, -t / 2.0), at(j, t / 2.0), at(i, t / 2.0)]);
            for z in [-t / 2.0, t / 2.0] {
                self.face([centre(z), at(i, z), at(j, z), centre(z)]);
            }
        }
    }

    fn done(self) -> MeshData {
        MeshData::new(self.verts, self.indices)
    }
}

fn mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// What the flight view shows over the picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hud {
    /// Metres above the ground under the aircraft, when the ground is known.
    pub agl: Option<f64>,
    pub amsl: f64,
    pub groundspeed: f64,
    pub heading: f64,
    /// Metres to the nearest obstacle ahead, when it is nearer than the warning.
    pub obstacle: Option<f64>,
}

/// Paints the readouts: the heading along the top, the speed on the left,
/// the heights on the right, and the obstacle warning under the heading.
/// `right` is the room the map's own controls keep at the right edge.
pub fn paint_hud(ui: &egui::Ui, rect: Rect, hud: &Hud, units: &Units, compact: bool, right: f32) {
    let painter = ui.painter_at(rect);
    let ink = Color32::WHITE;
    let shadow = Color32::from_black_alpha(150);
    let tape_w = (rect.width() * if compact { 0.7 } else { 0.42 }).clamp(120.0, 380.0);
    let tape = Rect::from_center_size(
        Pos2::new(rect.center().x, rect.top() + if compact { 18.0 } else { 30.0 }),
        Vec2::new(tape_w, if compact { 22.0 } else { 30.0 }),
    );
    paint_tape(&painter, tape, hud.heading, compact);
    let big = if compact { 13.0 } else { 18.0 };
    let small = if compact { 9.0 } else { 10.5 };
    let readout = |at: Pos2, align: egui::Align2, label: &str, value: String, sub: Option<String>| {
        let lg = painter.layout_no_wrap(
            crate::i18n::tr(label).into_owned(),
            style::font(small, Weight::W600),
            Color32::from_white_alpha(200),
        );
        let vg = painter.layout_no_wrap(value, style::font(big, Weight::W700), ink);
        let sg =
            sub.map(|s| painter.layout_no_wrap(s, style::font(small, Weight::W500), Color32::from_white_alpha(210)));
        let w = lg
            .size()
            .x
            .max(vg.size().x)
            .max(sg.as_ref().map_or(0.0, |g| g.size().x))
            + 16.0;
        let h = lg.size().y + vg.size().y + sg.as_ref().map_or(0.0, |g| g.size().y) + 10.0;
        let r = align.anchor_size(at, Vec2::new(w, h));
        painter.rect_filled(r, 6, shadow);
        let x = match align.x() {
            egui::Align::Max => r.right() - 8.0,
            _ => r.left() + 8.0,
        };
        let place = |g: &std::sync::Arc<egui::Galley>, y: f32| {
            let gx = if align.x() == egui::Align::Max {
                x - g.size().x
            } else {
                x
            };
            Pos2::new(gx, y)
        };
        let mut y = r.top() + 5.0;
        painter.galley(place(&lg, y), lg.clone(), ink);
        y += lg.size().y;
        painter.galley(place(&vg, y), vg.clone(), ink);
        y += vg.size().y;
        if let Some(g) = sg {
            painter.galley(place(&g, y), g, ink);
        }
    };
    let mid = rect.center().y;
    readout(
        Pos2::new(rect.left() + 14.0, mid),
        egui::Align2::LEFT_CENTER,
        "Ground speed",
        units.format_speed(hud.groundspeed, 1, false, false),
        None,
    );
    let agl = hud
        .agl
        .map_or_else(|| "—".to_string(), |a| units.format_length(a, 0, false, false));
    readout(
        Pos2::new(rect.right() - 14.0 - right, mid),
        egui::Align2::RIGHT_CENTER,
        "Above ground",
        agl,
        Some(crate::i18n::tr_fmt(
            "{a} above sea level",
            &[("a", &units.format_length(hud.amsl, 0, false, false))],
        )),
    );
    if let Some(d) = hud.obstacle {
        let text = crate::i18n::tr_fmt("Obstacle {d} ahead", &[("d", &units.format_length(d, 0, false, false))]);
        let g = painter.layout_no_wrap(text, style::font(if compact { 11.0 } else { 14.0 }, Weight::W700), ink);
        let r = Rect::from_center_size(
            Pos2::new(rect.center().x, tape.bottom() + 10.0 + g.size().y / 2.0 + 6.0),
            g.size() + Vec2::new(28.0, 12.0),
        );
        painter.rect_filled(r, 255, style::critical());
        painter.rect_stroke(
            r,
            255,
            Stroke::new(1.0, Color32::from_white_alpha(120)),
            egui::StrokeKind::Outside,
        );
        painter.galley(r.center() - g.size() / 2.0, g, ink);
    }
}

/// The heading tape: ticks every 10 degrees, the cardinal letters and the
/// number under the pointer.
fn paint_tape(painter: &egui::Painter, r: Rect, heading: f64, compact: bool) {
    painter.rect_filled(r, 6, Color32::from_black_alpha(130));
    let span = if compact { 70.0 } else { 90.0 };
    let px = f64::from(r.width()) / span;
    let clip = painter.with_clip_rect(r.shrink(2.0));
    let first = ((heading - span / 2.0) / 5.0).floor() as i64 * 5;
    let mut deg = first;
    while (deg as f64) <= heading + span / 2.0 {
        let x = r.center().x + ((deg as f64 - heading) * px) as f32;
        let d = deg.rem_euclid(360);
        let (len, label) = if d % 30 == 0 {
            let name = match d {
                0 => "N".to_string(),
                90 => "E".to_string(),
                180 => "S".to_string(),
                270 => "W".to_string(),
                _ => (d / 10).to_string(),
            };
            (7.0, Some(name))
        } else if d % 10 == 0 {
            (5.0, None)
        } else {
            (3.0, None)
        };
        clip.line_segment(
            [Pos2::new(x, r.bottom() - 2.0), Pos2::new(x, r.bottom() - 2.0 - len)],
            Stroke::new(1.0, Color32::from_white_alpha(200)),
        );
        if let (Some(t), false) = (label, compact && d % 90 != 0) {
            clip.text(
                Pos2::new(x, r.top() + 3.0),
                egui::Align2::CENTER_TOP,
                t,
                style::font(if compact { 9.0 } else { 10.5 }, Weight::W600),
                Color32::WHITE,
            );
        }
        deg += 5;
    }
    let value = format!("{:03.0}°", heading.round().rem_euclid(360.0));
    let g = painter.layout_no_wrap(
        value,
        style::font(if compact { 10.0 } else { 12.0 }, Weight::W700),
        Color32::WHITE,
    );
    let b = Rect::from_center_size(
        Pos2::new(r.center().x, r.bottom() + 2.0 + g.size().y / 2.0 + 2.0),
        g.size() + Vec2::new(10.0, 4.0),
    );
    painter.rect_filled(b, 4, style::accent_dark());
    painter.galley(b.center() - g.size() / 2.0, g, Color32::WHITE);
    painter.line_segment(
        [
            Pos2::new(r.center().x, r.bottom()),
            Pos2::new(r.center().x, r.bottom() - 9.0),
        ],
        Stroke::new(2.0, style::accent_bright()),
    );
}

/// One point of a previewed flight: where, and when, from the start.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Waypoint {
    pub lng: f64,
    pub lat: f64,
    /// Metres above the start.
    pub alt: f64,
    pub t: f64,
}

/// A planned mission flown in the flight view before it is uploaded.
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub path: Vec<Waypoint>,
    /// Height above sea level of the start, when known; the ground under the
    /// start is asked for while it is not.
    pub start_amsl: Option<f64>,
    pub craft: Craft,
    /// Seconds into the flight, and whether it runs, and how fast.
    pub t: f64,
    pub playing: bool,
    pub rate: f64,
}

/// The rates the preview plays at.
pub const RATES: [f64; 4] = [1.0, 2.0, 5.0, 10.0];
/// Metres per second a previewed aircraft climbs and descends at.
const VERTICAL_MS: f64 = 2.5;

impl Preview {
    /// The plan's route as a flight: the start on the ground, each station at
    /// its height and the speed the plan gives it, straight up and down at
    /// the start and the landing, and a wait where a point holds.
    pub fn of_plan(plan: &crate::mission::plan::Plan) -> Option<Preview> {
        use crate::mission::geometry::{grounded, speed_by_item, stations, StationKind};
        use crate::mission::plan::Kind;
        let points = stations(&plan.items, plan.home.as_ref());
        let speeds = speed_by_item(&plan.items, None);
        let speed_of = |id: u32| {
            speeds
                .iter()
                .find(|s| s.0 == id)
                .map_or(crate::mission::geometry::NOMINAL_SPEED_MS, |s| s.1)
                .max(0.5)
        };
        let hold_of = |id: u32| {
            plan.items.iter().find(|i| i.id == id).map_or(0.0, |i| match i.kind {
                Kind::Waypoint => i.hold.max(0.0),
                Kind::LoiterTime => i.seconds.max(0.0),
                _ => 0.0,
            })
        };
        let mut path: Vec<Waypoint> = Vec::new();
        for s in &points {
            let alt = if s.kind == StationKind::Home { 0.0 } else { s.alt };
            let Some(last) = path.last().copied() else {
                path.push(Waypoint {
                    lng: s.lon,
                    lat: s.lat,
                    alt: 0.0,
                    t: 0.0,
                });
                if alt > 0.0 {
                    path.push(Waypoint {
                        lng: s.lon,
                        lat: s.lat,
                        alt,
                        t: alt / VERTICAL_MS,
                    });
                }
                continue;
            };
            let flat = crate::mission::geometry::distance_m(last.lat, last.lng, s.lat, s.lon);
            let speed = speed_of(s.id);
            let down = grounded(s.kind) && s.kind != StationKind::Home;
            if s.kind == StationKind::Item(Kind::Takeoff) || (flat < 0.5 && alt != last.alt) {
                path.push(Waypoint {
                    lng: s.lon,
                    lat: s.lat,
                    alt,
                    t: last.t + flat / speed + (alt - last.alt).abs() / VERTICAL_MS,
                });
            } else if down && alt < last.alt {
                let over = last.t + flat / speed;
                path.push(Waypoint {
                    lng: s.lon,
                    lat: s.lat,
                    alt: last.alt,
                    t: over,
                });
                path.push(Waypoint {
                    lng: s.lon,
                    lat: s.lat,
                    alt: alt.max(0.0),
                    t: over + (last.alt - alt.max(0.0)) / VERTICAL_MS,
                });
            } else {
                let climb = (alt - last.alt).abs() / VERTICAL_MS;
                path.push(Waypoint {
                    lng: s.lon,
                    lat: s.lat,
                    alt,
                    t: last.t + (flat / speed).max(climb),
                });
            }
            let hold = hold_of(s.id);
            if hold > 0.0 {
                if let Some(end) = path.last().copied() {
                    path.push(Waypoint { t: end.t + hold, ..end });
                }
            }
        }
        if path.len() < 2 {
            return None;
        }
        Some(Preview {
            path,
            start_amsl: plan.home.and_then(|h| h.elevation),
            craft: Craft::of_aircraft(plan.aircraft),
            t: 0.0,
            playing: true,
            rate: 1.0,
        })
    }

    /// Seconds the whole flight takes.
    pub fn duration(&self) -> f64 {
        self.path.last().map_or(0.0, |w| w.t)
    }

    /// Moves the clock on by `dt` seconds of real time; stops at the end.
    pub fn advance(&mut self, dt: f64) {
        if self.playing {
            self.t = (self.t + dt * self.rate).min(self.duration());
            if self.t >= self.duration() {
                self.playing = false;
            }
        }
    }

    /// Where the previewed aircraft is at its clock, with `start_amsl` the
    /// height of the start above sea level.
    pub fn pose(&self, start_amsl: f64) -> Option<Pose> {
        let t = self.t.clamp(0.0, self.duration());
        let i = self.path.iter().position(|w| w.t >= t).unwrap_or(0);
        let b = *self.path.get(i)?;
        let a = if i == 0 { b } else { *self.path.get(i - 1)? };
        let f = if b.t > a.t { (t - a.t) / (b.t - a.t) } else { 1.0 };
        let lng = a.lng + (b.lng - a.lng) * f;
        let lat = a.lat + (b.lat - a.lat) * f;
        let alt = a.alt + (b.alt - a.alt) * f;
        // The heading of the leg being flown, or of the next that goes somewhere.
        let mut heading = None;
        for (p, q) in self.path.iter().zip(self.path.iter().skip(1)).skip(i.saturating_sub(1)) {
            let east = (q.lng - p.lng) * M_PER_DEG * p.lat.to_radians().cos();
            let north = (q.lat - p.lat) * M_PER_DEG;
            if east.hypot(north) > 0.5 {
                heading = Some(east.atan2(north).to_degrees().rem_euclid(360.0));
                break;
            }
        }
        let dt = (b.t - a.t).max(1e-6);
        let flat = crate::mission::geometry::distance_m(a.lat, a.lng, b.lat, b.lng);
        Some(Pose {
            lng,
            lat,
            amsl: start_amsl + alt,
            heading: heading.unwrap_or(0.0),
            roll: 0.0,
            pitch: 0.0,
            groundspeed: if b.t > a.t { flat / dt } else { 0.0 },
            climb: if b.t > a.t { (b.alt - a.alt) / dt } else { 0.0 },
            in_air: alt > 0.2,
            craft: self.craft,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose() -> Pose {
        Pose {
            lng: 11.64,
            lat: 48.08,
            amsl: 600.0,
            heading: 90.0,
            roll: 0.0,
            pitch: 0.0,
            groundspeed: 10.0,
            climb: 0.0,
            in_air: true,
            craft: Craft::Multirotor,
        }
    }

    fn cam() -> Camera {
        Camera {
            lng: 11.64,
            lat: 48.08,
            zoom: 16.0,
            pitch: 60.0,
            bearing: 0.0,
            size: (1000.0, 600.0),
            ground: 500.0,
            fly: None,
        }
    }

    #[test]
    fn the_cockpit_camera_sits_in_the_aircraft_and_looks_where_it_heads() {
        let mut f = Flight::default();
        f.set_mode(Mode::Cockpit);
        let mut c = cam();
        let p = f.place(&mut c, pose(), 0.0, 0.016, &|_, _| Some(500.0));
        assert_eq!(p, pose());
        assert!(c.is_sane(), "{c:?}");
        let eye = c.view().pos;
        let craft = c.local_of(p.lng, p.lat, p.amsl);
        let off = sub(eye, craft);
        assert!(off[0].abs() < 0.05 && off[1].abs() < 0.05, "{off:?}");
        assert!((off[2] - 0.3).abs() < 0.05, "{off:?}");
        assert!((c.bearing - 90.0).abs() < 1e-6, "{}", c.bearing);
        assert!((c.pitch - (90.0 + COCKPIT_TILT)).abs() < 1e-6, "{}", c.pitch);
        let f = c.view().forward;
        assert!(f[0] > 0.9 && f[2] < 0.0, "looks east and a little down: {f:?}");
    }

    #[test]
    fn the_chase_camera_sits_behind_and_above_and_sees_the_aircraft_in_the_middle() {
        let mut f = Flight::default();
        f.set_mode(Mode::Chase);
        let mut c = cam();
        let p = f.place(&mut c, pose(), 0.0, 0.016, &|_, _| Some(500.0));
        let craft = c.local_of(p.lng, p.lat, p.amsl);
        let eye = c.view().pos;
        assert!(eye[0] < craft[0] - 5.0, "west of an aircraft heading east");
        assert!(eye[2] > craft[2], "above it");
        let at = c.project([craft[0], craft[1], craft[2] + 0.5]).expect("in front");
        assert!((at.x - 500.0).abs() < 1.0 && (at.y - 300.0).abs() < 1.0, "{at:?}");
    }

    #[test]
    fn the_chase_camera_stays_above_a_hill_behind_the_aircraft() {
        let mut f = Flight::default();
        f.set_mode(Mode::Chase);
        let mut c = cam();
        let p = pose();
        f.place(&mut c, p, 0.0, 0.016, &|lng, _| {
            Some(if lng < p.lng { 650.0 } else { 500.0 })
        });
        let eye = c.view().pos;
        assert!(eye[2] + c.ground >= 652.0 - 1e-6, "{}", eye[2] + c.ground);
    }

    #[test]
    fn a_look_around_comes_back_to_the_direction_of_flight() {
        let mut f = Flight::default();
        f.set_mode(Mode::Cockpit);
        let mut c = cam();
        f.drag(200.0, 0.0);
        f.place(&mut c, pose(), 0.0, 0.016, &|_, _| None);
        assert!((c.bearing - 140.0).abs() < 1.0, "held: {}", c.bearing);
        f.release();
        for i in 1..200 {
            f.place(&mut c, pose(), f64::from(i) * 0.016, 0.016, &|_, _| None);
        }
        assert!((c.bearing - 90.0).abs() < 0.1, "back: {}", c.bearing);
        assert!(!f.moving());
    }

    #[test]
    fn the_shown_aircraft_flies_on_between_reports_and_snaps_on_a_jump() {
        let mut s = Smoother::default();
        let a = pose();
        // Reports at 5 Hz of a flight at 10 m/s east.
        for i in 0..=10 {
            let t = f64::from(i) * 0.2;
            for j in 0..12 {
                s.feed(a.moved([t * 10.0, 0.0, 0.0]), t + f64::from(j) * 0.016);
            }
        }
        let b = a.moved([22.0, 0.0, 0.0]);
        s.feed(b, 2.2);
        // A quarter of a second after a report it is carried up to 2.5 m on.
        let mut shown = b;
        for i in 1..=25 {
            shown = s.feed(b, 2.2 + f64::from(i) * 0.01);
        }
        let ahead = b.offset_to(&shown)[0];
        assert!(ahead > 0.5 && ahead < 2.6, "{ahead}");
        // Never carried far past a lost link.
        for i in 0..100 {
            shown = s.feed(b, 3.0 + f64::from(i) * 0.05);
        }
        assert!(b.offset_to(&shown)[0].abs() < 0.2, "settles on the last report");
        let far = b.moved([0.0, 500.0, 0.0]);
        let jumped = s.feed(far, 9.0);
        assert!(far.offset_to(&jumped).iter().all(|v| v.abs() < 1e-6));
    }

    #[test]
    fn the_shown_heading_turns_the_short_way() {
        let mut s = Smoother::default();
        s.feed(
            Pose {
                heading: 350.0,
                ..pose()
            },
            0.0,
        );
        let h = s
            .feed(
                Pose {
                    heading: 10.0,
                    ..pose()
                },
                0.05,
            )
            .heading;
        assert!(!(15.0..=345.0).contains(&h), "{h}");
    }

    #[test]
    fn an_obstacle_ahead_is_found_and_the_ground_below_is_not() {
        let p = pose();
        // Flat ground 50 m below: nothing.
        assert_eq!(obstacle_ahead(&p, 90.0, 10.0, &|_, _| Some(550.0)), None);
        // A wall 6 m east, as high as the aircraft.
        let wall = |lng: f64, _: f64| {
            let east = (lng - p.lng) * M_PER_DEG * p.lat.to_radians().cos();
            Some(if east > 6.0 { 610.0 } else { 550.0 })
        };
        let d = obstacle_ahead(&p, 90.0, 10.0, &wall).expect("the wall");
        assert!((6.0..=8.0).contains(&d), "{d}");
        assert_eq!(obstacle_ahead(&p, 270.0, 10.0, &wall), None, "behind it");
        assert_eq!(
            obstacle_ahead(&Pose { in_air: false, ..p }, 90.0, 10.0, &wall),
            None,
            "on the ground"
        );
        // Low over flat ground, 3 m up: that is close.
        let low = Pose { amsl: 553.0, ..p };
        assert!(obstacle_ahead(&low, 90.0, 10.0, &|_, _| Some(550.0)).is_some());
        // Coming down to land is not a warning.
        let landing = Pose {
            climb: -1.0,
            groundspeed: 0.2,
            ..low
        };
        assert_eq!(obstacle_ahead(&landing, 90.0, 10.0, &|_, _| Some(550.0)), None);
    }

    #[test]
    fn a_point_is_inside_a_ring_or_not() {
        let sq = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
        assert!(inside(&sq, 0.5, 0.5));
        assert!(!inside(&sq, 1.5, 0.5));
        assert!(!inside(&[], 0.0, 0.0));
    }

    #[test]
    fn every_model_is_a_sound_mesh_at_the_aircraft() {
        for craft in [Craft::Multirotor, Craft::FixedWing, Craft::Vtol, Craft::Ground] {
            let p = Pose {
                craft,
                roll: 20.0,
                pitch: -10.0,
                ..pose()
            };
            let (body, dark, origin) = model(&p);
            assert_eq!(origin, mercator(p.lng, p.lat));
            for m in [&body, &dark] {
                assert!(!m.indices.is_empty(), "{craft:?}");
                let n = (m.verts.len() / FLOATS) as u32;
                assert!(m.indices.iter().all(|i| *i < n));
                for v in m.verts.chunks(FLOATS) {
                    assert!(v.iter().all(|x| x.is_finite()));
                    assert!((v[2] - 600.0).abs() < 2.0, "{craft:?} {v:?}");
                    assert!(v[0].abs() < 3.0 && v[1].abs() < 3.0, "{craft:?} {v:?}");
                }
            }
        }
    }

    #[test]
    fn the_model_turns_with_the_heading() {
        // A fixed wing heading east has its nose east of the origin.
        let p = Pose {
            craft: Craft::FixedWing,
            ..pose()
        };
        let (body, _, _) = model(&p);
        let east = body.verts.chunks(FLOATS).map(|v| v[0]).fold(f32::MIN, f32::max);
        let north = body.verts.chunks(FLOATS).map(|v| v[1]).fold(f32::MIN, f32::max);
        assert!(east > 0.8 && north < 1.6, "{east} {north}");
    }

    fn plan() -> crate::mission::plan::Plan {
        use crate::mission::plan::{Home, Item, Kind, Plan};
        let mut p = Plan::default();
        p.home = Some(Home {
            lat: 48.0,
            lon: 11.0,
            elevation: Some(500.0),
        });
        let mut t = Item::new(1, Kind::Takeoff);
        (t.lat, t.lon, t.alt) = (48.0, 11.0, 30.0);
        let mut w = Item::new(2, Kind::Waypoint);
        (w.lat, w.lon, w.alt, w.hold, w.speed) = (
            48.0,
            11.0 + 100.0 / (M_PER_DEG * 48f64.to_radians().cos()),
            30.0,
            0.0,
            Some(5.0),
        );
        let r = Item::new(3, Kind::Rtl);
        p.items = vec![t, w, r];
        p
    }

    #[test]
    fn a_plan_is_flown_up_across_back_and_down() {
        let mut v = Preview::of_plan(&plan()).expect("a path");
        let d = v.duration();
        // 12 s up, 20 s out at 5 m/s, 20 s back, 12 s down.
        assert!((d - 64.0).abs() < 1.0, "{d} {:?}", v.path);
        let at = |v: &mut Preview, t: f64| {
            v.t = t;
            v.pose(500.0).expect("a pose")
        };
        let start = at(&mut v, 0.0);
        assert!((start.amsl - 500.0).abs() < 1e-6 && !start.in_air);
        let up = at(&mut v, 12.0);
        assert!((up.amsl - 530.0).abs() < 0.1);
        let out = at(&mut v, 22.0);
        assert!(
            (out.heading - 90.0).abs() < 1.0 && (out.groundspeed - 5.0).abs() < 0.1,
            "{out:?}"
        );
        let back = at(&mut v, 42.0);
        assert!((back.heading - 270.0).abs() < 1.0, "{back:?}");
        let end = at(&mut v, d);
        assert!((end.amsl - 500.0).abs() < 0.1, "landed: {end:?}");
        v.t = 0.0;
        v.rate = 10.0;
        v.advance(10.0);
        assert_eq!(v.t, d);
        assert!(!v.playing, "it stops at the end");
    }

    #[test]
    fn an_empty_plan_has_nothing_to_fly() {
        assert!(Preview::of_plan(&crate::mission::plan::Plan::default()).is_none());
    }

    #[test]
    fn a_pose_comes_from_the_state_only_with_a_fix() {
        let s = serde_json::json!({
            "connected": true, "position": [11.6, 48.1], "altitude_amsl": 612.5, "heading": 370.0,
            "roll": 5.0, "pitch": -2.0, "groundspeed": 7.0, "vspeed": 0.5, "armed": true,
            "landed_state": 2, "vehicle_type": "FIXED_WING"
        });
        let p = Pose::from_state(&s).expect("a pose");
        assert_eq!(
            (p.amsl, p.heading, p.craft, p.in_air),
            (612.5, 10.0, Craft::FixedWing, true)
        );
        let mut none = s.clone();
        none["position"] = serde_json::json!([0.0, 0.0]);
        assert!(Pose::from_state(&none).is_none());
        none = s.clone();
        none["connected"] = serde_json::json!(false);
        assert!(Pose::from_state(&none).is_none());
        none = s;
        none["landed_state"] = serde_json::json!(1);
        assert!(!Pose::from_state(&none).expect("a pose").in_air);
    }
}
