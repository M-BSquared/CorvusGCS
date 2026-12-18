//! The 3D map's camera and the ground it looks at, in plain `f64`
//! (`python/src/js/map.js` 3D mode, MapLibre's free camera).
//!
//! Everything is metres east, north and up around the view centre. The scale
//! of the web mercator plane is taken at the centre's latitude, which is
//! exact there and off by a fraction of a percent over tens of kilometres.
//! The camera looks at the centre from the distance that gives the metres per
//! pixel of the flat map at the same zoom, so a flat view and a 3D view at
//! pitch 0 agree.

/// The earth radius of web mercator.
pub const R: f64 = 6_378_137.0;
/// The vertical field of view of the flight view: wider than the map's, as a
/// camera on an aircraft sees.
pub const FLY_FOV_DEG: f64 = 50.0;
/// How far the flight view may look up: 20 degrees above the horizon.
pub const FLY_MAX_PITCH: f64 = 110.0;
/// The nearest the flight view draws, in metres.
pub const FLY_NEAR: f64 = 0.8;
/// MapLibre's vertical field of view.
pub const FOV_DEG: f64 = 36.87;
/// `THREE_D_PITCH`: where the camera goes when 3D is switched on.
pub const THREE_D_PITCH: f64 = 60.0;
/// MapLibre's own limit, which the web map does not raise.
pub const MAX_PITCH: f64 = 60.0;
/// The lowest zoom the view goes out to (the web map's whole world view).
pub const MIN_ZOOM: f64 = 3.0;
/// Web mercator ends here; the poles are not on the map.
pub const MAX_LAT: f64 = 85.0511;

/// A longitude brought into -180 to 180.
pub fn wrap_lng(lng: f64) -> f64 {
    (lng + 180.0).rem_euclid(360.0) - 180.0
}

pub type V3 = [f64; 3];

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// Web mercator metres of a longitude and latitude in degrees.
pub fn mercator(lng: f64, lat: f64) -> (f64, f64) {
    let x = lng.to_radians() * R;
    let y = (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0).tan().ln() * R;
    (x, y)
}

/// Longitude and latitude in degrees of web mercator metres.
pub fn unmercator(x: f64, y: f64) -> (f64, f64) {
    let lng = (x / R).to_degrees();
    let lat = (2.0 * (y / R).exp().atan() - std::f64::consts::FRAC_PI_2).to_degrees();
    (lng, lat)
}

/// True metres per pixel at `lat` and `zoom` on a world of 256 px tiles.
pub fn metres_per_pixel(lat: f64, zoom: f64) -> f64 {
    2.0 * std::f64::consts::PI * R * lat.to_radians().cos() / (256.0 * 2f64.powf(zoom))
}

/// A point on the screen and how far it is along the view direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    pub x: f64,
    pub y: f64,
    pub depth: f64,
}

/// The camera's position and the directions it faces, in local metres.
#[derive(Debug, Clone, Copy)]
pub struct View {
    pub pos: V3,
    pub right: V3,
    pub forward: V3,
}

/// Where the camera looks from and at.
#[derive(Debug, Clone, Copy)]
pub struct Camera {
    pub lng: f64,
    pub lat: f64,
    pub zoom: f64,
    pub pitch: f64,
    pub bearing: f64,
    /// The size of the view in pixels.
    pub size: (f64, f64),
    /// The height above sea level of the point looked at; `up` is measured
    /// from it.
    pub ground: f64,
    /// Set while the camera flies with the aircraft instead of looking down
    /// at the map: it then sees to the horizon and draws from close by.
    pub fly: Option<Fly>,
}

/// What a flying camera needs beyond where it is and where it looks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fly {
    /// How far it sees, in metres: the ground beyond is not drawn.
    pub sight: f64,
    /// The height above sea level of the ground under the camera.
    pub floor: f64,
}

impl Camera {
    fn scale(&self) -> f64 {
        self.lat.to_radians().cos()
    }

