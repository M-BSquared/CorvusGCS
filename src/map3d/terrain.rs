//! Elevation for the 3D map: the RGB packed height tiles of the backend's
//! `terrain` sources, read as the web map reads them (`python/src/js/map.js`
//! `terrainFor`, `decodeDemPixel`).
//!
//! The tiles come through `/api/tiles/<dem>/z/x/y.png` like every map tile,
//! so the backend's cache serves them offline. An operator's own model
//! (GeoTIFF, XYZ) is served as the same tiles, which is why nothing here
//! reads those files.

use std::sync::Arc;

use eframe::egui;
use serde_json::Value;

use crate::map3d::tile_cache::{Key, TileCache};
use crate::net::http::Server;

/// How a height is packed into a pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Encoding {
    Terrarium,
    Mapbox,
}

/// One elevation model of `terrain` in `/api/tiles/sources`.
#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub encoding: Encoding,
    pub maxzoom: u8,
    pub usable: bool,
    pub attribution: String,
    /// An operator's model that holds what stands on the ground (a DOM):
    /// buildings and trees in it are flattened where the map draws its own.
    /// One the import could not classify counts as one.
    pub surface: bool,
}

/// The models the backend lists.
pub fn catalogue(sources: &Value) -> Vec<Spec> {
    sources
        .get("terrain")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|d| {
                    let s = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                    let id = s("id");
                    if id.is_empty() {
                        return None;
                    }
                    let flag = |k: &str| d.get(k).and_then(Value::as_bool).unwrap_or(false);
                    Some(Spec {
                        label: s("label"),
                        provider: s("provider"),
                        encoding: if s("encoding") == "mapbox" {
                            Encoding::Mapbox
                        } else {
                            Encoding::Terrarium
                        },
                        maxzoom: d.get("maxzoom").and_then(Value::as_u64).unwrap_or(15) as u8,
                        usable: !flag("token_required") || flag("token_set"),
                        attribution: s("attribution"),
                        surface: s("provider") == "custom" && s("kind") != "terrain",
                        id,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `terrainFor`: the operator's pick, else the model of the map service in
/// use, else the preferred one, else the default.
pub fn choose(sources: &Value, provider: &str, choice: Option<&str>) -> Option<Spec> {
    let list = catalogue(sources);
    let id_of = |k: &str| sources.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let default = id_of("default_terrain");
    let preferred = id_of("preferred_terrain");
    let fallback = list.iter().find(|d| d.id == default).or(list.first()).cloned();
    if let Some(c) = choice.filter(|c| *c != "auto") {
        if let Some(d) = list.iter().find(|d| d.id == c && d.usable) {
            return Some(d.clone());
        }
    }
    if let Some(own) = list
        .iter()
        .find(|d| Some(&d.id) != fallback.as_ref().map(|f| &f.id) && d.provider == provider && d.usable)
    {
        return Some(own.clone());
    }
    match list.iter().find(|d| d.id == preferred && d.usable) {
        Some(p) => Some(p.clone()),
        None => fallback,
    }
}

/// The rows of the 3D panel's elevation list: `auto` with what it lands on,
/// then the usable models with the preferred one first.
pub fn options(sources: &Value, provider: &str) -> Vec<(String, String)> {
    let list = catalogue(sources);
    if list.is_empty() {
        return Vec::new();
    }
    let preferred = sources.get("preferred_terrain").and_then(Value::as_str).unwrap_or("");
    let auto = choose(sources, provider, None)
        .map(|d| format!("Automatic ({})", if d.label.is_empty() { &d.id } else { &d.label }))
        .unwrap_or_else(|| "Automatic".to_string());
    let mut usable: Vec<&Spec> = list.iter().filter(|d| d.usable).collect();
    usable.sort_by_key(|d| d.id != preferred);
    std::iter::once(("auto".to_string(), auto))
        .chain(usable.into_iter().map(|d| {
            (
                d.id.clone(),
                if d.label.is_empty() {
                    d.id.clone()
                } else {
                    d.label.clone()
                },
            )
        }))
        .collect()
}

/// Metres above sea level of one pixel.
pub fn decode_pixel(enc: Encoding, r: u8, g: u8, b: u8) -> f32 {
    let (r, g, b) = (r as f32, g as f32, b as f32);
    match enc {
        Encoding::Terrarium => r * 256.0 + g + b / 256.0 - 32768.0,
        Encoding::Mapbox => -10000.0 + (r * 65536.0 + g * 256.0 + b) * 0.1,
    }
}

/// One elevation tile.
pub struct DemTile {
    size: usize,
    heights: Vec<f32>,
}

impl DemTile {
    /// A tile of known heights, row by row, for tests.
    #[cfg(test)]
    pub fn from_heights(size: usize, heights: Vec<f32>) -> DemTile {
        assert_eq!(heights.len(), size * size);
        DemTile { size, heights }
    }

    pub fn decode(bytes: &[u8], enc: Encoding) -> Option<DemTile> {
        let img = image::load_from_memory(bytes).ok()?.to_rgb8();
        let (w, h) = (img.width() as usize, img.height() as usize);
        if w != h || w < 2 {
            return None;
        }
        let heights = img.pixels().map(|p| decode_pixel(enc, p[0], p[1], p[2])).collect();
        Some(DemTile { size: w, heights })
    }

    /// What the tile holds in memory.
    pub fn bytes(&self) -> usize {
        self.heights.len() * std::mem::size_of::<f32>()
    }

    /// The height at `(u, v)` over the tile, each in 0 to 1, bilinear.
    pub fn sample(&self, u: f64, v: f64) -> f32 {
        let max = (self.size - 1) as f64;
        let (x, y) = (u.clamp(0.0, 1.0) * max, v.clamp(0.0, 1.0) * max);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.size - 1), (y0 + 1).min(self.size - 1));
        let (fx, fy) = ((x - x0 as f64) as f32, (y - y0 as f64) as f32);
        let at = |x: usize, y: usize| self.heights[y * self.size + x];
        let top = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
        let bottom = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
        top * (1.0 - fy) + bottom * fy
    }
}

/// Zooms between a leaf of the ground mesh and the elevation tile it reads:
/// 256 pixels over 32 cells is `2^3` leaves a side.
pub const LEAF_LEVELS: u8 = 3;

/// The tile a leaf `(z, x, y)` reads, `(z, x, y)` of it, and the part of that
/// tile the leaf covers: `(fx, fy, size)` in 0 to 1.
pub fn leaf_part(z: u8, x: u32, y: u32) -> ((u8, u32, u32), (f64, f64, f64)) {
    let d = LEAF_LEVELS.min(z);
    let n = f64::from(1u32 << d);
    let mask = (1u32 << d) - 1;
    (
        (z - d, x >> d, y >> d),
        (f64::from(x & mask) / n, f64::from(y & mask) / n, 1.0 / n),
    )
}

/// Decoded elevation held at most, in bytes (a 256 pixel tile is a quarter megabyte).
pub const DEM_BYTES: usize = 48 << 20;

/// The elevation model in use and its tiles.
pub struct Terrain {
    pub spec: Spec,
    cache: TileCache<DemTile>,
}

impl Terrain {
    pub fn new(ctx: &egui::Context, server: &Server, spec: Spec) -> Terrain {
        let enc = spec.encoding;
        Terrain {
            cache: TileCache::weighed(ctx, server, 240, DemTile::bytes, DEM_BYTES, move |b| {
                DemTile::decode(b, enc)
            }),
            spec,
        }
    }

    /// The tile for `(z, x, y)` or the nearest ancestor that is here, with
    /// the part of it that tile covers as `(u0, v0, size)`. The tile asked
    /// for is queued when it is not.
    pub fn tile_for(&self, z: u8, x: u32, y: u32) -> Option<(Arc<DemTile>, (f64, f64, f64))> {
        let top = z.min(self.spec.maxzoom);
        let (x, y) = (x >> (z - top), y >> (z - top));
        let coarse = top.min(3);
        for d in 0..=top.min(12) {
            let key: Key = (self.spec.id.clone(), top - d, x >> d, y >> d);
            let found = if d == 0 || d == coarse {
                self.cache.get(&key)
            } else {
                self.cache.peek(&key)
            };
            if let Some(t) = found {
                let n = (1u64 << d) as f64;
                let (fx, fy) = ((x & ((1 << d) - 1)) as f64, (y & ((1 << d) - 1)) as f64);
                return Some((t, (fx / n, fy / n, 1.0 / n)));
            }
        }
        None
    }

    /// The elevation for a leaf of the ground mesh at zoom `z`, as
    /// `(tile, (u0, v0, size))`: the part of the tile the leaf covers. A leaf
    /// has `GRID` cells a side, and a tile 256 pixels, so a tile
    /// `LEAF_LEVELS` zooms up gives one pixel a cell and is the one asked for.
    pub fn tile_for_leaf(&self, z: u8, x: u32, y: u32) -> Option<(Arc<DemTile>, (f64, f64, f64))> {
        let ((zz, tx, ty), (fx, fy, s)) = leaf_part(z, x, y);
        let (tile, (u0, v0, size)) = self.tile_for(zz, tx, ty)?;
        Some((tile, (u0 + fx * size, v0 + fy * size, s * size)))
    }

    /// The ground height at a position, from what is loaded at about `zoom`.
    pub fn height_at(&self, lng: f64, lat: f64, zoom: f64) -> Option<f64> {
        let z = (zoom.round() as i64).clamp(0, self.spec.maxzoom as i64) as u8;
        let (mx, my) = crate::map3d::camera::mercator(lng, lat);
        let world = 2.0 * std::f64::consts::PI * crate::map3d::camera::R;
        let n = (1u64 << z) as f64;
        let (fx, fy) = ((mx + world / 2.0) / world * n, (world / 2.0 - my) / world * n);
        let (tx, ty) = (fx.floor().max(0.0) as u32, fy.floor().max(0.0) as u32);
        let (tile, (u0, v0, size)) = self.tile_for(z, tx, ty)?;
        Some(tile.sample(u0 + (fx - tx as f64) * size, v0 + (fy - ty as f64) * size) as f64)
    }

    /// The ground height at a position from the tile of zoom `zoom` itself,
    /// `None` while that tile is not here. A coarser ancestor is not an
    /// answer: a building placed by one would stay at the wrong height when
    /// the real tile arrives.
    #[cfg(test)]
    pub fn exact_height_at(&self, lng: f64, lat: f64, zoom: u8) -> Option<f64> {
        self.height_of_tile(lng, lat, zoom, true)
    }

    /// The ground height at a position from the finest tile that is here,
    /// from the model's last zoom down to `zoom`, else as `height_at` reads
    /// it at `zoom`. Only `zoom` is ever asked for: the finer tiles are
    /// the ones the ground mesh close to the camera brought in, so what
    /// stands on the ground follows the ground as it is drawn there.
    pub fn finest_height_at(&self, lng: f64, lat: f64, zoom: u8) -> Option<f64> {
        let top = self.spec.maxzoom;
        ((zoom.min(top) + 1)..=top)
            .rev()
            .find_map(|z| self.height_of_tile(lng, lat, z, false))
            .or_else(|| self.height_at(lng, lat, f64::from(zoom)))
    }

    /// The height from the tile of zoom `zoom` under a position, asked for
    /// when `ask` and it is not here.
    fn height_of_tile(&self, lng: f64, lat: f64, zoom: u8, ask: bool) -> Option<f64> {
        let z = zoom.min(self.spec.maxzoom);
        let (mx, my) = crate::map3d::camera::mercator(lng, lat);
        let world = 2.0 * std::f64::consts::PI * crate::map3d::camera::R;
        let n = (1u64 << z) as f64;
        let (fx, fy) = ((mx + world / 2.0) / world * n, (world / 2.0 - my) / world * n);
        let (tx, ty) = (fx.floor().max(0.0) as u32, fy.floor().max(0.0) as u32);
        let key: Key = (self.spec.id.clone(), z, tx, ty);
        let tile = if ask {
            self.cache.get(&key)?
        } else {
            self.cache.peek(&key)?
        };
        Some(tile.sample(fx - tx as f64, fy - ty as f64) as f64)
    }

    /// What `finest_height_at` reads over tile `(z, x, y)`: every tile here
    /// from zoom `z` to the model's last, else the ancestor it falls back
    /// to, as one number. Two equal answers read the same heights, so what
    /// stands on that ground is made again only when this moves, not each
    /// time elevation arrives somewhere else. Nothing is queued or kept.
    pub fn signature(&self, z: u8, x: u32, y: u32) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.spec.id.hash(&mut h);
        let top = self.spec.maxzoom;
        let z = z.min(top);
        // Past three zooms finer a cell is 64 tiles and more: those deeper
        // still are counted by the ones at the third.
        for zz in z..=top.min(z.saturating_add(3)) {
            let d = zz - z;
            let (x0, y0) = (x << d, y << d);
            for ty in y0..y0 + (1 << d) {
                for tx in x0..x0 + (1 << d) {
                    if let Some(t) = self.cache.probe(&(self.spec.id.clone(), zz, tx, ty)) {
                        (zz, tx, ty, Arc::as_ptr(&t) as usize).hash(&mut h);
                    }
                }
            }
        }
        for d in 1..=z.min(12) {
            if let Some(t) = self.cache.probe(&(self.spec.id.clone(), z - d, x >> d, y >> d)) {
                (z - d, Arc::as_ptr(&t) as usize).hash(&mut h);
                break;
            }
        }
        h.finish()
    }

    /// Moves on whenever elevation arrives or is dropped.
    pub fn generation(&self) -> u64 {
        self.cache.generation()
    }

    /// The pass the views draw now (`TileCache::begin_pass`).
    pub fn begin_pass(&self, pass: u64) {
        self.cache.begin_pass(pass);
    }

    /// Drops every elevation tile held.
    pub fn clear(&self) {
        self.cache.clear();
    }

    pub fn trim(&self) {
        self.cache.trim();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sources() -> Value {
        json!({
            "default_terrain": "terrain",
            "preferred_terrain": "copernicus",
            "terrain": [
                {"id": "terrain", "provider": "terrain", "encoding": "terrarium", "maxzoom": 15},
                {"id": "copernicus", "provider": "copernicus", "encoding": "terrarium", "maxzoom": 17},
                {"id": "mapbox_terrain", "provider": "mapbox", "encoding": "mapbox", "maxzoom": 15,
                 "token_required": true, "token_set": false},
                {"id": "mapbox_ok", "provider": "mapbox", "encoding": "mapbox", "maxzoom": 15,
                 "token_required": true, "token_set": true}
            ]
        })
    }

    #[test]
    fn the_panel_lists_automatic_first_then_the_usable_models() {
        let o = options(&sources(), "esri");
        let ids: Vec<&str> = o.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(ids, ["auto", "copernicus", "terrain", "mapbox_ok"]);
        assert!(o[0].1.starts_with("Automatic (") && o[0].1.ends_with(')'));
        assert!(options(&json!({}), "esri").is_empty());
    }

    #[test]
    fn heights_are_unpacked_as_the_web_unpacks_them() {
        assert_eq!(decode_pixel(Encoding::Terrarium, 128, 0, 0), 0.0);
        assert_eq!(
            decode_pixel(Encoding::Terrarium, 130, 100, 128),
            2.0 * 256.0 + 100.0 + 0.5
        );
        let m = decode_pixel(Encoding::Mapbox, 1, 134, 160);
        assert!((m - (-10000.0 + (65536.0 + 134.0 * 256.0 + 160.0) * 0.1)).abs() < 1e-3);
    }

    #[test]
    fn the_model_is_chosen_like_terrain_for() {
        let s = sources();
        assert_eq!(choose(&s, "esri", None).unwrap().id, "copernicus", "the preferred one");
        assert_eq!(
            choose(&s, "mapbox", None).unwrap().id,
            "mapbox_ok",
            "the service's own, with its key"
        );
        assert_eq!(
            choose(&s, "esri", Some("terrain")).unwrap().id,
            "terrain",
            "the operator's pick"
        );
        assert_eq!(
            choose(&s, "esri", Some("mapbox_terrain")).unwrap().id,
            "copernicus",
            "a pick without a key"
        );
        assert_eq!(choose(&s, "esri", Some("auto")).unwrap().id, "copernicus");
        let only = json!({"default_terrain": "terrain", "terrain": [{"id": "terrain", "provider": "terrain"}]});
        assert_eq!(choose(&only, "esri", None).unwrap().id, "terrain");
        assert!(choose(&json!({}), "esri", None).is_none());
    }

    #[test]
    fn a_leaf_reads_the_tile_that_gives_it_a_pixel_a_cell() {
        assert_eq!(
            leaf_part(12, 2185, 1420),
            ((9, 273, 177), (1.0 / 8.0, 4.0 / 8.0, 1.0 / 8.0))
        );
        let (tile, (fx, fy, s)) = leaf_part(2, 3, 1);
        assert_eq!(tile, (0, 0, 0), "near the top of the pyramid it is the world tile");
        assert_eq!((fx, fy, s), (0.75, 0.25, 0.25));
        let ((z, ..), (.., s)) = leaf_part(0, 0, 0);
        assert_eq!((z, s), (0, 1.0));
    }

    #[test]
    fn a_tile_is_sampled_between_its_pixels() {
        let t = DemTile {
            size: 2,
            heights: vec![0.0, 10.0, 20.0, 30.0],
        };
        assert_eq!(t.sample(0.0, 0.0), 0.0);
        assert_eq!(t.sample(1.0, 1.0), 30.0);
        assert_eq!(t.sample(0.5, 0.5), 15.0);
        assert_eq!(t.sample(2.0, -1.0), 10.0, "outside is clamped");
    }

    fn spec(maxzoom: u8) -> Spec {
        Spec {
            id: "dem_0123456789".into(),
            label: "Own".into(),
            provider: "custom".into(),
            encoding: Encoding::Terrarium,
            maxzoom,
            usable: true,
            attribution: String::new(),
            surface: true,
        }
    }

    /// A backend whose elevation tile at zoom z is 100 z metres everywhere,
    /// and the paths it was asked for.
    fn backend() -> (Server, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Server::local(listener.local_addr().unwrap().port());
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        std::thread::spawn(move || {
            while let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let z: u32 = path.split('/').nth(4).and_then(|z| z.parse().ok()).unwrap_or(0);
                log.lock().unwrap().push(path);
                let v = (100 * z) as f32 + 32768.0;
                let (r, g) = ((v / 256.0).floor() as u8, (v % 256.0) as u8);
                let img = image::RgbImage::from_pixel(4, 4, image::Rgb([r, g, 0]));
                let mut png = Vec::new();
                img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .unwrap();
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        png.len()
                    )
                    .as_bytes(),
                );
                let _ = s.write_all(&png);
            }
        });
        (server, asked)
    }

    fn near(a: Option<f64>, b: f64) -> bool {
        a.is_some_and(|a| (a - b).abs() < 0.01)
    }

    fn wait_for(f: impl Fn() -> Option<f64>) -> f64 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(h) = f() {
                return h;
            }
            assert!(std::time::Instant::now() < deadline, "the tile did not come");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn a_cell_signature_moves_only_with_the_elevation_under_it() {
        let server = Server::local(9);
        let t = Terrain::new(&egui::Context::default(), &server, spec(18));
        let flat = || DemTile::from_heights(2, vec![500.0; 4]);
        let id = t.spec.id.clone();
        let (x, y) = (17443u32, 11379u32);
        let empty = t.signature(15, x, y);
        t.cache.insert_ready((id.clone(), 15, x + 5, y), flat());
        t.cache.insert_ready((id.clone(), 17, (x + 5) * 4, y * 4), flat());
        assert_eq!(t.signature(15, x, y), empty, "elevation next door changes nothing here");
        t.cache.insert_ready((id.clone(), 12, x >> 3, y >> 3), flat());
        let coarse = t.signature(15, x, y);
        assert_ne!(coarse, empty, "the ancestor it falls back to");
        t.cache.insert_ready((id.clone(), 17, x * 4 + 3, y * 4 + 1), flat());
        let fine = t.signature(15, x, y);
        assert_ne!(fine, coarse, "a finer tile inside the cell");
        assert_eq!(t.signature(15, x, y), fine, "the same tiles, the same answer");
        assert!(t.cache.queued().is_empty(), "looking asks for nothing");
    }

    #[test]
    fn the_finest_tile_here_is_read_and_no_finer_one_is_asked_for() {
        let (server, asked) = backend();
        let t = Terrain::new(&egui::Context::default(), &server, spec(18));
        let (lng, lat) = (11.6385, 48.0795);
        assert!(near(Some(wait_for(|| t.finest_height_at(lng, lat, 15))), 1500.0));
        let zoom_of = |p: &String| p.split('/').nth(4).and_then(|z| z.parse::<u8>().ok()).unwrap_or(99);
        assert!(
            asked.lock().unwrap().iter().all(|p| zoom_of(p) <= 15),
            "nothing finer than the zoom asked for is fetched: {:?}",
            asked.lock().unwrap()
        );
        assert!(near(Some(wait_for(|| t.exact_height_at(lng, lat, 18))), 1800.0));
        assert!(
            near(t.finest_height_at(lng, lat, 15), 1800.0),
            "the finer tile, once here"
        );
        assert!(
            near(t.finest_height_at(lng, lat, 30), 1800.0),
            "past the last zoom is the last zoom"
        );
        let coarse = Terrain::new(&egui::Context::default(), &server, spec(15));
        assert!(near(Some(wait_for(|| coarse.finest_height_at(lng, lat, 15))), 1500.0));
    }
}