    /// The vertical field of view in degrees.
    pub fn fov(&self) -> f64 {
        if self.fly.is_some() {
            FLY_FOV_DEG
        } else {
            FOV_DEG
        }
    }

    /// The steepest the camera may look: straight ahead and a little up
    /// while flying, 60 degrees from straight down over the map.
    pub fn max_pitch(&self) -> f64 {
        if self.fly.is_some() {
            FLY_MAX_PITCH
        } else {
            MAX_PITCH
        }
    }

    /// Metres from the camera that are worth drawing ground out to.
    pub fn reach(&self) -> f64 {
        match self.fly {
            Some(f) => f.sight,
            None => self.distance() * 30.0,
        }
    }

    /// Focal length in pixels.
    pub fn focal(&self) -> f64 {
        (self.size.1 / 2.0) / (self.fov().to_radians() / 2.0).tan()
    }

    /// Points the camera from `eye` at `target`, both east, north and up in
    /// metres of the current frame: the centre moves to the target, which
    /// is then what the camera looks at from the eye. The horizon stays level.
    pub fn aim(&mut self, eye: V3, target: V3) {
        let d = sub(target, eye);
        let flat = (d[0] * d[0] + d[1] * d[1]).sqrt();
        let dist = (flat * flat + d[2] * d[2]).sqrt().max(0.5);
        let (lng, lat) = self.geo_of(target[0], target[1]);
        let ground = self.ground + target[2];
        if flat > 1e-6 {
            self.bearing = d[0].atan2(d[1]).to_degrees().rem_euclid(360.0);
        }
        self.pitch = 90.0 + d[2].atan2(flat.max(1e-9)).to_degrees();
        self.set_centre((lng, lat));
        self.ground = ground;
        let mpp = dist / self.focal();
        let world = 2.0 * std::f64::consts::PI * R * self.lat.to_radians().cos();
        self.zoom = (world / (256.0 * mpp)).log2();
    }

    /// Metres between the camera and the point it looks at.
    pub fn distance(&self) -> f64 {
        self.focal() * metres_per_pixel(self.lat, self.zoom)
    }

    /// How far along the view the nearest thing drawn is, in metres: nothing
    /// nearer is on the screen.
    pub fn near(&self) -> f64 {
        if self.fly.is_some() {
            FLY_NEAR
        } else {
            self.distance() * 0.02
        }
    }

    /// How far along the view the farthest thing drawn is, in metres.
    pub fn far(&self) -> f64 {
        match self.fly {
            Some(f) => f.sight * 1.25 + self.distance(),
            None => self.distance() * 60.0,
        }
    }

    /// Where the camera is and which way it faces, in local metres.
    pub fn view(&self) -> View {
        let (pos, right, _, forward) = self.basis();
        View { pos, right, forward }
    }

    /// The camera's position and its right, up and forward unit vectors.
    fn basis(&self) -> (V3, V3, V3, V3) {
        let (p, b) = (self.pitch.to_radians(), self.bearing.to_radians());
        let fh = [b.sin(), b.cos(), 0.0];
        let f = [p.sin() * fh[0], p.sin() * fh[1], -p.cos()];
        let r = [b.cos(), -b.sin(), 0.0];
        let u = cross(r, f);
        let d = self.distance();
        let pos = [-f[0] * d, -f[1] * d, -f[2] * d];
        (pos, r, u, f)
    }

    /// The projection as a 4x4 matrix in OpenGL's column-major order, from
    /// local metres to clip space. Depth runs from the cut `project` makes
    /// to 60 camera distances, which reaches past the farthest ground drawn.
    pub fn view_projection(&self) -> [f32; 16] {
        let (pos, r, u, f) = self.basis();
        let (w, h) = self.size;
        let focal = self.focal();
        let near = self.near();
        let far = self.far();
        let a = (far + near) / (far - near);
        let b = -2.0 * far * near / (far - near);
        let row = |v: V3, s: f64| [v[0] * s, v[1] * s, v[2] * s, -dot(v, pos) * s];
        let rf = row(f, 1.0);
        let rows = [
            row(r, 2.0 * focal / w),
            row(u, 2.0 * focal / h),
            [rf[0] * a, rf[1] * a, rf[2] * a, rf[3] * a + b],
            rf,
        ];
        let mut m = [0f32; 16];
        for c in 0..4 {
            for (i, row) in rows.iter().enumerate() {
                m[c * 4 + i] = row[c] as f32;
            }
        }
        m
    }

    /// Metres east, north and up of a position, up from `ground`.
    pub fn local_of(&self, lng: f64, lat: f64, height: f64) -> V3 {
        let (cx, cy) = mercator(self.lng, self.lat);
        let (x, y) = mercator(lng, lat);
        let k = self.scale();
        // The short way round: a place just across the antimeridian is near.
        let world = 2.0 * std::f64::consts::PI * R;
        let dx = x - cx;
        let dx = dx - (dx / world).round() * world;
        [dx * k, (y - cy) * k, height - self.ground]
    }

    /// Longitude and latitude of metres east and north of the centre.
    pub fn geo_of(&self, east: f64, north: f64) -> (f64, f64) {
        let (cx, cy) = mercator(self.lng, self.lat);
        let k = self.scale();
        unmercator(cx + east / k, cy + north / k)
    }

    /// A local point in the camera's frame, scaled to pixels: `(x, y, depth)`
    /// with `x` right and `y` up from the view centre at depth 1. Unlike
    /// `project` it answers for points behind the camera too.
    pub fn clip(&self, p: V3) -> V3 {
        let (pos, r, u, f) = self.basis();
        let v = sub(p, pos);
        let focal = self.focal();
        [dot(v, r) * focal, dot(v, u) * focal, dot(v, f)]
    }

    /// Whether a box of local points (its corners) can be seen: false only
    /// when every corner is outside the same side of the view, or behind it.
    pub fn sees(&self, corners: &[V3]) -> bool {
        let near = self.near();
        let (hw, hh) = (self.size.0 / 2.0, self.size.1 / 2.0);
        let c: Vec<V3> = corners.iter().map(|p| self.clip(*p)).collect();
        if c.iter().all(|p| p[2] < near) {
            return false;
        }
        // Each side of the view is a half space, so the test holds for corners
        // behind the camera too.
        !(c.iter().all(|p| p[0] < -p[2] * hw)
            || c.iter().all(|p| p[0] > p[2] * hw)
            || c.iter().all(|p| p[1] < -p[2] * hh)
            || c.iter().all(|p| p[1] > p[2] * hh))
    }

    /// The pixel of a local point, `None` behind the camera.
    pub fn project(&self, p: V3) -> Option<Screen> {
        let (pos, r, u, f) = self.basis();
        let v = sub(p, pos);
        let depth = dot(v, f);
        if depth < self.near() {
            return None;
        }
        let k = self.focal() / depth;
        Some(Screen {
            x: self.size.0 / 2.0 + dot(v, r) * k,
            y: self.size.1 / 2.0 - dot(v, u) * k,
            depth,
        })
    }

    /// The local east and north where the ray through pixel `(x, y)` meets
    /// the plane `up` metres above the centre's ground; `None` when the ray
    /// does not go down to it (above the horizon).
    pub fn ground_at(&self, x: f64, y: f64, up: f64) -> Option<(f64, f64)> {
        let (pos, ray) = self.ray(x, y);
        if ray[2] >= -1e-9 {
            return None;
        }
        let t = (up - pos[2]) / ray[2];
        (t > 0.0).then(|| (pos[0] + ray[0] * t, pos[1] + ray[1] * t))
    }

    /// Where the ray through pixel `(x, y)` starts, and which way it goes
    /// (not of unit length).
    pub fn ray(&self, x: f64, y: f64) -> (V3, V3) {
        let (pos, r, u, f) = self.basis();
        let k = 1.0 / self.focal();
        let dx = (x - self.size.0 / 2.0) * k;
        let dy = -(y - self.size.1 / 2.0) * k;
        (
            pos,
            [
                f[0] + r[0] * dx + u[0] * dy,
                f[1] + r[1] * dx + u[1] * dy,
                f[2] + r[2] * dx + u[2] * dy,
            ],
        )
    }

    /// The east and north where the ray through pixel `(x, y)` meets the
    /// plane `up` metres above the centre's ground, or, for a ray that does
    /// not go down to it, the point `reach` metres out along it on the level.
    pub fn ground_or_reach(&self, x: f64, y: f64, up: f64, reach: f64) -> (f64, f64) {
        if let Some(hit) = self.ground_at(x, y, up) {
            return hit;
        }
        let (pos, ray) = self.ray(x, y);
        let flat = (ray[0] * ray[0] + ray[1] * ray[1]).sqrt();
        if flat < 1e-9 {
            let b = self.bearing.to_radians();
            return (pos[0] + b.sin() * reach, pos[1] + b.cos() * reach);
        }
        (pos[0] + ray[0] / flat * reach, pos[1] + ray[1] / flat * reach)
    }

    /// Moves the centre so the ground that was under pixel `from` is under
    /// pixel `to`: a drag on the map.
    pub fn pan(&mut self, from: (f64, f64), to: (f64, f64)) {
        if let (Some(a), Some(b)) = (self.ground_at(from.0, from.1, 0.0), self.ground_at(to.0, to.1, 0.0)) {
            self.set_centre(self.geo_of(a.0 - b.0, a.1 - b.1));
        }
    }

    /// Moves the centre, wrapping the longitude and keeping to the map.
    pub fn set_centre(&mut self, (lng, lat): (f64, f64)) {
        self.lng = wrap_lng(lng);
        self.lat = lat.clamp(-MAX_LAT, MAX_LAT);
    }

    /// Sets the zoom so the ground under pixel `(x, y)` stays under it: the
    /// wheel zooms to the pointer, as MapLibre's scroll zoom does.
    pub fn zoom_at(&mut self, x: f64, y: f64, zoom: f64) {
        let before = self.ground_at(x, y, 0.0);
        self.zoom = zoom;
        if let (Some(a), Some(b)) = (before, self.ground_at(x, y, 0.0)) {
            self.set_centre(self.geo_of(a.0 - b.0, a.1 - b.1));
        }
    }

    /// Lowers the tilt, a degree at a time, until the camera is `margin`
    /// metres above the ground under it. `ground` answers the height above
    /// sea level at a longitude and latitude, `None` where it is not known.
    pub fn keep_above(&mut self, ground: impl Fn(f64, f64) -> Option<f64>, margin: f64) {
        if self.fly.is_some() {
            return;
        }
        for _ in 0..=MAX_PITCH as usize {
            let (pos, ..) = self.basis();
            let (lng, lat) = self.geo_of(pos[0], pos[1]);
            match ground(lng, lat) {
                Some(h) if pos[2] + self.ground < h + margin && self.pitch > 0.0 => {
                    self.pitch = (self.pitch - 1.0).max(0.0);
                }
                _ => return,
            }
        }
    }

    /// Whether every number of the camera is one it can draw from: finite,
    /// the zoom and the tilt in range, the ground on Earth, the view not empty.
    pub fn is_sane(&self) -> bool {
        [
            self.lng,
            self.lat,
            self.zoom,
            self.pitch,
            self.bearing,
            self.size.0,
            self.size.1,
            self.ground,
        ]
        .iter()
        .all(|v| v.is_finite())
            && (MIN_ZOOM - 1.0..=30.0).contains(&self.zoom)
            && (0.0..=self.max_pitch()).contains(&self.pitch)
            && self.lat.abs() <= MAX_LAT
            && self.lng.abs() <= 180.0
            && (-12_000.0..=12_000.0).contains(&self.ground)
            && self.size.0 > 0.0
            && self.size.1 > 0.0
    }

    /// Brings finite values that are out of range back into it: the tilt,
    /// the zoom, the latitude, the longitude and the ground. What is not
    /// finite stays so, for `is_sane` to see.
    pub fn clamp(&mut self) {
        self.pitch = self.pitch.clamp(0.0, self.max_pitch());
        self.zoom = self.zoom.clamp(MIN_ZOOM - 1.0, 30.0);
        self.lat = self.lat.clamp(-MAX_LAT, MAX_LAT);
        if self.lng.is_finite() {
            self.lng = wrap_lng(self.lng);
        }
        self.ground = self.ground.clamp(-12_000.0, 12_000.0);
        self.bearing = self.bearing.rem_euclid(360.0);
    }

    /// Turns by `dx` px and tilts by `dy` px of a right drag.
    pub fn turn(&mut self, dx: f64, dy: f64) {
        self.bearing = (self.bearing + dx * 0.4).rem_euclid(360.0);
        self.pitch = (self.pitch - dy * 0.25).clamp(0.0, self.max_pitch());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cam(pitch: f64, bearing: f64) -> Camera {
        Camera {
            lng: 11.64,
            lat: 48.08,
            zoom: 16.0,
            pitch,
            bearing,
            size: (800.0, 600.0),
            ground: 500.0,
            fly: None,
        }
    }

    #[test]
    fn the_matrix_lands_where_project_does() {
        for (pitch, bearing) in [(0.0, 0.0), (60.0, 0.0), (45.0, 200.0), (80.0, 90.0)] {
            let c = cam(pitch, bearing);
            let m = c.view_projection();
            for p in [[0.0, 0.0, 0.0], [120.0, -300.0, 40.0], [-80.0, 150.0, -20.0]] {
                let Some(s) = c.project(p) else { continue };
                let v = |i: usize| (0..3).map(|k| f64::from(m[k * 4 + i]) * p[k]).sum::<f64>() + f64::from(m[12 + i]);
                let (x, y, z, w) = (v(0), v(1), v(2), v(3));
                let (nx, ny, nz) = (x / w, y / w, z / w);
                let sx = (nx + 1.0) / 2.0 * c.size.0;
                let sy = (1.0 - ny) / 2.0 * c.size.1;
                assert!(
                    (sx - s.x).abs() < 0.05 && (sy - s.y).abs() < 0.05,
                    "{pitch} {bearing} {p:?}"
                );
                assert!((-1.0..=1.0).contains(&nz), "inside the depth range");
            }
        }
    }

    #[test]
    fn the_mercator_round_trip() {
        let (x, y) = mercator(11.64, 48.08);
        let (lng, lat) = unmercator(x, y);
        assert!((lng - 11.64).abs() < 1e-9 && (lat - 48.08).abs() < 1e-9);
    }

    #[test]
    fn the_centre_is_the_middle_of_the_view() {
        for pitch in [0.0, 60.0] {
            let s = cam(pitch, 0.0).project([0.0, 0.0, 0.0]).unwrap();
            assert!((s.x - 400.0).abs() < 1e-6 && (s.y - 300.0).abs() < 1e-6);
        }
    }

    #[test]
    fn a_flat_view_has_the_metres_per_pixel_of_the_flat_map() {
        let c = cam(0.0, 0.0);
        let mpp = metres_per_pixel(c.lat, c.zoom);
        let s = c.project([100.0, 0.0, 0.0]).unwrap();
        assert!((s.x - 400.0 - 100.0 / mpp).abs() < 1e-6);
        let n = c.project([0.0, 100.0, 0.0]).unwrap();
        assert!(n.y < 300.0, "north is up");
    }

    #[test]
    fn the_bearing_turns_what_is_up() {
        let c = cam(0.0, 90.0);
        let e = c.project([100.0, 0.0, 0.0]).unwrap();
        assert!(e.y < 300.0 && (e.x - 400.0).abs() < 1e-6, "east is up facing east");
    }

    #[test]
    fn a_tilted_view_shows_the_far_ground_higher_and_smaller() {
        let c = cam(60.0, 0.0);
        let near = c.project([0.0, -100.0, 0.0]).unwrap();
        let far = c.project([0.0, 100.0, 0.0]).unwrap();
        assert!(far.y < near.y);
        let a = c.project([-50.0, 100.0, 0.0]).unwrap();
        let b = c.project([50.0, 100.0, 0.0]).unwrap();
        let a2 = c.project([-50.0, -100.0, 0.0]).unwrap();
        let b2 = c.project([50.0, -100.0, 0.0]).unwrap();
        assert!(b.x - a.x < b2.x - a2.x);
    }

    #[test]
    fn height_lifts_a_point() {
        let c = cam(60.0, 0.0);
        let low = c.project([0.0, 0.0, 0.0]).unwrap();
        let high = c.project([0.0, 0.0, 100.0]).unwrap();
        assert!(high.y < low.y);
    }

    #[test]
    fn a_pixel_goes_back_to_the_ground() {
        let c = cam(60.0, 30.0);
        let p = [120.0, -40.0, 0.0];
        let s = c.project(p).unwrap();
        let (e, n) = c.ground_at(s.x, s.y, 0.0).unwrap();
        assert!((e - p[0]).abs() < 1e-6 && (n - p[1]).abs() < 1e-6);
        assert!(
            cam(80.0, 0.0).ground_at(400.0, 0.0, 0.0).is_none(),
            "the sky has no ground"
        );
    }

    #[test]
    fn a_drag_keeps_the_ground_under_the_pointer() {
        let mut c = cam(60.0, 20.0);
        let before = c.ground_at(500.0, 400.0, 0.0).map(|(e, n)| c.geo_of(e, n)).unwrap();
        c.pan((500.0, 400.0), (450.0, 380.0));
        let (e, n) = c.ground_at(450.0, 380.0, 0.0).unwrap();
        let after = c.geo_of(e, n);
        assert!((before.0 - after.0).abs() < 1e-7 && (before.1 - after.1).abs() < 1e-7);
    }

    #[test]
    fn a_box_is_seen_unless_it_is_all_on_one_side() {
        let c = cam(60.0, 0.0);
        let around = |e: f64, n: f64, half: f64| {
            [
                [e - half, n - half, 0.0],
                [e + half, n - half, 0.0],
                [e + half, n + half, 0.0],
                [e - half, n + half, 0.0],
            ]
        };
        assert!(c.sees(&around(0.0, 0.0, 50.0)), "the centre");
        assert!(c.sees(&around(0.0, 0.0, 1e6)), "a box with the whole view inside it");
        assert!(!c.sees(&around(0.0, -1e5, 100.0)), "far behind the camera");
        assert!(!c.sees(&around(1e5, 0.0, 100.0)), "far to the right");
        assert!(!c.sees(&around(-1e5, 0.0, 100.0)), "far to the left");
        assert!(!c.sees(&around(0.0, 1e6, 100.0)), "far beyond the top of the view");
        let down = cam(0.0, 0.0);
        assert!(!down.sees(&around(1e5, 0.0, 100.0)));
    }

    #[test]
    fn a_drag_across_the_antimeridian_wraps_the_longitude() {
        let mut c = cam(0.0, 0.0);
        c.lng = 179.99;
        c.zoom = 8.0;
        c.pan((600.0, 300.0), (200.0, 300.0));
        assert!(c.lng < 0.0 && c.lng > -180.0, "wrapped to the west side: {}", c.lng);
        assert_eq!(wrap_lng(190.0), -170.0);
        assert_eq!(wrap_lng(-190.0), 170.0);
        assert_eq!(wrap_lng(180.0), -180.0);
        let near = c.local_of(179.995, c.lat, 0.0);
        assert!(
            near[0].abs() < 400_000.0,
            "the place across the line is close: {}",
            near[0]
        );
    }

    #[test]
    fn the_centre_stays_on_the_map() {
        let mut c = cam(0.0, 0.0);
        c.set_centre((10.0, 89.9));
        assert_eq!(c.lat, MAX_LAT);
        c.set_centre((10.0, -120.0));
        assert_eq!(c.lat, -MAX_LAT);
    }

    #[test]
    fn the_wheel_zooms_to_the_pointer() {
        let mut c = cam(60.0, 20.0);
        let at = (560.0, 420.0);
        let before = c.ground_at(at.0, at.1, 0.0).map(|(e, n)| c.geo_of(e, n)).unwrap();
        c.zoom_at(at.0, at.1, c.zoom + 1.5);
        let after = c.ground_at(at.0, at.1, 0.0).map(|(e, n)| c.geo_of(e, n)).unwrap();
        assert!((before.0 - after.0).abs() < 1e-7 && (before.1 - after.1).abs() < 1e-7);
        assert_eq!(c.zoom, 17.5);
        let mut m = cam(60.0, 0.0);
        let centre = (m.lng, m.lat);
        m.zoom_at(400.0, 300.0, 15.0);
        assert!((m.lng - centre.0).abs() < 1e-9 && (m.lat - centre.1).abs() < 1e-9);
    }

    #[test]
    fn the_camera_does_not_go_under_the_ground() {
        let mut c = cam(60.0, 0.0);
        c.zoom = 12.0;
        let cam_height = |c: &Camera| c.basis().0[2] + c.ground;
        let high = cam_height(&c) + 400.0;
        c.keep_above(|_, _| Some(high), 8.0);
        assert!(c.pitch < 60.0, "the tilt came down");
        assert!(cam_height(&c) >= high + 8.0 - 1e-6 || c.pitch == 0.0);
        let mut free = cam(60.0, 0.0);
        free.keep_above(|_, _| Some(0.0), 8.0);
        assert_eq!(free.pitch, 60.0, "open ground changes nothing");
        let mut unknown = cam(60.0, 0.0);
        unknown.keep_above(|_, _| None, 8.0);
        assert_eq!(unknown.pitch, 60.0, "no elevation, no change");
        let mut wall = cam(60.0, 0.0);
        wall.keep_above(|_, _| Some(1e9), 8.0);
        assert_eq!(wall.pitch, 0.0, "it stops at a top down view");
    }

    #[test]
    fn tilting_stays_between_flat_and_the_limit() {
        let mut c = cam(60.0, 0.0);
        c.turn(0.0, -1000.0);
        assert_eq!(c.pitch, MAX_PITCH);
        c.turn(0.0, 1000.0);
        assert_eq!(c.pitch, 0.0);
    }

    #[test]
    fn a_camera_out_of_range_is_clamped_and_one_not_finite_is_not() {
        let mut c = Camera {
            pitch: 82.0,
            zoom: 40.0,
            lng: 190.0,
            ground: 1e9,
            ..cam(60.0, 0.0)
        };
        c.clamp();
        assert!(c.is_sane(), "{c:?}");
        assert_eq!((c.pitch, c.zoom, c.ground), (MAX_PITCH, 30.0, 12_000.0));
        assert!((c.lng + 170.0).abs() < 1e-9);
        let mut n = Camera {
            zoom: f64::NAN,
            ..cam(60.0, 0.0)
        };
        n.clamp();
        assert!(!n.is_sane());
    }

    #[test]
    fn a_camera_with_a_number_it_cannot_draw_from_is_not_sane() {
        assert!(cam(60.0, 0.0).is_sane());
        for broken in [
            Camera {
                zoom: f64::NAN,
                ..cam(60.0, 0.0)
            },
            Camera {
                lng: f64::INFINITY,
                ..cam(60.0, 0.0)
            },
            Camera {
                ground: 1e9,
                ..cam(60.0, 0.0)
            },
            Camera {
                pitch: 80.0,
                ..cam(60.0, 0.0)
            },
            Camera {
                size: (0.0, 600.0),
                ..cam(60.0, 0.0)
            },
            Camera {
                zoom: 40.0,
                ..cam(60.0, 0.0)
            },
        ] {
            assert!(!broken.is_sane(), "{broken:?}");
        }
    }
}
