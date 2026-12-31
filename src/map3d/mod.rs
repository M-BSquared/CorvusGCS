//! The 3D map: the ground as a quadtree of web mercator tiles seen through a
//! tilted camera, the base layer draped on it, the aircraft, home and the
//! flown track in the air above it (`python/src/js/map.js` 3D mode). See "The 3D
//! map" in the README for how it is built and why.

pub mod buildings;
pub mod camera;
pub mod fly;
pub mod gpu;
mod overlays;
pub mod panel;
pub mod ribbon;
pub mod terrain;
pub mod tile_cache;
mod trail;
pub mod trees;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use eframe::egui::{self, Color32, Mesh, Pos2, Rect, Stroke, Vec2};
use eframe::egui_glow;

use crate::data::track::Track;
use crate::map3d::buildings::Building;
use crate::map3d::camera::{Camera, V3};
use crate::map3d::gpu::{MeshData, Scene, FLOATS};
use crate::map3d::terrain::{DemTile, Terrain};
use crate::map3d::tile_cache::{Key, TileCache};
use crate::map3d::trees::Tree;
use crate::net::bg::Pending;
use crate::net::http;
use crate::net::http::Server;

/// A leaf is split while it would cover more than this many pixels.
const SPLIT_PX: f64 = 230.0;
/// Quads per side of a leaf.
const GRID: usize = 32;
const MAX_LEAVES: usize = 600;
/// The deepest a leaf goes whatever the elevation model: 22 is a leaf of
/// about 6 m with cells of 20 cm in central Europe.
const DEEPEST_LEAF: u8 = 22;
/// Leaf meshes built in one frame at most; the rest wait for the next, nearest first.
const MESH_BUILDS_PER_FRAME: usize = 40;
/// Milliseconds of one frame the leaf meshes may take; the rest wait.
const MESH_BUILD_MS: u128 = 8;
/// The highest ground a leaf may have, in metres above sea level, for knowing
/// whether it is in view before its elevation is here.
const HIGHEST_GROUND: f64 = 5000.0;
/// Heights over the view centre's ground, in metres, the ground box also reaches to.
const RELIEF: [f64; 2] = [-600.0, 2500.0];
/// How far above the ground under it the camera is kept, in metres.
/// The tilt takes 500 ms (`TILT_MS`).
pub(crate) const TILT_S: f64 = 0.5;
/// The elevation zoom things standing on the ground (buildings, lines, the
/// aircraft) are placed by at least; finer tiles the ground mesh has brought
/// in are read first (`Terrain::finest_height_at`), so a line is not sunk
/// into a roof or a tree the mesh has and it does not.
const GROUND_ZOOM: f64 = 15.0;
const KEEP_ABOVE_GROUND: f64 = 8.0;
/// Milliseconds a frame may spend reading the ground under the flown track;
/// the rest of a long flight is read in the frames after.
const TRAIL_MS: u64 = 3;
/// Cells of buildings turned into a mesh in one frame at most; one cell is up
/// to a few thousand houses, and the rest wait their turn, nearest first.
const CELL_MESHES_PER_FRAME: usize = 2;
/// Buildings are drawn this many camera distances out, and never less than
/// `BUILDING_REACH_MIN` metres.
const BUILDING_REACH: f64 = 6.0;
const BUILDING_REACH_MIN: f64 = 800.0;
/// Metres out the flight view draws buildings and trees at most.
const FLY_BUILDING_REACH: f64 = 2500.0;
const TEXTURES: usize = 320;
const IMAGE_CACHE: usize = 400;
/// Decoded imagery held at most, in bytes: tiles are 256 pixels at four bytes,
/// but a source may serve larger ones, and a count alone would not hold then.
const IMAGE_BYTES: usize = 96 << 20;
/// Maximum decoded building or tree GeoJSON cells held in memory.
const FEATURE_CELL_BYTES: usize = 24 << 20;
const FEATURE_CELL_CAP: usize = 64;
/// `HILLSHADE_EXAGGERATION` of the web map, 0.35, to the letter; the shade is
/// painted into vertex colours here and not drawn as a layer.
const SHADE: f32 = 0.35;
/// Metres around a building outline where a surface model is taken down to
/// the street too: the model blurs a roof a pixel or two past its walls.
const FOOTING_MARGIN_M: f64 = 1.5;
/// `GROUND_COLOR`: what the ground is where its imagery has not come.
const GROUND_COLOR: [u8; 3] = [0x8B, 0x90, 0x81];
/// The light of MapLibre's hillshade: from 335 degrees, 45 above the ground.
const LIGHT: [f64; 3] = [-0.2989, 0.6409, std::f64::consts::FRAC_1_SQRT_2];

/// What the 3D view draws above the ground.
pub struct Layers3d<'a> {
    pub track: &'a Track,
    pub home: Option<(f64, f64)>,
    pub vehicle: Option<(f64, f64)>,
    pub heading: f32,
    /// The aircraft's height above the ground, in metres.
    pub height: f64,
    /// What the plugins draw.
    pub shapes: &'a [crate::plugins::shapes::Shape],
    /// The flown vehicle's own colour, and its track's: the theme's unless
    /// the operator chose one.
    pub vehicle_color: Color32,
    pub track_color: Color32,
    /// One colour per earlier flight, oldest first.
    pub past_colors: Vec<Color32>,
    /// A line at the height flown, above the track on the ground.
    pub in_air: bool,
    /// The flight in the colours of its speed, and their scale.
    pub by_speed: Option<(crate::map::SpeedFlight, crate::map::speed::Scale)>,
    /// How wide the flown track is drawn, 1 the normal width.
    pub track_width: f64,
    /// False while a marker drag owns the primary pointer so the camera does not pan underneath it.
    pub allow_pan: bool,
    /// The aircraft the flight view follows: the flown one, or a previewed plan.
    pub pose: Option<fly::Pose>,
    /// The units the flight view reads out in.
    pub units: crate::data::units::Units,
    /// Room the page's own controls keep at the top and the bottom of the
    /// view, in points: the readouts of the flight view stay between.
    pub room: (f32, f32),
}

/// What the pointer did to the camera this frame.
pub struct Input {
    pub dragged: bool,
    /// Where a press-and-release landed on the ground (longitude, latitude)
    /// and whether it was the right button.
    pub click: Option<([f64; 2], bool)>,
    /// Where a left press-and-release landed on the screen.
    pub press: Option<Pos2>,
    /// A right press-and-release, wherever it landed.
    pub secondary: bool,
    /// Where the pointer is, and whether it is over this map.
    pub hover: Option<Pos2>,
    pub over: bool,
}

/// What the 3D map says when this OpenGL cannot draw it.
pub fn failure_text(why: &str) -> String {
    crate::i18n::tr_fmt(FAILURE_TEXT, &[("a", why)])
}

impl Leaf {
    /// The column, counted from the main copy of the world's west edge.
    fn x_world(&self) -> f64 {
        f64::from(self.x) + f64::from(self.wrap) * 2f64.powi(i32::from(self.z))
    }
}

/// How long the ground waits for imagery before the map says it has none.
const OFFLINE_AFTER_MS: u64 = 2500;
const OFFLINE_TEXT: &str = "No map saved for this area. It is not available offline.";
const FAILURE_TEXT: &str = "The 3D map cannot draw on this OpenGL: {a}";

/// The base layer's tiles as a decoded image.
fn decode_image(bytes: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}

/// What a decoded tile image holds in memory.
fn image_bytes(image: &egui::ColorImage) -> usize {
    image.pixels.len() * std::mem::size_of::<egui::Color32>()
}

/// One tile of the ground to draw.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Leaf {
    z: u8,
    x: u32,
    y: u32,
    /// Which copy of the world it is in: -1 west of the antimeridian's far
    /// side, 0 the main one, 1 east of it.
    wrap: i32,
}

/// The 3D view's state.
pub struct Map3d {
    pub cam: Camera,
    source: String,
    max_zoom: u8,
    /// The caches are shared with a second view of the same map (the small
    /// flight view), which then fetches, holds and uploads nothing twice.
    imagery: Arc<TileCache<egui::ColorImage>>,
    server: Server,
    ctx: egui::Context,
    /// The elevation in use and the base layer it was chosen for.
    terrain: Option<Arc<Terrain>>,
    /// The default model, drawn where the chosen one has no tile (an own
    /// model covers only its survey).
    fallback: Option<Arc<Terrain>>,
    /// Elevation models no longer drawn, on their way out.
    retired: Retired,
    terrain_for: String,
    /// The operator's pick, `auto` or an elevation model id.
    pub choice: String,
    saved: Option<Pending<Result<serde_json::Value, String>>>,
    /// The full 3D: buildings as well as relief (`three_d_detail`).
    pub full: bool,
    /// OpenStreetMap trees in 3D (`three_d_trees`).
    pub trees_on: bool,
    user_set_choice: bool,
    user_set_full: bool,
    user_set_trees: bool,
    buildings: Option<Arc<TileCache<Vec<Building>>>>,
    trees: Option<Arc<TileCache<Vec<Tree>>>>,
    /// The id the GPU knows each tile's image by; a weak reference lets
    /// `imagery.trim()` free evicted tile pixels without keeping them pinned.
    tex_ids: TexIds,
    /// The egui pass being drawn.
    pass: u64,
    leaf_meshes: HashMap<(u8, u32, u32), LeafMesh>,
    cell_meshes: HashMap<(u32, u32), CellMesh<Building>>,
    tree_meshes: HashMap<(u32, u32), CellMesh<Tree>>,
    /// What plugins draw, laid on the ground, by owner and key.
    draped: HashMap<String, overlays::Draped>,
    /// The flights laid on the ground: earlier ones by number, the current
    /// one as `usize::MAX`.
    trails: HashMap<usize, trail::Trail>,
    frame: u64,
    /// The numbers of the last frame over the map (F3, or `CORVUS_GUI_3D_DEBUG`).
    debug: bool,
    logged: std::time::Instant,
    /// Where the tilt and the zoom are easing to (`easeTo`), and from when.
    pitch_goal: Option<f64>,
    zoom_goal: Option<f64>,
    /// Since when most of the ground has had no image and the backend has
    /// failed to give some: the map has nothing saved here.
    blank_since: Option<std::time::Instant>,
    /// The last camera every number of which was one to draw from: a frame
    /// that leaves the camera broken goes back to it.
    sane: Option<Camera>,
    /// The flight view: where its camera sits and what it sees.
    pub flight: fly::Flight,
    /// What the flight view read out last frame.
    pub hud: Option<fly::Hud>,
    user_set_flight: bool,
}

/// An elevation tile and the part `(u0, v0, size)` of it a leaf covers.
/// Whether a two finger gesture centred at `at` belongs to the view of `resp`:
/// over it, and no widget on top of it there.
fn own_touch(ui: &egui::Ui, resp: &egui::Response, at: Pos2) -> bool {
    resp.rect.contains(at)
        && ui.ctx().layer_id_at(at).is_none_or(|l| l == resp.layer_id)
        && (resp.hovered() || resp.dragged() || !ui.input(|i| i.pointer.has_pointer()))
}

/// Whether two views read the same cache, or neither has one.
fn same<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// Per tile: its image, the id the GPU knows it by, and the pass it was
/// last drawn in by any view.
type IdTable = HashMap<Key, (Weak<egui::ColorImage>, u64, u64)>;
type TexIds = Arc<Mutex<IdTable>>;

type Dem = (Arc<DemTile>, (f64, f64, f64));

/// A leaf's images: its own, then its fallback, each with the part it covers.
type Imagery = [Option<(gpu::Texture, Rect)>; 2];

/// Leaves by zoom, column, row and copy of the world.
type LeafSet = HashSet<(u8, u32, u32, i32)>;

/// A leaf's images (its own, then its fallback) and its elevation.
type Wanted = (Imagery, Option<Dem>);

/// The mesh of one leaf, and the elevation it was made from.
struct LeafMesh {
    dem: Option<Dem>,
    /// What its surface model was flattened under (`carve_key`), 0 for nothing.
    carve: u64,
    mesh: Arc<MeshData>,
    /// The mesh this one replaced, drawn while this one waits for the GPU,
    /// and the frame after which it is let go.
    previous: Option<(Arc<MeshData>, u64)>,
    used: u64,
}

/// What `carve_key` reads of one cell: its trees and its buildings' footings.
type CarveCell = (Option<Arc<Vec<Tree>>>, Option<Arc<Vec<buildings::Footing>>>);
/// The cells read in one frame, each once.
type CarveCells = HashMap<(u32, u32), CarveCell>;

/// A leaf's mesh to draw, the one it replaced, and whether it has no elevation.
type LeafDraw = (Arc<MeshData>, Option<Arc<MeshData>>, bool);

impl LeafMesh {
    fn draw(&self) -> LeafDraw {
        (
            self.mesh.clone(),
            self.previous.as_ref().map(|p| p.0.clone()),
            self.dem.is_none(),
        )
    }
}

/// What a leaf of a surface model is flattened under (`Map3d::carve_inputs`):
/// trees as web mercator centre and radius with the bare relief they stand
/// on, and building footings.
#[derive(Default)]
struct Carve {
    trees: Vec<(f64, f64, f64)>,
    bare: Option<Dem>,
    footings: Vec<buildings::Footing>,
}

/// Leaf meshes kept at most: those in view and, for a while, those just
/// left, which stand in when the level of detail changes back.
const LEAF_MESHES_HELD: usize = MAX_LEAVES * 3 / 2;

/// Lets go of the leaf meshes not drawn for a while once more than `cap`
/// are held, then of the longest unused until `cap` are left; what `frame`
/// drew stays.
fn trim_leaf_meshes(meshes: &mut HashMap<(u8, u32, u32), LeafMesh>, frame: u64, cap: usize) {
    if meshes.len() <= cap {
        return;
    }
    meshes.retain(|_, m| m.used + 30 >= frame);
    if meshes.len() > cap {
        let mut by_age: Vec<(u64, (u8, u32, u32))> = meshes
            .iter()
            .filter(|(_, m)| m.used < frame)
            .map(|(k, m)| (m.used, *k))
            .collect();
        by_age.sort_unstable();
        let over = meshes.len() - cap;
        for (_, k) in by_age.into_iter().take(over) {
            meshes.remove(&k);
        }
    }
}

/// Whether a strict ancestor of `l` is in `parents`.
fn covered_by(parents: &LeafSet, l: Leaf) -> bool {
    !parents.is_empty() && (1..=l.z).any(|d| parents.contains(&(l.z - d, l.x >> d, l.y >> d, l.wrap)))
}

/// Frames a replaced mesh is kept to stand in for its successor.
const PREVIOUS_FRAMES: u64 = 4;

/// Builder turning a decoded cell slice into a 3D mesh anchored at an origin.
type CellMeshBuilder<T> =
    fn(&[T], (f64, f64), &dyn Fn(f64, f64) -> Option<f64>, &dyn Fn(f64, f64) -> Option<f64>) -> Option<MeshData>;
/// One decoded cell keyed by its grid `(x, y)` coordinates.
type DecodedCell<T> = ((u32, u32), Arc<Vec<T>>);

/// Footings of a cell of buildings, from its answer and the ground.
type FootingBuilder<T> = fn(&[T], &dyn Fn(f64, f64) -> Option<f64>) -> Vec<buildings::Footing>;

/// The mesh of one cell of buildings or trees, the answer and the ground it
/// was made from: the terrain generation it was last checked at, and the
/// signature of the elevation tiles under it (`Terrain::signature`).
struct CellMesh<T> {
    cell: Arc<Vec<T>>,
    terrain_gen: u64,
    terrain_sig: u64,
    mesh: Option<Arc<MeshData>>,
    previous: Option<(Arc<MeshData>, u64)>,
    /// Where a surface model is flattened for the cell's buildings.
    footings: Option<Arc<Vec<buildings::Footing>>>,
    used: u64,
}

/// Web mercator metres of tile corner `(x + u, y + v)` at zoom `z`.
fn tile_mercator(z: u8, x: f64, y: f64) -> (f64, f64) {
    let world = 2.0 * std::f64::consts::PI * crate::map3d::camera::R;
    let n = 2f64.powi(z as i32);
    (-world / 2.0 + x / n * world, world / 2.0 - y / n * world)
}

impl Map3d {
    pub fn new(ctx: &egui::Context, server: &Server, source: &str, max_zoom: u8) -> Map3d {
        let imagery = TileCache::weighed(ctx, server, IMAGE_CACHE, image_bytes, IMAGE_BYTES, decode_image);
        let mut m = Map3d::reading(ctx, server, source, max_zoom, Arc::new(imagery));
        m.saved = Some({
            let s = server.clone();
            Pending::spawn(ctx, move || http::get_json(&s, "/api/config"))
        });
        m
    }

    /// Reads the saved choices again, after something else changed them.
    pub fn reread_settings(&mut self) {
        self.user_set_choice = false;
        self.user_set_full = false;
        self.user_set_trees = false;
        self.user_set_flight = false;
        let s = self.server.clone();
        self.saved = Some(Pending::spawn(&self.ctx, move || http::get_json(&s, "/api/config")));
    }

    /// A second view of the map `main` shows, reading the world from its
    /// caches. It starts no fetching of its own and asks for no settings:
    /// those are `main`'s.
    pub fn sharing(main: &Map3d) -> Map3d {
        let mut m = Map3d::reading(
            &main.ctx,
            &main.server,
            &main.source,
            main.max_zoom,
            main.imagery.clone(),
        );
        m.share_feeds(main);
        m
    }

    fn reading(
        ctx: &egui::Context,
        server: &Server,
        source: &str,
        max_zoom: u8,
        imagery: Arc<TileCache<egui::ColorImage>>,
    ) -> Map3d {
        Map3d {
            cam: Camera {
                lng: 0.0,
                lat: 0.0,
                zoom: 14.0,
                pitch: crate::map3d::camera::THREE_D_PITCH,
                bearing: 0.0,
                size: (800.0, 600.0),
                ground: 0.0,
                fly: None,
            },
            source: source.to_string(),
            max_zoom,
            imagery,
            server: server.clone(),
            ctx: ctx.clone(),
            terrain: None,
            fallback: None,
            retired: Retired::default(),
            terrain_for: String::new(),
            choice: "auto".to_string(),
            full: false,
            trees_on: false,
            user_set_choice: false,
            user_set_full: false,
            user_set_trees: false,
            buildings: None,
            trees: None,
            saved: None,
            tex_ids: Arc::new(Mutex::new(HashMap::new())),
            pass: 0,
            leaf_meshes: HashMap::new(),
            cell_meshes: HashMap::new(),
            tree_meshes: HashMap::new(),
            draped: HashMap::new(),
            trails: HashMap::new(),
            frame: 0,
            debug: std::env::var_os("CORVUS_GUI_3D_DEBUG").is_some(),
            logged: std::time::Instant::now(),
            pitch_goal: None,
            zoom_goal: None,
            blank_since: None,
            sane: None,
            flight: fly::Flight::default(),
            hud: None,
            user_set_flight: false,
        }
    }

    /// Takes the view of the flat map.
    pub fn start_at(&mut self, lng: f64, lat: f64, zoom: f64, bearing: f64) {
        self.cam.set_centre((lng, lat));
        self.cam.zoom = zoom;
        self.cam.bearing = bearing;
        self.cam.pitch = crate::map3d::camera::THREE_D_PITCH;
        self.pitch_goal = None;
        self.zoom_goal = None;
    }

    /// Looks at a place from where it looks now: the same tilt and bearing.
    pub fn look_at(&mut self, lng: f64, lat: f64, zoom: f64) {
        self.cam.set_centre((lng, lat));
        self.cam.zoom = zoom.clamp(crate::map3d::camera::MIN_ZOOM, self.closest_zoom());
        self.zoom_goal = None;
    }

    /// Tilts from the flat map to the 3D pitch over `TILT_MS`.
    pub fn tilt_in(&mut self) {
        self.cam.pitch = 0.0;
        self.pitch_goal = Some(crate::map3d::camera::THREE_D_PITCH);
    }

    /// Tilts back to flat; `tilted` says when it is done.
    pub fn tilt_out(&mut self) {
        self.pitch_goal = Some(0.0);
    }

    /// Whether the tilt has reached the flat map.
    pub fn is_flat(&self) -> bool {
        self.cam.pitch < 0.05 && self.pitch_goal.is_none_or(|g| g < 0.05)
    }

    /// The closest the view zooms in.
    pub fn closest_zoom(&self) -> f64 {
        f64::from(self.max_zoom) + 2.0
    }

    /// One zoom step in or out, eased like the rail's buttons in MapLibre.
    pub fn zoom_by(&mut self, by: f64) {
        let from = self.zoom_goal.unwrap_or(self.cam.zoom);
        self.zoom_goal = Some((from + by).clamp(crate::map3d::camera::MIN_ZOOM, self.closest_zoom()));
    }

    /// Moves the zoom and the pitch a step towards their goals.
    fn ease(&mut self, ctx: &egui::Context) {
        let dt = f64::from(ctx.input(|i| i.stable_dt)).clamp(0.001, 0.1);
        if let Some(g) = self.pitch_goal {
            let k = 1.0 - (-dt / (crate::map3d::TILT_S / 4.0)).exp();
            self.cam.pitch += (g - self.cam.pitch) * k;
            if (g - self.cam.pitch).abs() < 0.2 {
                self.cam.pitch = g;
                self.pitch_goal = None;
            }
            ctx.request_repaint();
        }
        if let Some(g) = self.zoom_goal {
            let k = 1.0 - (-dt / 0.09).exp();
            let (x, y) = (self.cam.size.0 / 2.0, self.cam.size.1 / 2.0);
            let next = self.cam.zoom + (g - self.cam.zoom) * k;
            self.cam.zoom_at(x, y, next);
            if (g - self.cam.zoom).abs() < 0.005 {
                self.cam.zoom_at(x, y, g);
                self.zoom_goal = None;
            }
            ctx.request_repaint();
        }
    }

    /// The base layer to drape.
    pub fn set_source(&mut self, id: &str, max_zoom: u8) {
        if self.source != id {
            self.source = id.to_string();
            self.imagery.clear();
            self.ids().clear();
        }
        self.max_zoom = max_zoom;
    }

    /// Lets go of everything the view holds for drawing, for when it is left:
    /// its meshes, and the tiles too unless another view still reads them.
    /// The GPU's objects go with `gpu::request_release`, which the owner of
    /// the views asks for once none of them draws. What the operator chose
    /// stays.
    pub fn release(&mut self) {
        if self.reads_alone() {
            self.imagery.clear();
            for t in self.terrain.iter().chain(self.fallback.iter()) {
                t.clear();
            }
            if let Some(b) = &self.buildings {
                b.clear();
            }
            if let Some(t) = &self.trees {
                t.clear();
            }
            self.ids().clear();
        }
        self.leaf_meshes.clear();
        self.cell_meshes.clear();
        self.tree_meshes.clear();
        self.draped.clear();
        self.trails.clear();
    }

    /// Holds the texture ids to their bound. What any view drew in this pass
    /// or the last stays, so trimming never takes the id of a tile the other
    /// view just drew: it would be uploaded again under a new one.
    fn trim_texture_ids(&self) {
        let pass = self.pass;
        let mut ids = self.ids();
        if ids.len() > TEXTURES {
            ids.retain(|_, (held, _, used)| held.strong_count() > 0 || used.saturating_add(1) >= pass);
            if ids.len() > TEXTURES {
                ids.retain(|_, (_, _, used)| used.saturating_add(1) >= pass);
            }
        }
    }

    /// Puts a tile in the imagery cache, for the tests of the views' owner.
    #[cfg(test)]
    pub(crate) fn hold_tile_for_test(&self) {
        self.imagery
            .insert_ready((self.source.clone(), 1, 0, 0), egui::ColorImage::example());
    }

    /// How many imagery tiles are held.
    #[cfg(test)]
    pub(crate) fn held_tiles(&self) -> usize {
        self.imagery.held()
    }

    /// Whether no other view reads this one's caches.
    fn reads_alone(&self) -> bool {
        Arc::strong_count(&self.imagery) == 1 && Arc::strong_count(&self.tex_ids) == 1
    }

    /// The texture ids, whatever a panic elsewhere left in the lock.
    fn ids(&self) -> MutexGuard<'_, IdTable> {
        self.tex_ids.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads the world from `main`'s caches from now on: its base layer,
    /// elevation, buildings, trees and texture ids, and the operator's
    /// choices on them. A cache only this view has made so far (buildings
    /// the main view never drew) stays, for `main` to take with
    /// `adopt_features`.
    pub fn share_feeds(&mut self, main: &Map3d) {
        if !Arc::ptr_eq(&self.imagery, &main.imagery) {
            self.imagery = main.imagery.clone();
            self.leaf_meshes.clear();
        }
        if !Arc::ptr_eq(&self.tex_ids, &main.tex_ids) {
            self.tex_ids = main.tex_ids.clone();
        }
        if !same(&self.terrain, &main.terrain) || !same(&self.fallback, &main.fallback) {
            self.terrain = main.terrain.clone();
            self.fallback = main.fallback.clone();
            self.leaf_meshes.clear();
            self.cell_meshes.clear();
            self.tree_meshes.clear();
        }
        if main.buildings.is_some() && !same(&self.buildings, &main.buildings) {
            self.buildings = main.buildings.clone();
            self.cell_meshes.clear();
        }
        if main.trees.is_some() && !same(&self.trees, &main.trees) {
            self.trees = main.trees.clone();
            self.tree_meshes.clear();
        }
        if self.source != main.source {
            self.source = main.source.clone();
        }
        self.max_zoom = main.max_zoom;
        if self.choice != main.choice {
            self.choice = main.choice.clone();
        }
        if self.terrain_for != main.terrain_for {
            self.terrain_for = main.terrain_for.clone();
        }
        if self.full != main.full {
            self.full = main.full;
            self.cell_meshes.clear();
        }
        if self.trees_on != main.trees_on {
            self.trees_on = main.trees_on;
            self.tree_meshes.clear();
        }
    }

    /// Takes the building and tree caches `other` made while this view drew
    /// none, so both read one and closing `other` stops no fetching.
    pub fn adopt_features(&mut self, other: &Map3d) {
        if self.buildings.is_none() {
            self.buildings = other.buildings.clone();
        }
        if self.trees.is_none() {
            self.trees = other.trees.clone();
        }
    }

    /// The map service of the base layer, which pairs it with a model.
    fn provider(&self, sources: &serde_json::Value) -> String {
        sources
            .get("sources")
            .and_then(serde_json::Value::as_array)
            .and_then(|l| {
                l.iter()
                    .find(|s| s.get("id").and_then(serde_json::Value::as_str) == Some(&self.source))
            })
            .and_then(|s| s.get("provider").and_then(serde_json::Value::as_str))
            .unwrap_or("")
            .to_string()
    }

    /// Picks the elevation model the choice and the base layer call for, when
    /// that changed, and reads the saved choice once it has come.
    pub fn follow_sources(&mut self, sources: &serde_json::Value) {
        let mut changed = false;
        if let Some(r) = self.saved.as_ref().and_then(Pending::take) {
            self.saved = None;
            if !self.user_set_full {
                if let Some(d) = r.as_ref().ok().and_then(|c| {
                    c.pointer("/config/map/three_d_detail")
                        .and_then(serde_json::Value::as_str)
                }) {
                    self.full = d == "full";
                }
            }
            if !self.user_set_trees {
                if let Some(d) = r.as_ref().ok().and_then(|c| {
                    c.pointer("/config/map/three_d_trees")
                        .and_then(serde_json::Value::as_str)
                }) {
                    self.trees_on = d == "on";
                }
            }
            if !self.user_set_flight {
                let read = |key: &str| {
                    r.as_ref()
                        .ok()
                        .and_then(|c| c.pointer(&format!("/config/map/{key}")))
                        .and_then(serde_json::Value::as_str)
                        .and_then(|v| v.trim().parse::<f64>().ok())
                        .filter(|v| v.is_finite())
                };
                if let Some(v) = read("fly_sight") {
                    self.flight.sight = v.clamp(fly::SIGHTS[0], fly::SIGHTS[fly::SIGHTS.len() - 1]);
                }
                self.flight.warn_on = warning_on(r.as_ref().ok());
                if let Some(v) = read("fly_warning") {
                    self.flight.warn = v.clamp(0.0, fly::WARNINGS[fly::WARNINGS.len() - 1]);
                }
            }
            if !self.user_set_choice {
                if let Some(c) = r.ok().and_then(|c| {
                    c.pointer("/config/map/terrain_source")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                }) {
                    self.choice = c;
                    changed = true;
                }
            }
        }
        if !changed && self.terrain_for == format!("{}|{}", self.source, self.choice) && self.terrain.is_some() {
            return;
        }
        self.terrain_for = format!("{}|{}", self.source, self.choice);
        let provider = self.provider(sources);
        let pick = (self.choice != "auto").then_some(self.choice.as_str());
        if let Some(spec) = terrain::choose(sources, &provider, pick) {
            if self.terrain.as_ref().map(|t| &t.spec.id) != Some(&spec.id) {
                let default = sources
                    .get("default_terrain")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let old_fallback = self.fallback.take();
                self.fallback = (spec.id != default)
                    .then(|| terrain::catalogue(sources).into_iter().find(|d| d.id == default))
                    .flatten()
                    .map(|d| Arc::new(Terrain::new(&self.ctx, &self.server, d)));
                let old = [self.terrain.take(), old_fallback];
                self.retired.put(old.into_iter().flatten().collect());
                self.terrain = Some(Arc::new(Terrain::new(&self.ctx, &self.server, spec)));
                self.cell_meshes.clear();
                self.tree_meshes.clear();
            }
        }
    }

    /// The rows of the elevation list and the one in use.
    pub fn elevation_rows(&self, sources: &serde_json::Value) -> Vec<(String, String)> {
        terrain::options(sources, &self.provider(sources))
    }

    /// Chooses the elevation model and keeps the choice in the config.
    pub fn set_choice(&mut self, id: &str) {
        self.user_set_choice = true;
        if self.choice == id {
            return;
        }
        self.choice = id.to_string();
        self.cell_meshes.clear();
        self.tree_meshes.clear();
        self.ctx.request_repaint();
        let s = self.server.clone();
        let body = serde_json::json!({"map": {"terrain_source": id}});
        std::thread::spawn(move || {
            let _ = http::post_json(&s, "/api/config", &body);
        });
    }

    /// Chooses relief only or relief with buildings, and keeps it.
    pub fn set_full(&mut self, on: bool) {
        self.user_set_full = true;
        if self.full == on {
            return;
        }
        self.full = on;
        if !on {
            self.cell_meshes.clear();
        }
        self.ctx.request_repaint();
        let s = self.server.clone();
        let body = serde_json::json!({"map": {"three_d_detail": if on { "full" } else { "simple" }}});
        std::thread::spawn(move || {
            let _ = http::post_json(&s, "/api/config", &body);
        });
    }

    /// Chooses whether OpenStreetMap trees are shown in 3D, and keeps it.
    pub fn set_trees(&mut self, on: bool) {
        self.user_set_trees = true;
        if self.trees_on == on {
            return;
        }
        self.trees_on = on;
        if !on {
            self.tree_meshes.clear();
        }
        self.ctx.request_repaint();
        let s = self.server.clone();
        let body = serde_json::json!({"map": {"three_d_trees": if on { "on" } else { "off" }}});
        std::thread::spawn(move || {
            let _ = http::post_json(&s, "/api/config", &body);
        });
    }

    /// The model in use, for the credit.
    pub fn terrain_credit(&self) -> Option<&str> {
        self.terrain
            .as_ref()
            .map(|t| t.spec.attribution.as_str())
            .filter(|a| !a.is_empty())
    }

    /// The ground height at a position, the centre's when none is loaded.
    fn ground_at(&self, lng: f64, lat: f64) -> f64 {
        self.known_ground(lng, lat).unwrap_or(self.cam.ground)
    }

    /// The height above sea level of the ground at a place, once loaded.
    pub fn ground_height(&self, lng: f64, lat: f64) -> Option<f64> {
        self.known_ground(lng, lat)
    }

    /// The ground height at a position from the elevation loaded, `None`
    /// while none is.
    fn known_ground(&self, lng: f64, lat: f64) -> Option<f64> {
        let z = GROUND_ZOOM as u8;
        self.terrain
            .as_ref()
            .and_then(|t| t.finest_height_at(lng, lat, z))
            .or_else(|| self.fallback.as_ref().and_then(|t| t.finest_height_at(lng, lat, z)))
    }

    /// Moves on whenever elevation arrives, or the model in use changes.
    fn terrain_generation(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for t in [&self.terrain, &self.fallback] {
            t.as_ref().map(|t| (t.spec.id.as_str(), t.generation())).hash(&mut h);
        }
        h.finish()
    }

    /// The ground the view sees, as east and north metres around the centre:
    /// the screen corners met with the ground, and past the horizon the
    /// farthest that is worth drawing.
    fn ground_box(&self) -> ((f64, f64), (f64, f64)) {
        view_box(&self.cam, self.cam.reach())
    }

    /// The tiles that make the ground: split by how big they look.
    fn leaves(&self) -> Vec<Leaf> {
        let c = &self.cam;
        let k = c.lat.to_radians().cos();
        let (cx, cy) = crate::map3d::camera::mercator(c.lng, c.lat);
        let (min, max) = self.ground_box();
        let z0 = match c.fly {
            // Roots about half the sight across: a handful reach the horizon.
            Some(f) => {
                let world = 2.0 * std::f64::consts::PI * crate::map3d::camera::R * c.lat.to_radians().cos();
                (world / (f.sight / 2.0).max(1.0)).log2().floor() as i32
            }
            None => c.zoom.floor() as i32 - 4,
        }
        .clamp(0, self.deepest_leaf() as i32) as u8;
        let n_tiles = 2f64.powi(z0 as i32);
        let world = 2.0 * std::f64::consts::PI * crate::map3d::camera::R;
        let to_tile = |mx: f64, my: f64| {
            (
                (mx + world / 2.0) / world * n_tiles,
                (world / 2.0 - my) / world * n_tiles,
            )
        };
        let (x0, y1) = to_tile(cx + min.0 / k, cy + min.1 / k);
        let (x1, y0) = to_tile(cx + max.0 / k, cy + max.1 / k);
        let clampy = |v: f64| (v.floor().max(0.0) as u32).min(n_tiles as u32 - 1);
        // Columns run past the edges of the world: the map repeats there.
        let columns = |lo: f64, hi: f64| {
            (lo.floor() as i64)..=(hi.floor() as i64).min(lo.floor() as i64 + 2 * n_tiles as i64 + 2)
        };
        let mut out = Vec::new();
        for ty in clampy(y0)..=clampy(y1) {
            for tx in columns(x0, x1) {
                let n = n_tiles as i64;
                self.split(
                    Leaf {
                        z: z0,
                        x: tx.rem_euclid(n) as u32,
                        y: ty,
                        wrap: tx.div_euclid(n) as i32,
                    },
                    &mut out,
                );
            }
        }
        out
    }

    fn corners(&self, l: Leaf) -> [V3; 4] {
        let c = &self.cam;
        let k = c.lat.to_radians().cos();
        let (cx, cy) = crate::map3d::camera::mercator(c.lng, c.lat);
        let at = |dx: f64, dy: f64| {
            let (mx, my) = tile_mercator(l.z, l.x_world() + dx, l.y as f64 + dy);
            [(mx - cx) * k, (my - cy) * k, -c.ground]
        };
        [at(0.0, 0.0), at(1.0, 0.0), at(1.0, 1.0), at(0.0, 1.0)]
    }

    /// The deepest zoom a leaf of the ground is split to: the base layer's
    /// last, or deeper where the elevation model is finer than that, so a
    /// leaf still reads one elevation pixel a cell. An own surface model of
    /// 20 cm is then drawn at its tiles' 40 cm and not at metres.
    fn deepest_leaf(&self) -> u8 {
        let elevation = self
            .terrain
            .iter()
            .chain(self.fallback.iter())
            .map(|t| t.spec.maxzoom.saturating_add(terrain::LEAF_LEVELS))
            .max()
            .unwrap_or(0);
        self.max_zoom.max(elevation.min(DEEPEST_LEAF))
    }

    fn split(&self, l: Leaf, out: &mut Vec<Leaf>) {
        let pts = self.corners(l);
        // The tile is on the sea level plane here, the ground over it up to
        // the highest mountains: it is in view if any of that is.
        let mut slab = pts.to_vec();
        slab.extend(pts.iter().map(|p| [p[0], p[1], p[2] + HIGHEST_GROUND]));
        if !self.cam.sees(&slab) {
            return;
        }
        let c = &self.cam;
        let deepest = self.deepest_leaf();
        let k = c.lat.to_radians().cos();
        let metres = 2.0 * std::f64::consts::PI * crate::map3d::camera::R * k / 2f64.powi(l.z as i32);
        // How far along the view the tile is, nearest corner, but never
        // nearer than a third of the camera's distance: a tile under the
        // camera is split as far as one just in front of it, not endlessly.
        let depth = match c.fly {
            // Flying, the ground under the camera is as far as the camera
            // is high, whatever the direction it looks in.
            Some(f) => {
                let eye = c.view().pos;
                let (lo, hi) = pts
                    .iter()
                    .fold(((f64::MAX, f64::MAX), (f64::MIN, f64::MIN)), |(lo, hi), p| {
                        ((lo.0.min(p[0]), lo.1.min(p[1])), (hi.0.max(p[0]), hi.1.max(p[1])))
                    });
                let dx = eye[0].clamp(lo.0, hi.0) - eye[0];
                let dy = eye[1].clamp(lo.1, hi.1) - eye[1];
                let up = (c.ground + eye[2] - f.floor).max(0.0);
                (dx * dx + dy * dy + up * up).sqrt().max(2.0)
            }
            None => pts
                .iter()
                .map(|p| c.clip(*p)[2])
                .fold(f64::MAX, f64::min)
                .max(c.distance() * 0.3),
        };
        let px = metres / depth * c.focal();
        if px > SPLIT_PX && l.z < deepest && out.len() < MAX_LEAVES {
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                self.split(
                    Leaf {
                        z: l.z + 1,
                        x: l.x * 2 + dx,
                        y: l.y * 2 + dy,
                        wrap: l.wrap,
                    },
                    out,
                );
            }
        } else {
            out.push(l);
        }
    }

    /// The id the GPU knows a tile's image by.
    fn texture_of(&mut self, key: &Key, image: Arc<egui::ColorImage>) -> gpu::Texture {
        let pass = self.pass;
        let mut ids = self.ids();
        let id = match ids.get_mut(key) {
            Some((held, id, used)) if held.upgrade().as_ref().is_some_and(|h| Arc::ptr_eq(h, &image)) => {
                *used = pass;
                *id
            }
            _ => {
                let id = gpu::next_id();
                ids.insert(key.clone(), (Arc::downgrade(&image), id, pass));
                id
            }
        };
        gpu::Texture { id, image }
    }

    /// The imagery of a leaf or its nearest ancestor that is here, and the
    /// part of it the leaf covers; then the next ancestor that is here, which
    /// the GPU draws until the first is uploaded.
    fn imagery_for(&mut self, l: Leaf) -> Imagery {
        let top = l.z.min(self.max_zoom);
        let mut want = true;
        // A coarse ancestor is asked for too, so there is always something to
        // draw while the fine tile is on its way.
        let coarse = top.min(3);
        let mut found: [Option<(gpu::Texture, Rect)>; 2] = [None, None];
        let mut n = 0;
        for d in 0..=top.min(12) {
            if d == coarse && d > 0 {
                want = true;
            }
            // A leaf deeper than the base layer goes reads its tile at `top`.
            let up = l.z - top + d;
            let (z, x, y) = (top - d, l.x >> up, l.y >> up);
            let key: Key = (self.source.clone(), z, x, y);
            let image = if want {
                self.imagery.get(&key)
            } else {
                self.imagery.peek(&key)
            };
            want = false;
            if let Some(image) = image {
                let t = self.texture_of(&key, image);
                found[n] = Some((t, uv_of(l, z)));
                n += 1;
                if n == 2 {
                    break;
                }
            }
        }
        found
    }

    /// The elevation for a leaf from the model in use, else the default.
    fn dem_for(&self, l: Leaf) -> Option<Dem> {
        self.terrain
            .as_ref()
            .and_then(|t| t.tile_for_leaf(l.z, l.x, l.y))
            .or_else(|| self.fallback.as_ref().and_then(|t| t.tile_for_leaf(l.z, l.x, l.y)))
    }

    /// The mesh of a leaf: made once, again only when its elevation or what
    /// its surface model is flattened under changes. Past this frame's build
    /// budget a leaf keeps the mesh it had, or waits. The answer is the mesh,
    /// the one it replaced while that may still stand in for it on the GPU,
    /// and whether it has no elevation yet.
    fn leaf_mesh(
        &mut self,
        l: Leaf,
        dem: Option<Dem>,
        carve: u64,
        cells: &mut CarveCells,
        builds: &mut usize,
        started: std::time::Instant,
    ) -> Option<LeafDraw> {
        let key = (l.z, l.x, l.y);
        let frame = self.frame;
        let mut was_shown = false;
        if let Some(m) = self.leaf_meshes.get_mut(&key) {
            let same = match (&m.dem, &dem) {
                (None, None) => true,
                (Some((a, ra)), Some((b, rb))) => Arc::ptr_eq(a, b) && ra == rb,
                _ => false,
            } && m.carve == carve;
            was_shown = m.used + 1 >= frame;
            m.used = frame;
            if m.previous.as_ref().is_some_and(|p| p.1 < frame) {
                m.previous = None;
            }
            if same || over_budget(*builds, started) {
                return Some(m.draw());
            }
        }
        if over_budget(*builds, started) {
            return None;
        }
        *builds += 1;
        let k = self.cam.lat.to_radians().cos();
        let flatten = if carve != 0 {
            self.carve_inputs(l, k, cells)
        } else {
            Carve::default()
        };
        let now = std::time::Instant::now();
        let mut mesh = build_leaf(l, dem.as_ref(), &flatten, k);
        if dem.is_some() {
            if let Some(from) = self.shape_shown(l, was_shown, now) {
                let delta = leaf_delta(&mesh, &from);
                mesh = mesh.with_morph(delta, now);
            }
        }
        let mesh = Arc::new(mesh);
        let previous = self
            .leaf_meshes
            .remove(&key)
            .map(|old| (old.mesh, frame + PREVIOUS_FRAMES));
        let entry = LeafMesh {
            dem,
            carve,
            mesh,
            previous,
            used: frame,
        };
        let draw = entry.draw();
        self.leaf_meshes.insert(key, entry);
        Some(draw)
    }

    /// The heights the screen showed last frame on the grid of leaf `l`
    /// (`GRID + 1` squared, row by row), for a new mesh of it to ease in
    /// from: its own mesh when `own` (it was drawn last frame), else an
    /// ancestor up to three levels up, else its four children. Only a mesh
    /// with elevation that was drawn last frame counts: easing in from one
    /// not on screen would itself be a jump.
    fn shape_shown(&self, l: Leaf, own: bool, now: std::time::Instant) -> Option<Vec<f32>> {
        let shown = |z: u8, x: u32, y: u32| {
            self.leaf_meshes
                .get(&(z, x, y))
                .filter(|m| m.dem.is_some() && m.used + 1 >= self.frame)
        };
        if own {
            if let Some(m) = shown(l.z, l.x, l.y) {
                return Some(grid_now(&m.mesh, now));
            }
        }
        for d in 1..=3u8.min(l.z) {
            if let Some(m) = shown(l.z - d, l.x >> d, l.y >> d) {
                let grid = grid_now(&m.mesh, now);
                let n = 1u32 << d;
                let (fx, fy) = ((l.x & (n - 1)) as f32, (l.y & (n - 1)) as f32);
                let scale = n as f32;
                let side = GRID + 1;
                let mut out = Vec::with_capacity(side * side);
                for j in 0..side {
                    for i in 0..side {
                        let gx = (fx * GRID as f32 + i as f32) / scale;
                        let gy = (fy * GRID as f32 + j as f32) / scale;
                        out.push(sample_grid(&grid, gx, gy));
                    }
                }
                return Some(out);
            }
        }
        if l.z >= DEEPEST_LEAF {
            return None;
        }
        let kids: Vec<Vec<f32>> = (0..4u32)
            .map(|q| shown(l.z + 1, l.x * 2 + (q & 1), l.y * 2 + (q >> 1)).map(|m| grid_now(&m.mesh, now)))
            .collect::<Option<_>>()?;
        let side = GRID + 1;
        let mut out = Vec::with_capacity(side * side);
        for j in 0..side {
            for i in 0..side {
                let (x2, y2) = (2 * i, 2 * j);
                let (qx, qy) = (usize::from(x2 > GRID), usize::from(y2 > GRID));
                let (ci, cj) = (x2 - qx * GRID, y2 - qy * GRID);
                out.push(kids[qy * 2 + qx].get(cj * side + ci).copied().unwrap_or(0.0));
            }
        }
        Some(out)
    }

    /// The cells of trees and buildings that can reach into leaf `l`: its
    /// own and the eight around it.
    fn carve_cells(l: Leaf) -> impl Iterator<Item = (u32, u32)> {
        let shift = l.z - buildings::CELL_Z;
        let (cx, cy) = (i64::from(l.x >> shift), i64::from(l.y >> shift));
        let last = (1i64 << buildings::CELL_Z) - 1;
        (-1i64..=1)
            .flat_map(move |dy| (-1i64..=1).map(move |dx| (cx + dx, cy + dy)))
            .filter(move |(x, y)| (0..=last).contains(x) && (0..=last).contains(y))
            .map(|(x, y)| (x as u32, y as u32))
    }

    /// The trees and the footings of one cell, as far as they flatten a
    /// surface model: trees only when they are shown, footings only when
    /// the buildings are.
    fn carve_cell(&self, x: u32, y: u32) -> CarveCell {
        let trees = if self.trees_on {
            self.trees
                .as_ref()
                .and_then(|c| c.probe(&("t".to_string(), buildings::CELL_Z, x, y)))
        } else {
            None
        };
        let footings = if self.full {
            self.cell_meshes.get(&(x, y)).and_then(|m| m.footings.clone())
        } else {
            None
        };
        (trees, footings)
    }

    /// What the surface model of leaf `l` is flattened under, as one number:
    /// the trees and buildings around it and the bare relief under the
    /// trees. 0 when there is nothing to flatten: not a surface model, a
    /// leaf coarser than the cells, nothing shown that stands on it. A leaf
    /// is made again when this moves, and only then.
    fn carve_key(&self, l: Leaf, cells: &mut CarveCells) -> u64 {
        use std::hash::{Hash, Hasher};
        if l.z < buildings::CELL_Z
            || !(self.trees_on || self.full)
            || !self.terrain.as_ref().is_some_and(|t| t.spec.surface)
        {
            return 0;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let (mut any, mut trees) = (false, false);
        for (x, y) in Self::carve_cells(l) {
            let (t, f) = cells.entry((x, y)).or_insert_with(|| self.carve_cell(x, y)).clone();
            if let Some(t) = t.filter(|t| !t.is_empty()) {
                (0u8, x, y, Arc::as_ptr(&t) as usize, t.len()).hash(&mut h);
                any = true;
                trees = true;
            }
            if let Some(f) = f.filter(|f| !f.is_empty()) {
                let grounds: u64 = f
                    .iter()
                    .map(|g| u64::from(g.ground.to_bits()))
                    .fold(0, u64::wrapping_add);
                (1u8, x, y, Arc::as_ptr(&f) as usize, f.len(), grounds).hash(&mut h);
                any = true;
            }
        }
        if !any {
            return 0;
        }
        if trees {
            if let Some((tile, rect)) = self.fallback.as_ref().and_then(|f| f.tile_for_leaf(l.z, l.x, l.y)) {
                (
                    Arc::as_ptr(&tile) as usize,
                    rect.0.to_bits(),
                    rect.1.to_bits(),
                    rect.2.to_bits(),
                )
                    .hash(&mut h);
            }
        }
        h.finish() | 1
    }

    /// What leaf `l` flattens its surface model under: the trees near it
    /// with the bare relief they are fused onto, and the footings of the
    /// buildings near it.
    fn carve_inputs(&self, l: Leaf, k: f64, cells: &mut CarveCells) -> Carve {
        let side = 2.0 * std::f64::consts::PI * crate::map3d::camera::R / 2f64.powi(i32::from(l.z));
        let (ox, oy) = tile_mercator(l.z, l.x_world(), f64::from(l.y));
        let pad = 25.0;
        let near = |x: f64, y: f64| x >= ox - pad && x <= ox + side + pad && y <= oy + pad && y >= oy - side - pad;
        // The leaf in the main copy of the world, where the cells' positions are.
        let (mx0, my0) = tile_mercator(l.z, f64::from(l.x), f64::from(l.y));
        let shift = (ox - mx0, oy - my0);
        let mut out = Carve::default();
        for (x, y) in Self::carve_cells(l) {
            let (t, f) = cells.entry((x, y)).or_insert_with(|| self.carve_cell(x, y)).clone();
            for tree in t.iter().flat_map(|c| c.iter().take(trees::MAX_DRAWN)) {
                let (tx, ty) = crate::map3d::camera::mercator(tree.lng, tree.lat);
                let (tx, ty) = (tx + shift.0, ty + shift.1);
                if near(tx, ty) {
                    out.trees.push((tx, ty, tree.crown.max(7.5) / k));
                }
            }
            for footing in f.iter().flat_map(|c| c.iter()) {
                let (min, max) = (
                    (footing.min.0 + shift.0, footing.min.1 + shift.1),
                    (footing.max.0 + shift.0, footing.max.1 + shift.1),
                );
                if max.0 >= ox - pad && min.0 <= ox + side + pad && max.1 >= oy - side - pad && min.1 <= oy + pad {
                    let mut f = footing.clone();
                    f.ring.iter_mut().for_each(|p| *p = (p.0 + shift.0, p.1 + shift.1));
                    f.min = min;
                    f.max = max;
                    out.footings.push(f);
                }
            }
        }
        if !out.trees.is_empty() {
            out.bare = self.fallback.as_ref().and_then(|f| f.tile_for_leaf(l.z, l.x, l.y));
        }
        out
    }

    /// The items of the ground in view, and how many meshes were built for
    /// them. Leaves nearest the view centre come first, so what is built late
    /// is what is far away; and leaves with no mesh at all before those
    /// whose mesh is only out of date, since a hole is worse than an old
    /// shape. A leaf still without one is stood in for by its four children
    /// or by its parent, whichever is here, so a change of the level of
    /// detail never opens the ground.
    fn ground_items(&mut self, leaves: &[Leaf]) -> (Vec<gpu::Item>, usize, usize) {
        let mut items = Vec::with_capacity(leaves.len());
        let mut builds = 0;
        let started = std::time::Instant::now();
        let mut blank = 0;
        let mut cells = CarveCells::new();
        let (cx, cy) = crate::map3d::camera::mercator(self.cam.lng, self.cam.lat);
        let world = 2.0 * std::f64::consts::PI * crate::map3d::camera::R;
        let mut order: Vec<(f64, Leaf)> = leaves
            .iter()
            .map(|l| {
                let side = world / 2f64.powi(i32::from(l.z));
                let (mx, my) = tile_mercator(l.z, l.x_world() + 0.5, f64::from(l.y) + 0.5);
                ((mx - cx).hypot(my - cy) / side, *l)
            })
            .collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        // The tile cache serves the last asked first, so the tiles are asked
        // for from the far leaves to the near ones: what is under the eye
        // arrives first.
        let mut wanted: HashMap<(u8, u32, u32, i32), Wanted> = HashMap::new();
        for (_, l) in order.iter().rev() {
            let imagery = self.imagery_for(*l);
            wanted.insert((l.z, l.x, l.y, l.wrap), (imagery, self.dem_for(*l)));
        }
        let carves: Vec<u64> = order.iter().map(|(_, l)| self.carve_key(*l, &mut cells)).collect();
        for ((_, l), carve) in order.iter().zip(&carves) {
            if !self.leaf_meshes.contains_key(&(l.z, l.x, l.y)) {
                let dem = wanted.get(&(l.z, l.x, l.y, l.wrap)).and_then(|w| w.1.clone());
                self.leaf_mesh(*l, dem, *carve, &mut cells, &mut builds, started);
            }
        }
        let mut drawn: Vec<(Leaf, LeafDraw, Imagery)> = Vec::with_capacity(order.len());
        let mut missing: Vec<Leaf> = Vec::new();
        for ((_, l), carve) in order.into_iter().zip(carves) {
            let Some(([first, second], dem)) = wanted.remove(&(l.z, l.x, l.y, l.wrap)) else {
                continue;
            };
            blank += usize::from(first.is_none() && second.is_none());
            match self.leaf_mesh(l, dem, carve, &mut cells, &mut builds, started) {
                Some(draw) => drawn.push((l, draw, [first, second])),
                None => missing.push(l),
            }
        }
        let (stand_ins, covered) = self.stand_ins(&missing);
        drawn.retain(|(l, ..)| !covered_by(&covered, *l));
        for l in stand_ins.into_iter().filter(|l| !covered_by(&covered, *l)) {
            let Some(draw) = self.leaf_meshes.get_mut(&(l.z, l.x, l.y)).map(|m| {
                m.used = self.frame;
                m.draw()
            }) else {
                continue;
            };
            let imagery = self.imagery_for(l);
            drawn.push((l, draw, imagery));
        }
        let color = [
            f32::from(GROUND_COLOR[0]) / 255.0,
            f32::from(GROUND_COLOR[1]) / 255.0,
            f32::from(GROUND_COLOR[2]) / 255.0,
        ];
        let rect_uv = |r: &Rect| [r.min.x, r.min.y, r.width(), r.height()];
        for (l, (mesh, previous, flat), [first, second]) in drawn {
            let (mx, my) = tile_mercator(l.z, l.x_world(), f64::from(l.y));
            let (texture, uv) = match &first {
                Some((t, r)) => (Some(t.clone()), rect_uv(r)),
                None => (None, [0.0, 0.0, 1.0, 1.0]),
            };
            let fallback = second.map(|(t, r)| (t, rect_uv(&r)));
            items.push(gpu::Item {
                mesh,
                origin: (mx, my),
                texture,
                uv,
                fallback,
                previous,
                flat,
                color,
                alpha: 1.0,
                transient: false,
                volume: false,
            });
        }
        self.trim_texture_ids();
        trim_leaf_meshes(&mut self.leaf_meshes, self.frame, LEAF_MESHES_HELD);
        (items, builds, blank)
    }

    /// What stands in for leaves that have no mesh yet: each one's four
    /// children when all of them have a mesh, else its parent when that has
    /// one. Leaves under a parent that stands in are then not drawn (the
    /// second answer), so no ground is drawn twice.
    fn stand_ins(&self, missing: &[Leaf]) -> (Vec<Leaf>, LeafSet) {
        let mut out = Vec::new();
        let mut parents = HashSet::new();
        for l in missing {
            let kids: Vec<Leaf> = (0..4u32)
                .map(|i| Leaf {
                    z: l.z + 1,
                    x: l.x * 2 + (i & 1),
                    y: l.y * 2 + (i >> 1),
                    wrap: l.wrap,
                })
                .collect();
            if l.z < DEEPEST_LEAF && kids.iter().all(|k| self.leaf_meshes.contains_key(&(k.z, k.x, k.y))) {
                out.extend(kids);
                continue;
            }
            if l.z == 0 {
                continue;
            }
            let parent = Leaf {
                z: l.z - 1,
                x: l.x / 2,
                y: l.y / 2,
                wrap: l.wrap,
            };
            if self.leaf_meshes.contains_key(&(parent.z, parent.x, parent.y))
                && parents.insert((parent.z, parent.x, parent.y, parent.wrap))
            {
                out.push(parent);
            }
        }
        (out, parents)
    }

    /// Draws the view into `rect`.
    pub fn show(&mut self, ui: &mut egui::Ui, rect: Rect, layers: &Layers3d<'_>) -> Input {
        self.pass = ui.ctx().cumulative_pass_nr();
        self.imagery.begin_pass(self.pass);
        for t in self.terrain.iter().chain(self.fallback.iter()) {
            t.begin_pass(self.pass);
        }
        for c in self.buildings.iter() {
            c.begin_pass(self.pass);
        }
        for c in self.trees.iter() {
            c.begin_pass(self.pass);
        }
        self.cam.size = (rect.width() as f64, rect.height() as f64);
        let resp = ui.interact(rect, ui.scope_id().with("map3d"), egui::Sense::click_and_drag());
        if resp.hovered() && ui.input(|i| i.key_pressed(egui::Key::F3)) {
            self.debug = !self.debug;
        }
        self.ease(ui.ctx());
        let origin = rect.min;
        let flying = self.flight.flies() && layers.pose.is_some();
        let dragged = if flying {
            self.fly_input(ui, &resp)
        } else {
            self.map_input(ui, &resp, layers, origin)
        };
        let planning = std::time::Instant::now();
        match layers.pose.filter(|_| flying) {
            Some(raw) => {
                let now = ui.input(|i| i.time);
                let dt = f64::from(ui.input(|i| i.stable_dt));
                let Map3d {
                    flight,
                    cam,
                    terrain,
                    fallback,
                    ..
                } = self;
                let ground = |lng: f64, lat: f64| height_in(terrain.as_deref(), fallback.as_deref(), lng, lat);
                flight.place(cam, raw, now, dt, &ground);
                if flight.moving() {
                    ui.ctx().request_repaint();
                }
            }
            None if self.cam.fly.is_some() && !self.flight.flies() => self.land_camera(),
            None if self.cam.fly.is_some() => {}
            None => self.follow_ground(),
        }
        self.keep_sane();
        self.frame += 1;
        let painter = ui.painter_at(rect);
        // Past the sight of the flight view the fog's colour goes on, so the
        // end of the ground drawn is not seen.
        let backdrop = if self.cam.fly.is_some() {
            crate::ui::style::surface_1()
        } else {
            Color32::from_rgb(GROUND_COLOR[0], GROUND_COLOR[1], GROUND_COLOR[2])
        };
        painter.rect_filled(rect, 0, backdrop);
        let horizon = self.paint_sky(&painter, rect);
        let leaves = self.leaves();
        let (ground_items, built, blank) = self.ground_items(&leaves);
        self.watch_blank(ui, rect, leaves.len(), blank);
        let mut building_items = self.tree_items();
        building_items.extend(self.building_items());
        if flying && self.flight.mode == fly::Mode::Chase {
            if let Some(p) = self.flight.pose {
                building_items.extend(model_items(&p, layers.vehicle_color));
            }
        }
        self.imagery.trim();
        for t in self.terrain.iter().chain(self.fallback.iter()) {
            t.trim();
        }
        let area_items = self.shape_items(layers.shapes);
        let line_items = self.line_items(layers);
        gpu::note_plan(leaves.len(), built, planning.elapsed().as_secs_f32() * 1000.0);
        if built > 0 || gpu::deferred() || gpu::easing() {
            ui.ctx().request_repaint();
        }
        let scene = Scene {
            mvp: self.cam.view_projection(),
            centre: crate::map3d::camera::mercator(self.cam.lng, self.cam.lat),
            k: self.cam.lat.to_radians().cos(),
            ground: self.cam.ground,
            ground_items,
            building_items,
            area_items,
            line_items,
            pass: ui.ctx().cumulative_pass_nr(),
            fog: self.cam.fly.map(|f| {
                let eye = self.cam.view().pos;
                let c = crate::ui::style::surface_1();
                gpu::Fog {
                    eye: [eye[0] as f32, eye[1] as f32, eye[2] as f32],
                    start: (f.sight * 0.3) as f32,
                    end: f.sight as f32,
                    color: [
                        f32::from(c.r()) / 255.0,
                        f32::from(c.g()) / 255.0,
                        f32::from(c.b()) / 255.0,
                    ],
                }
            }),
        };
        painter.add(egui::PaintCallback {
            rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |_, p| {
                // SAFETY: egui_glow calls this on its own context, inside its paint.
                unsafe { gpu::paint(p.gl(), &scene) }
            })),
        });
        if let Some(y) = horizon {
            haze(&painter, rect, y);
        }
        if let Some(why) = gpu::failure() {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                failure_text(&why),
                egui::FontId::proportional(13.0),
                crate::ui::style::text_2(),
            );
        }
        self.paint_layers(&painter, rect.min, layers, flying);
        self.hud = None;
        if flying {
            self.read_out(ui, rect, layers);
        } else if self.flight.flies() {
            waiting(ui, rect);
        }
        if self.debug {
            self.paint_debug(ui, &painter, rect);
        }
        let secondary = resp.secondary_clicked();
        let click = (resp.clicked() || secondary)
            .then(|| resp.interact_pointer_pos())
            .flatten()
            .and_then(|p| self.pick(rect, p))
            .map(|g| (g, secondary));
        let press = resp.clicked().then(|| resp.interact_pointer_pos()).flatten();
        Input {
            dragged,
            click,
            press,
            secondary,
            hover: resp.hover_pos(),
            over: resp.hovered(),
        }
    }

    /// The map's own pointer: drag pans (with Ctrl or Alt it turns), the
    /// right or middle button turns and tilts, the wheel zooms, two fingers
    /// pinch, twist and tilt. True when the view moved.
    fn map_input(&mut self, ui: &egui::Ui, resp: &egui::Response, layers: &Layers3d<'_>, origin: Pos2) -> bool {
        let local = |p: Pos2| ((p.x - origin.x) as f64, (p.y - origin.y) as f64);
        let mut dragged = false;
        // Two fingers over another view on top (the small flight view) are its.
        let touch = ui
            .input(|i| i.multi_touch())
            .filter(|t| own_touch(ui, resp, t.center_pos));
        if let Some(t) = touch {
            // Two fingers (tablet mode): pinch zooms to the fingers, twisting
            // turns the bearing, sliding up and down tilts.
            let at = local(t.center_pos);
            if (t.zoom_delta - 1.0).abs() > 1e-4 {
                let zoom = (self.cam.zoom + f64::from(t.zoom_delta).log2())
                    .clamp(crate::map3d::camera::MIN_ZOOM, self.closest_zoom());
                self.cam.zoom_at(at.0, at.1, zoom);
            }
            self.cam.bearing = (self.cam.bearing - f64::from(t.rotation_delta).to_degrees()).rem_euclid(360.0);
            self.cam.turn(0.0, f64::from(t.translation_delta.y) * 0.5);
            dragged = true;
        }
        if layers.allow_pan && touch.is_none() && resp.dragged_by(egui::PointerButton::Primary) {
            if let Some(p) = resp.interact_pointer_pos() {
                let d = resp.drag_delta();
                let now = local(p);
                let before = (now.0 - d.x as f64, now.1 - d.y as f64);
                if ui.input(|i| i.modifiers.ctrl || i.modifiers.alt) {
                    self.cam.turn(d.x as f64, d.y as f64);
                } else {
                    self.cam.pan(before, now);
                }
                dragged = true;
            }
        }
        if resp.dragged_by(egui::PointerButton::Secondary) || resp.dragged_by(egui::PointerButton::Middle) {
            let d = resp.drag_delta();
            self.cam.turn(d.x as f64, d.y as f64);
            dragged = true;
        }
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if let (true, Some(p)) = (scroll != 0.0, ui.input(|i| i.pointer.hover_pos())) {
                self.zoom_goal = None;
                let at = local(p);
                let zoom =
                    (self.cam.zoom + scroll as f64 * 0.004).clamp(crate::map3d::camera::MIN_ZOOM, self.closest_zoom());
                self.cam.zoom_at(at.0, at.1, zoom);
            }
        }

        dragged
    }

    /// The flight view's pointer: a drag looks around and lets go back, the
    /// wheel and a pinch bring the chase camera nearer or farther.
    fn fly_input(&mut self, ui: &egui::Ui, resp: &egui::Response) -> bool {
        self.zoom_goal = None;
        self.pitch_goal = None;
        let mut moved = false;
        if resp.dragged() {
            let d = resp.drag_delta();
            self.flight.drag(f64::from(d.x), f64::from(d.y));
            moved = true;
        } else {
            self.flight.release();
        }
        if let Some(t) = ui
            .input(|i| i.multi_touch())
            .filter(|t| own_touch(ui, resp, t.center_pos))
        {
            if (t.zoom_delta - 1.0).abs() > 1e-4 {
                self.flight.zoom(f64::from(t.zoom_delta).ln());
            }
        } else if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                self.flight.zoom(f64::from(scroll) * 0.003);
            }
        }
        moved
    }

    /// The map camera's height: the ground under the centre, and never
    /// under the ground itself.
    fn follow_ground(&mut self) {
        if let Some(h) = self
            .terrain
            .as_ref()
            .and_then(|t| t.height_at(self.cam.lng, self.cam.lat, self.cam.zoom))
            .or_else(|| {
                self.fallback
                    .as_ref()
                    .and_then(|t| t.height_at(self.cam.lng, self.cam.lat, self.cam.zoom))
            })
        {
            self.cam.ground = h;
        }
        {
            let (terrain, fallback) = (&self.terrain, &self.fallback);
            self.cam.keep_above(
                |lng, lat| {
                    terrain
                        .iter()
                        .chain(fallback.iter())
                        .find_map(|t| t.finest_height_at(lng, lat, GROUND_ZOOM as u8))
                },
                KEEP_ABOVE_GROUND,
            );
        }
    }

    /// Back from the flight view to the map: looking down at where the
    /// aircraft was, as the 3D map does.
    fn land_camera(&mut self) {
        self.cam.fly = None;
        self.cam.pitch = crate::map3d::camera::THREE_D_PITCH;
        self.cam.zoom = 17.0f64.min(self.closest_zoom());
        if let Some(h) = self.known_ground(self.cam.lng, self.cam.lat) {
            self.cam.ground = h;
        }
        self.pitch_goal = None;
        self.zoom_goal = None;
    }

    /// Switches the flight view's camera; leaving it brings the map's back.
    pub fn set_flight_mode(&mut self, mode: fly::Mode) {
        self.flight.set_mode(mode);
        if !mode.flies() && self.cam.fly.is_some() {
            self.land_camera();
        }
        self.ctx.request_repaint();
    }

    /// Brings what is out of range back into it, and puts the camera back to
    /// the last sane one when this frame left a number that is not finite,
    /// dropping any easing that was taking it there.
    fn keep_sane(&mut self) {
        self.cam.clamp();
        if self.cam.is_sane() {
            self.sane = Some(self.cam);
            return;
        }
        eprintln!("corvus-gcs: 3D camera reset from {:?}", self.cam);
        self.zoom_goal = None;
        self.pitch_goal = None;
        let size = self.cam.size;
        self.cam = self.sane.unwrap_or(Camera {
            lng: 0.0,
            lat: 0.0,
            zoom: 14.0,
            pitch: crate::map3d::camera::THREE_D_PITCH,
            bearing: 0.0,
            size: (800.0, 600.0),
            ground: 0.0,
            fly: None,
        });
        if size.0.is_finite() && size.1.is_finite() && size.0 > 0.0 && size.1 > 0.0 {
            self.cam.size = size;
        }
    }

    /// Says so when the ground has stayed without imagery and the backend
    /// has had none to give: offline with nothing saved for this place.
    fn watch_blank(&mut self, ui: &egui::Ui, rect: Rect, leaves: usize, blank: usize) {
        let empty = blank * 2 > leaves && self.imagery.failures() > 0;
        if !empty {
            self.blank_since = None;
            return;
        }
        let since = *self.blank_since.get_or_insert_with(std::time::Instant::now);
        if since.elapsed() < std::time::Duration::from_millis(OFFLINE_AFTER_MS) {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(OFFLINE_AFTER_MS));
            return;
        }
        let painter = ui.painter_at(rect);
        let g = crate::ui::style::galley(
            ui,
            OFFLINE_TEXT,
            13.0,
            crate::ui::style::Weight::W500,
            crate::ui::style::text_2(),
            0.0,
        );
        let pill = Rect::from_center_size(
            Pos2::new(rect.center().x, rect.center().y + rect.height() * 0.18),
            g.size() + Vec2::new(32.0, 18.0),
        );
        crate::ui::style::glass_panel(&painter, "offline-3d", pill, egui::CornerRadius::same(255), 0.5);
        painter.galley(
            Pos2::new(pill.center().x - g.size().x / 2.0, pill.center().y - g.size().y / 2.0),
            g,
            crate::ui::style::text_2(),
        );
    }

    /// The counters of the last frame in a corner, and on stderr every 5 s.
    fn paint_debug(&mut self, ui: &egui::Ui, painter: &egui::Painter, rect: Rect) {
        let s = gpu::stats();
        let dt = ui.input(|i| i.unstable_dt) * 1000.0;
        let text = format!(
            "frame {dt:.1} ms  plan {:.1} ms  gl {:.1} ms\nleaves {}  built {}  draws {} ({} imaged)\nmeshes +{} live {}  textures +{} live {}\nribbons {}  deferred {}\nzoom {:.2}  pitch {:.0}  bearing {:.0}",
            s.plan_ms,
            s.submit_ms,
            s.leaves,
            s.built,
            s.draws,
            s.textured,
            s.meshes_uploaded,
            s.live_meshes,
            s.textures_uploaded,
            s.live_textures,
            s.transient,
            s.deferred,
            self.cam.zoom,
            self.cam.pitch,
            self.cam.bearing,
        );
        if self.logged.elapsed().as_secs() >= 5 {
            self.logged = std::time::Instant::now();
            eprintln!("corvus-gcs 3d: {}", text.replace('\n', " | "));
        }
        let galley = painter.layout(text, egui::FontId::monospace(11.0), Color32::WHITE, rect.width() - 28.0);
        let at = Rect::from_min_size(Pos2::new(rect.left() + 14.0, rect.top() + 70.0), galley.size());
        painter.rect_filled(at.expand(6.0), 6, Color32::from_black_alpha(160));
        painter.galley(at.min, galley, Color32::WHITE);
        ui.ctx().request_repaint();
    }

    /// `setSky`: the sky over the horizon in the theme's own greys. At 60
    /// degrees the horizon is off the screen and this draws nothing. Returns
    /// the screen height of the horizon when it is in view.
    fn paint_sky(&self, painter: &egui::Painter, rect: Rect) -> Option<f32> {
        let c = &self.cam;
        let theta = (90.0 - c.pitch).to_radians();
        let y = (c.size.1 / 2.0 - c.focal() * theta.tan()) as f32;
        if y <= 0.0 {
            return None;
        }
        let y = y.min(rect.height());
        let (top, mid, low) = (
            crate::ui::style::surface_3(),
            crate::ui::style::surface_3(),
            crate::ui::style::surface_1(),
        );
        let mut m = Mesh::default();
        let x = [rect.left(), rect.right()];
        for (t, col) in [(0.0, top), (0.4, mid), (1.0, low)] {
            let py = rect.top() + y * t;
            m.colored_vertex(Pos2::new(x[0], py), col);
            m.colored_vertex(Pos2::new(x[1], py), col);
        }
        for i in 0..2u32 {
            let b = i * 2;
            m.add_triangle(b, b + 1, b + 2);
            m.add_triangle(b + 1, b + 3, b + 2);
        }
        painter.add(egui::Shape::mesh(m));
        Some(rect.top() + y)
    }

    /// Extrudes cached GeoJSON cells in view for buildings or trees.
    ///
    /// A cell is made again only when its answer changed or the elevation
    /// under it did (`Terrain::signature`), not whenever elevation arrives
    /// somewhere in view: each remake moves what stands there by the
    /// difference between two tiles, and a pan brings tiles every frame.
    /// While a remake waits for the GPU the mesh it replaced is drawn.
    #[allow(clippy::too_many_arguments)]
    fn feature_items<T: Send + Sync + 'static>(
        cam: &Camera,
        ctx: &egui::Context,
        server: &Server,
        terrain: Option<&Terrain>,
        fallback: Option<&Terrain>,
        terrain_gen: u64,
        frame: u64,
        min_zoom: f64,
        tag: &'static str,
        route_prefix: &'static str,
        weigh: fn(&Vec<T>) -> usize,
        decode: fn(&[u8]) -> Option<Vec<T>>,
        build_mesh: CellMeshBuilder<T>,
        footings_of: Option<FootingBuilder<T>>,
        color: [f32; 3],
        alpha: f32,
        cache_slot: &mut Option<Arc<TileCache<Vec<T>>>>,
        meshes: &mut HashMap<(u32, u32), CellMesh<T>>,
    ) -> Vec<gpu::Item> {
        if cam.zoom < min_zoom && cam.fly.is_none() {
            return Vec::new();
        }
        let reach = match cam.fly {
            Some(f) => f.sight.min(FLY_BUILDING_REACH),
            None => (cam.distance() * BUILDING_REACH).max(BUILDING_REACH_MIN),
        };
        let (min, max) = view_box(cam, reach);
        let (w, s) = cam.geo_of(min.0, min.1);
        let (e, n) = cam.geo_of(max.0, max.1);
        let cache = cache_slot.get_or_insert_with(|| {
            Arc::new(TileCache::weighed_with_path(
                ctx,
                server,
                FEATURE_CELL_CAP,
                weigh,
                FEATURE_CELL_BYTES,
                move |k| format!("{route_prefix}/{}/{}/{}.json", k.1, k.2, k.3),
                std::time::Duration::from_secs(buildings::RETRY_SECS),
                decode,
            ))
        });
        let mut cells: Vec<DecodedCell<T>> = Vec::new();
        let mut retry_in: Option<std::time::Duration> = None;
        for (x, y) in buildings::cells_in((w, s, e, n), (cam.lng, cam.lat)) {
            let key = (tag.to_string(), buildings::CELL_Z, x, y);
            if let Some(cell) = cache.get(&key) {
                cells.push(((x, y), cell));
            } else if let Some(wait) = cache.next_retry(&key) {
                retry_in = Some(retry_in.map_or(wait, |m| m.min(wait)));
            }
        }
        cache.trim();
        if let Some(wait) = retry_in {
            ctx.request_repaint_after(wait.max(std::time::Duration::from_millis(50)));
        }
        let z = GROUND_ZOOM as u8;
        let ground_at = |lng: f64, lat: f64| -> Option<f64> {
            terrain
                .and_then(|t| t.finest_height_at(lng, lat, z))
                .or_else(|| fallback.and_then(|t| t.finest_height_at(lng, lat, z)))
        };
        // The bare relief under a surface model, which trees are fused onto.
        let surface = terrain.filter(|t| t.spec.surface);
        let bare_at = |lng: f64, lat: f64| -> Option<f64> {
            surface.and(fallback).and_then(|f| f.height_at(lng, lat, GROUND_ZOOM))
        };
        let sig_of = |x: u32, y: u32| -> u64 {
            if terrain.is_none() && fallback.is_none() {
                return terrain_gen;
            }
            let a = terrain.map_or(0, |t| t.signature(buildings::CELL_Z, x, y));
            let b = fallback.map_or(0, |t| t.signature(buildings::CELL_Z, x, y));
            a ^ b.rotate_left(29)
        };
        let footings_of = footings_of.filter(|_| surface.is_some());
        let mut items = Vec::new();
        let mut made = 0;
        let item_of = |x: u32, y: u32, entry: &CellMesh<T>| {
            entry.mesh.as_ref().map(|mesh| gpu::Item {
                mesh: mesh.clone(),
                origin: tile_mercator(buildings::CELL_Z, f64::from(x), f64::from(y)),
                texture: None,
                uv: [0.0, 0.0, 1.0, 1.0],
                fallback: None,
                previous: entry.previous.as_ref().map(|p| p.0.clone()),
                flat: false,
                color,
                alpha,
                transient: false,
                volume: false,
            })
        };
        for ((x, y), cell) in cells {
            let origin = tile_mercator(buildings::CELL_Z, f64::from(x), f64::from(y));
            if let Some(entry) = meshes.get_mut(&(x, y)) {
                entry.used = frame;
                if entry.previous.as_ref().is_some_and(|p| p.1 < frame) {
                    entry.previous = None;
                }
                let same_cell = Arc::ptr_eq(&entry.cell, &cell);
                let mut sig = None;
                if same_cell && entry.terrain_gen != terrain_gen && entry.mesh.is_some() {
                    let now = sig_of(x, y);
                    sig = Some(now);
                    if now == entry.terrain_sig {
                        entry.terrain_gen = terrain_gen;
                    }
                }
                let fresh = same_cell && entry.terrain_gen == terrain_gen && (entry.mesh.is_some() || cell.is_empty());
                if !fresh {
                    if made < CELL_MESHES_PER_FRAME {
                        made += 1;
                        let old = entry.mesh.as_deref().filter(|_| same_cell);
                        let rebuilt = build_mesh(&cell, origin, &ground_at, &bare_at)
                            .map(|m| Arc::new(eased_from(m, old, std::time::Instant::now())));
                        entry.terrain_sig = sig.unwrap_or_else(|| sig_of(x, y));
                        entry.terrain_gen = terrain_gen;
                        entry.footings = footings_of.map(|f| Arc::new(f(&cell, &ground_at)));
                        entry.cell = cell;
                        if rebuilt.is_some() || !same_cell {
                            entry.previous = entry.mesh.take().map(|m| (m, frame + PREVIOUS_FRAMES));
                            entry.mesh = rebuilt;
                        }
                    } else {
                        ctx.request_repaint();
                    }
                }
                items.extend(item_of(x, y, entry));
                continue;
            }
            if made >= CELL_MESHES_PER_FRAME {
                ctx.request_repaint();
                continue;
            }
            made += 1;
            let entry = CellMesh {
                mesh: build_mesh(&cell, origin, &ground_at, &bare_at).map(Arc::new),
                footings: footings_of.map(|f| Arc::new(f(&cell, &ground_at))),
                cell,
                terrain_gen,
                terrain_sig: sig_of(x, y),
                previous: None,
                used: frame,
            };
            items.extend(item_of(x, y, &entry));
            meshes.insert((x, y), entry);
        }
        if meshes.len() > buildings::MAX_CELLS * 2 {
            meshes.retain(|_, m| m.used + 15 >= frame);
        }
        items
    }

    /// The OSM buildings of the cells in view, when the full 3D is on and
    /// the zoom is close enough for them to be more than slivers.
    fn building_items(&mut self) -> Vec<gpu::Item> {
        if !self.full {
            return Vec::new();
        }
        let terrain_gen = self.terrain_generation();
        Self::feature_items(
            &self.cam,
            &self.ctx,
            &self.server,
            self.terrain.as_deref(),
            self.fallback.as_deref(),
            terrain_gen,
            self.frame,
            buildings::MIN_ZOOM,
            "b",
            "/api/buildings",
            |list: &Vec<Building>| buildings::bytes_of(list),
            buildings::decode,
            buildings::cell_mesh,
            Some(buildings::footings),
            buildings::color(),
            buildings::opacity(),
            &mut self.buildings,
            &mut self.cell_meshes,
        )
    }

    /// The OSM trees of the cells in view, when Trees is switched on.
    fn tree_items(&mut self) -> Vec<gpu::Item> {
        if !self.trees_on {
            return Vec::new();
        }
        let terrain_gen = self.terrain_generation();
        Self::feature_items(
            &self.cam,
            &self.ctx,
            &self.server,
            self.terrain.as_deref(),
            self.fallback.as_deref(),
            terrain_gen,
            self.frame,
            trees::MIN_ZOOM,
            "t",
            "/api/trees",
            |list: &Vec<Tree>| trees::bytes_of(list),
            trees::decode,
            trees::cell_mesh,
            None,
            trees::color(),
            trees::opacity(),
            &mut self.trees,
            &mut self.tree_meshes,
        )
    }

    fn screen_of(&self, origin: Pos2, p: V3) -> Option<Pos2> {
        self.cam
            .project(p)
            .map(|s| Pos2::new(origin.x + s.x as f32, origin.y + s.y as f32))
    }

    /// The longitude and latitude of the ground under screen point `p`, on
    /// the plane of the centre's ground.
    pub fn pick(&self, rect: Rect, p: Pos2) -> Option<[f64; 2]> {
        let (x, y) = (f64::from(p.x - rect.min.x), f64::from(p.y - rect.min.y));
        let mut up = 0.0;
        let mut hit = self.cam.ground_at(x, y, up)?;
        // The ray meets the relief, not the plane of the centre: step the
        // plane to the ground found under the last hit.
        for _ in 0..6 {
            let (lng, lat) = self.cam.geo_of(hit.0, hit.1);
            let next = self.ground_at(lng, lat) - self.cam.ground;
            if (next - up).abs() < 0.5 {
                break;
            }
            up = next;
            match self.cam.ground_at(x, y, up) {
                Some(h) => hit = h,
                None => break,
            }
        }
        let (lng, lat) = self.cam.geo_of(hit.0, hit.1);
        Some([lng, lat])
    }

    /// Where a place on the ground is on screen, when the camera sees it.
    pub fn place_on_screen(&self, rect: Rect, p: [f64; 2]) -> Option<Pos2> {
        let h = self.ground_at(p[0], p[1]);
        let at = self.cam.local_of(p[0], p[1], h);
        if self.hidden(at) {
            return None;
        }
        self.screen_of(rect.min, at)
    }

    /// Whether the ground between the camera and `target` (local metres) is
    /// higher than the line of sight: a hill in front of it.
    fn hidden(&self, target: V3) -> bool {
        line_blocked(&self.cam, target, &|lng, lat| self.ground_at(lng, lat))
    }

    /// The flown track as geometry the depth test can hide behind a hill:
    /// ribbons, a dark casing and the colour on top, earlier flights quieter.
    fn line_items(&mut self, layers: &Layers3d<'_>) -> Vec<gpu::Item> {
        let rgb = |c: Color32| {
            [
                f32::from(c.r()) / 255.0,
                f32::from(c.g()) / 255.0,
                f32::from(c.b()) / 255.0,
            ]
        };
        let centre = crate::map3d::camera::mercator(self.cam.lng, self.cam.lat);
        let mut items = Vec::new();
        let generation = self.terrain_generation();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(TRAIL_MS);
        let flights = layers
            .track
            .past
            .iter()
            .zip(&layers.past_colors)
            .enumerate()
            .map(|(i, (f, c))| (i, f.as_slice(), *c, true))
            .chain(std::iter::once((
                usize::MAX,
                layers.track.current.as_slice(),
                layers.track_color,
                false,
            )));
        let by_speed = layers.by_speed.map(|(which, scale)| (trail_key(which), scale));
        for (key, raw, color, past) in flights {
            let scale = by_speed.filter(|(k, _)| *k == key).map(|(_, s)| s);
            // By speed the last flight is the one to look at, not a quieter earlier one.
            let past = past && scale.is_none();
            let mut trail = self.trails.remove(&key).unwrap_or_default();
            trail.follow(raw, generation);
            trail.lay(&|lng, lat| self.ground_at(lng, lat), until);
            if !trail.settled() {
                self.ctx.request_repaint();
            }
            trail.used = self.frame;
            for air in [false, true].into_iter().filter(|a| !a || layers.in_air) {
                let local: Vec<V3> = trail
                    .laid()
                    .map(|(p, ground)| {
                        let up = if air { p.alt.unwrap_or(0.0) } else { 0.0 };
                        self.cam.local_of(p.lng, p.lat, ground + up)
                    })
                    .collect();
                let strokes = trail_strokes(past, air, layers.in_air, rgb(color));
                let coloured = scale.filter(|_| air || !layers.in_air).map(|scale| {
                    let flight: Vec<_> = trail.laid().map(|(p, _)| *p).collect();
                    speed_runs(&flight, &local, scale)
                });
                let mut meshes = Vec::new();
                for (i, (width, color, alpha)) in strokes.into_iter().enumerate() {
                    let width = width * layers.track_width;
                    match coloured.as_ref().filter(|_| i == 1) {
                        Some(tones) => meshes.extend(tones.iter().filter_map(|(tone, runs)| {
                            let mesh = overlays::ribbons(runs, width, &self.cam, self.cam.ground)?;
                            Some((mesh, rgb(*tone), alpha))
                        })),
                        None => meshes.extend(
                            ribbon::build(&local, width, &self.cam, self.cam.ground).map(|mesh| (mesh, color, alpha)),
                        ),
                    }
                }
                for ((verts, indices), color, alpha) in meshes {
                    items.push(gpu::Item {
                        mesh: Arc::new(gpu::MeshData::new(verts, indices)),
                        origin: centre,
                        texture: None,
                        uv: [0.0, 0.0, 1.0, 1.0],
                        fallback: None,
                        previous: None,
                        flat: false,
                        color,
                        alpha,
                        transient: true,
                        volume: false,
                    });
                }
            }
            self.trails.insert(key, trail);
        }
        let frame = self.frame;
        self.trails.retain(|_, t| t.used + 2 >= frame);
        items
    }

    /// The place on the flight coloured by speed nearest to the pointer `q`,
    /// where it is on screen and what was flown there; none behind a hill.
    pub fn speed_at(
        &self,
        rect: Rect,
        q: Pos2,
        which: crate::map::SpeedFlight,
        scale: crate::map::speed::Scale,
        in_air: bool,
    ) -> Option<(Pos2, crate::data::track::Point)> {
        use crate::map::speed::{nearest, Line};
        let up = |p: &crate::data::track::Point| if in_air { p.alt.unwrap_or(0.0) } else { 0.0 };
        let trail = self.trails.get(&trail_key(which))?;
        let (mut pts, mut flight) = (Vec::new(), Vec::new());
        let mut best: Option<(Pos2, crate::data::track::Point)> = None;
        let mut look = |pts: &mut Vec<Pos2>, flight: &mut Vec<_>| {
            let line = Line {
                pts: std::mem::take(pts),
                flight,
                scale,
            };
            if let Some(hit) = nearest(&line, q) {
                if best.is_none_or(|b| hit.0.distance(q) < b.0.distance(q)) {
                    best = Some(hit);
                }
            }
            flight.clear();
        };
        // A stretch behind the camera cuts the line in two.
        for (p, ground) in trail.laid() {
            match self.screen_of(rect.min, self.cam.local_of(p.lng, p.lat, ground + up(p))) {
                Some(at) => {
                    pts.push(at);
                    flight.push(*p);
                }
                None => look(&mut pts, &mut flight),
            }
        }
        look(&mut pts, &mut flight);
        let (at, p) = best?;
        let ground = self.ground_at(p.lng, p.lat);
        (!self.hidden(self.cam.local_of(p.lng, p.lat, ground + up(&p)))).then_some((at, p))
    }

    /// The highest thing at a place, above sea level: the ground (with
    /// what a surface model holds), and the buildings and trees shown.
    fn surface_at(&self, lng: f64, lat: f64) -> Option<f64> {
        let ground = self.known_ground(lng, lat)?;
        // A building stands on the bare ground, which an own surface model is not.
        let bare = self
            .terrain
            .as_ref()
            .and(self.fallback.as_ref())
            .and_then(|f| f.height_at(lng, lat, GROUND_ZOOM))
            .unwrap_or(ground);
        let mut top = ground;
        let cell = buildings::cells_in((lng, lat, lng, lat), (lng, lat)).into_iter().next();
        if let (true, Some(cache), Some((x, y))) = (self.full, self.buildings.as_ref(), cell) {
            if let Some(list) = cache.peek(&("b".to_string(), buildings::CELL_Z, x, y)) {
                for b in list.iter() {
                    if bare + b.height > top && fly::inside(&b.ring, lng, lat) {
                        top = bare + b.height;
                    }
                }
            }
        }
        if let (true, Some(cache), Some((x, y))) = (self.trees_on, self.trees.as_ref(), cell) {
            if let Some(list) = cache.peek(&("t".to_string(), buildings::CELL_Z, x, y)) {
                let k = lat.to_radians().cos();
                for t in list.iter() {
                    let east = (t.lng - lng) * 111_320.0 * k;
                    let north = (t.lat - lat) * 111_320.0;
                    if bare + t.height > top && east * east + north * north <= t.crown * t.crown {
                        top = bare + t.height;
                    }
                }
            }
        }
        Some(top)
    }

    /// The readouts of the flight view and the warning of an obstacle ahead.
    fn read_out(&mut self, ui: &egui::Ui, rect: Rect, layers: &Layers3d<'_>) {
        let Some(pose) = self.flight.pose else { return };
        let course = self.flight.course().unwrap_or(pose.heading);
        let surface = |lng: f64, lat: f64| self.surface_at(lng, lat);
        let obstacle = self
            .flight
            .warn_on
            .then(|| fly::obstacle_ahead(&pose, course, self.flight.warn, &surface))
            .flatten();
        let hud = fly::Hud {
            agl: self.known_ground(pose.lng, pose.lat).map(|g| pose.amsl - g),
            amsl: pose.amsl,
            groundspeed: pose.groundspeed,
            heading: pose.heading,
            obstacle,
        };
        let (top, bottom) = layers.room;
        let free = Rect::from_min_max(
            Pos2::new(rect.left(), rect.top() + top.clamp(0.0, rect.height() * 0.4)),
            Pos2::new(rect.right(), rect.bottom() - bottom.clamp(0.0, rect.height() * 0.4)),
        );
        let compact = rect.width() < 520.0;
        fly::paint_hud(ui, free, &hud, &layers.units, compact, if compact { 0.0 } else { 62.0 });
        self.hud = Some(hud);
    }

    /// Sets how far the flight view sees, and keeps it.
    pub fn set_sight(&mut self, metres: f64) {
        self.user_set_flight = true;
        self.flight.sight = metres;
        self.save_flight();
    }

    /// Turns the warning of an obstacle ahead on or off, and keeps it.
    pub fn set_warning_on(&mut self, on: bool) {
        self.user_set_flight = true;
        self.flight.warn_on = on;
        self.save_flight();
    }

    /// Sets how near an obstacle ahead brings up the warning, and keeps it.
    pub fn set_warning(&mut self, metres: f64) {
        self.user_set_flight = true;
        self.flight.warn = metres;
        self.save_flight();
    }

    fn save_flight(&self) {
        self.ctx.request_repaint();
        let s = self.server.clone();
        let body = serde_json::json!({"map": {
            "fly_sight": format!("{}", self.flight.sight),
            "fly_warning": format!("{}", self.flight.warn),
            "fly_warning_on": if self.flight.warn_on { "on" } else { "off" },
        }});
        std::thread::spawn(move || {
            let _ = http::post_json(&s, "/api/config", &body);
        });
    }

    fn paint_layers(&self, painter: &egui::Painter, origin: Pos2, layers: &Layers3d<'_>, flying: bool) {
        let cam = &self.cam;
        if let Some((lng, lat)) = layers.home {
            let at = cam.local_of(lng, lat, self.ground_at(lng, lat));
            if let (false, Some(p)) = (self.hidden(at), self.screen_of(origin, at)) {
                crate::map::paint_home(painter, p);
            }
        }
        // Flying, the aircraft is the model behind the camera or the camera itself.
        if let Some((lng, lat)) = layers.vehicle.filter(|_| !flying) {
            let base = self.ground_at(lng, lat);
            let ground = cam.local_of(lng, lat, base);
            let air = cam.local_of(lng, lat, base + layers.height);
            if let (false, Some(g), Some(a)) = (
                self.hidden(air),
                self.screen_of(origin, ground),
                self.screen_of(origin, air),
            ) {
                painter.line_segment([g, a], Stroke::new(1.0, Color32::from_black_alpha(110)));
                painter.circle_filled(g, 3.0, Color32::from_black_alpha(90));
                crate::map::paint_vehicle_in(
                    painter,
                    a,
                    layers.heading - cam.bearing as f32,
                    layers.vehicle_color,
                    1.0,
                    true,
                    1.0,
                );
            }
        }
    }
}

/// Whether the saved config asks for the obstacle warning. A distance saved
/// before there was a switch does not: the warning starts off.
fn warning_on(config: Option<&serde_json::Value>) -> bool {
    config
        .and_then(|c| c.pointer("/config/map/fly_warning_on"))
        .and_then(serde_json::Value::as_str)
        == Some("on")
}

/// Drops an elevation model off the interface thread: its loaders may sit in a
/// request on a bad network for seconds. Joined when the map goes.
#[derive(Default)]
struct Retired(Vec<std::thread::JoinHandle<()>>);

impl Retired {
    fn put(&mut self, old: Vec<Arc<Terrain>>) {
        self.0.retain(|t| !t.is_finished());
        if !old.is_empty() {
            self.0.push(std::thread::spawn(move || drop(old)));
        }
    }
}

impl Drop for Retired {
    fn drop(&mut self) {
        for t in self.0.drain(..) {
            let _ = t.join();
        }
    }
}

/// The height above sea level of the ground at a place, from the chosen
/// model and then the default one, as finely as either has loaded.
fn height_in(terrain: Option<&Terrain>, fallback: Option<&Terrain>, lng: f64, lat: f64) -> Option<f64> {
    let z = GROUND_ZOOM as u8;
    terrain
        .and_then(|t| t.finest_height_at(lng, lat, z))
        .or_else(|| fallback.and_then(|t| t.finest_height_at(lng, lat, z)))
}

/// The aircraft's model for the chase camera, lit, in its colour.
fn model_items(pose: &fly::Pose, color: Color32) -> Vec<gpu::Item> {
    let (body, dark, origin) = fly::model(pose);
    let rgb = [
        f32::from(color.r()) / 255.0,
        f32::from(color.g()) / 255.0,
        f32::from(color.b()) / 255.0,
    ];
    [(body, rgb), (dark, [0.16, 0.17, 0.19])]
        .into_iter()
        .map(|(mesh, color)| gpu::Item {
            mesh: Arc::new(mesh),
            origin,
            texture: None,
            uv: [0.0, 0.0, 1.0, 1.0],
            fallback: None,
            previous: None,
            flat: false,
            color,
            alpha: 1.0,
            transient: true,
            volume: false,
        })
        .collect()
}

/// The flight view has no aircraft to fly with: it says so in the middle.
fn waiting(ui: &egui::Ui, rect: Rect) {
    let painter = ui.painter_at(rect);
    let g = crate::ui::style::galley(
        ui,
        "Waiting for the aircraft's position",
        13.0,
        crate::ui::style::Weight::W500,
        crate::ui::style::text_2(),
        0.0,
    );
    let pill = Rect::from_center_size(rect.center(), g.size() + Vec2::new(32.0, 18.0));
    crate::ui::style::glass_panel(&painter, "fly-waiting", pill, egui::CornerRadius::same(255), 0.5);
    painter.galley(pill.center() - g.size() / 2.0, g, crate::ui::style::text_2());
}

/// Which trail holds a flight: an earlier one its index, the one in progress the last key.
fn trail_key(which: crate::map::SpeedFlight) -> usize {
    match which {
        crate::map::SpeedFlight::Current => usize::MAX,
        crate::map::SpeedFlight::Past(i) => i,
    }
}

/// The stretches of a flight by their colour, one entry a colour: `local` is
/// where each point of `flight` is drawn.
fn speed_runs(
    flight: &[crate::data::track::Point],
    local: &[V3],
    scale: crate::map::speed::Scale,
) -> Vec<(Color32, Vec<Vec<V3>>)> {
    let mut tones: Vec<(Color32, Vec<Vec<V3>>)> = Vec::new();
    for (tone, range) in crate::map::speed::runs(flight, scale) {
        let Some(run) = local.get(range).map(<[V3]>::to_vec) else {
            continue;
        };
        match tones.iter_mut().find(|(t, _)| *t == tone) {
            Some((_, runs)) => runs.push(run),
            None => tones.push((tone, vec![run])),
        }
    }
    tones
}

/// Whether the ground, as `ground` gives its height above sea level at a
/// longitude and latitude, rises above the straight line from the camera to
/// `target` (local metres). The last 3 percent of the line is not tested, so
/// the ground a marker stands on does not hide it.
/// The ribbons of a flown track, casing first, each as (width on the screen
/// at the normal track width, colour, opacity). With the line in the air
/// shown, the track on the ground is only its soft shadow; without it, the
/// track on the ground is the line.
fn trail_strokes(past: bool, air: bool, air_shown: bool, color: [f32; 3]) -> Vec<(f64, [f32; 3], f32)> {
    const DARK: [f32; 3] = [0.0, 0.0, 0.0];
    match (air, air_shown, past) {
        (false, true, false) => vec![(4.0, DARK, 0.3)],
        (false, true, true) => vec![(3.5, DARK, 0.2)],
        (_, _, false) => vec![(7.0, DARK, 0.5), (4.0, color, 1.0)],
        (_, _, true) => vec![(6.0, DARK, 0.4), (3.2, color, 0.85)],
    }
}

fn line_blocked(cam: &Camera, target: V3, ground: &dyn Fn(f64, f64) -> f64) -> bool {
    let view = cam.view();
    const STEPS: usize = 48;
    for i in 1..STEPS {
        let t = i as f64 / STEPS as f64;
        if t > 0.97 {
            break;
        }
        let p = [
            view.pos[0] + (target[0] - view.pos[0]) * t,
            view.pos[1] + (target[1] - view.pos[1]) * t,
            view.pos[2] + (target[2] - view.pos[2]) * t,
        ];
        let (lng, lat) = cam.geo_of(p[0], p[1]);
        if ground(lng, lat) - cam.ground > p[2] + 1.0 {
            return true;
        }
    }
    false
}

/// The ground a camera sees, as east and north metres around its centre,
/// no farther than `reach`: the screen's corners and edges met with the
/// ground, with relief above and below it, and past the horizon the level
/// out to `reach`. A flying camera adds the ground under itself.
fn view_box(c: &Camera, reach: f64) -> ((f64, f64), (f64, f64)) {
    let mut min = (f64::MAX, f64::MAX);
    let mut max = (f64::MIN, f64::MIN);
    let (w, h) = c.size;
    let mut hits = Vec::with_capacity(24);
    for (sx, sy) in [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h), (w / 2.0, 0.0), (w / 2.0, h)] {
        hits.push(c.ground_or_reach(sx, sy, 0.0, reach));
        // The ground is not a plane: a ridge near the bottom of the view
        // meets the ray sooner than the plane does, a valley later.
        hits.extend(RELIEF.iter().filter_map(|up| c.ground_at(sx, sy, *up)));
    }
    if c.fly.is_some() {
        let eye = c.view().pos;
        hits.push((eye[0], eye[1]));
    }
    for (e, n) in hits {
        let (e, n) = (e.clamp(-reach, reach), n.clamp(-reach, reach));
        min = (min.0.min(e), min.1.min(n));
        max = (max.0.max(e), max.1.max(n));
    }
    (min, max)
}

/// The fog over the far ground at the horizon (`fog-ground-blend`): a band
/// that fades from the sky's colour into the ground below it.
fn haze(painter: &egui::Painter, rect: Rect, horizon: f32) {
    let band = (rect.height() * 0.12).min(rect.bottom() - horizon);
    if band <= 1.0 {
        return;
    }
    let fog = crate::ui::style::bg();
    let mut m = Mesh::default();
    let top = Color32::from_rgba_unmultiplied(fog.r(), fog.g(), fog.b(), 150);
    let none = Color32::from_rgba_unmultiplied(fog.r(), fog.g(), fog.b(), 0);
    for (y, c) in [(horizon, top), (horizon + band, none)] {
        m.colored_vertex(Pos2::new(rect.left(), y), c);
        m.colored_vertex(Pos2::new(rect.right(), y), c);
    }
    m.add_triangle(0, 1, 2);
    m.add_triangle(1, 3, 2);
    painter.add(egui::Shape::mesh(m));
}

/// Whether this frame has built all the leaf meshes it may.
fn over_budget(builds: usize, started: std::time::Instant) -> bool {
    builds >= MESH_BUILDS_PER_FRAME || started.elapsed().as_millis() >= MESH_BUILD_MS
}

/// The mesh of a leaf: a `GRID` by `GRID` height field with a skirt hanging
/// from each edge, around the leaf's north-west corner. Texture coordinates
/// run 0 to 1 over the leaf; the shade bakes the hillshade in.
fn build_leaf(l: Leaf, dem: Option<&Dem>, carve: &Carve, k: f64) -> MeshData {
    let n = GRID + 1;
    // One more row and column of heights all round, so the shade of an edge
    // vertex is read across the edge and matches the leaf next to it.
    let m = n + 2;
    let mut padded = vec![0f32; m * m];
    if let Some((tile, (u0, v0, size))) = dem {
        for j in 0..m {
            for i in 0..m {
                let (u, v) = ((i as f64 - 1.0) / GRID as f64, (j as f64 - 1.0) / GRID as f64);
                padded[j * m + i] = tile.sample(u0 + u * size, v0 + v * size);
            }
        }
    }
    let side = 2.0 * std::f64::consts::PI * crate::map3d::camera::R / 2f64.powi(i32::from(l.z));
    let carve_trees = &carve.trees;
    if let (Some(_), Some((bare_tile, (bu0, bv0, bsize))), true) = (dem, &carve.bare, !carve_trees.is_empty()) {
        let (ox, oy) = tile_mercator(l.z, l.x_world(), f64::from(l.y));
        for j in 0..m {
            for i in 0..m {
                let (u, v) = ((i as f64 - 1.0) / GRID as f64, (j as f64 - 1.0) / GRID as f64);
                let (vx, vy) = (ox + u * side, oy - v * side);
                let mut w_max = 0.0f64;
                for &(tmx, tmy, tr) in carve_trees.iter() {
                    let dist = (vx - tmx).hypot(vy - tmy);
                    let inner = tr * 1.05;
                    let outer = tr * 1.75;
                    if dist < outer {
                        let w = if dist <= inner {
                            1.0
                        } else {
                            let t = 1.0 - (dist - inner) / (outer - inner);
                            t * t * (3.0 - 2.0 * t)
                        };
                        w_max = w_max.max(w);
                        if w_max >= 1.0 {
                            break;
                        }
                    }
                }
                if w_max > 0.0 {
                    let idx = j * m + i;
                    let bare_h = bare_tile.sample(bu0 + u * bsize, bv0 + v * bsize);
                    let dom_h = padded[idx];
                    if dom_h > bare_h + 1.5 {
                        padded[idx] = dom_h + (bare_h - dom_h) * (w_max as f32);
                    }
                }
            }
        }
    }
    if dem.is_some() && !carve.footings.is_empty() {
        // Under a building the surface model holds its roof: the ground is
        // taken down to the street it stands on, so the walls drawn there
        // neither show the model's copy through them nor fight its roof.
        let (ox, oy) = tile_mercator(l.z, l.x_world(), f64::from(l.y));
        let margin = FOOTING_MARGIN_M / k;
        for j in 0..m {
            for i in 0..m {
                let (u, v) = ((i as f64 - 1.0) / GRID as f64, (j as f64 - 1.0) / GRID as f64);
                let p = (ox + u * side, oy - v * side);
                for f in &carve.footings {
                    if p.0 >= f.min.0 - margin
                        && p.0 <= f.max.0 + margin
                        && p.1 >= f.min.1 - margin
                        && p.1 <= f.max.1 + margin
                        && buildings::covers(&f.ring, p, margin)
                    {
                        let h = &mut padded[j * m + i];
                        *h = h.min(f.ground);
                    }
                }
            }
        }
    }
    let heights: Vec<f32> = (0..n * n).map(|q| padded[(q / n + 1) * m + q % n + 1]).collect();
    let step = side * k / GRID as f64;
    let shade_at = |i: usize, j: usize| -> f32 {
        if dem.is_none() {
            return 1.0;
        }
        let h = |i: usize, j: usize| f64::from(padded[j * m + i]);
        let (pi, pj) = (i + 1, j + 1);
        let dzde = (h(pi + 1, pj) - h(pi - 1, pj)) / (2.0 * step);
        let dzdn = -(h(pi, pj + 1) - h(pi, pj - 1)) / (2.0 * step);
        let len = (dzde * dzde + dzdn * dzdn + 1.0).sqrt();
        let lit = (-dzde * LIGHT[0] - dzdn * LIGHT[1] + LIGHT[2]) / len;
        1.0 - SHADE * ((LIGHT[2] - lit) / LIGHT[2]).clamp(0.0, 1.0) as f32
    };
    let vertex = |i: usize, j: usize, drop: f32, shade: f32| -> [f32; FLOATS] {
        let (u, v) = (i as f32 / GRID as f32, j as f32 / GRID as f32);
        [
            (f64::from(u) * side) as f32,
            (-f64::from(v) * side) as f32,
            heights[j * n + i] - drop,
            u,
            v,
            shade,
        ]
    };
    let mut verts: Vec<f32> = Vec::with_capacity(n * n * FLOATS * 2);
    for j in 0..n {
        for i in 0..n {
            verts.extend_from_slice(&vertex(i, j, 0.0, shade_at(i, j)));
        }
    }
    // Skirts: the edges of a leaf hang down, so a neighbour from another
    // elevation model or another level of detail leaves no crack between.
    let drop = (step * GRID as f64 * 0.05).max(25.0) as f32;
    let mut edges: Vec<((usize, usize), (usize, usize))> = Vec::new();
    for t in 0..GRID {
        edges.push(((t, 0), (t + 1, 0)));
        edges.push(((t, GRID), (t + 1, GRID)));
        edges.push(((0, t), (0, t + 1)));
        edges.push(((GRID, t), (GRID, t + 1)));
    }
    for ((ai, aj), (bi, bj)) in edges {
        for (i, j, dr) in [(ai, aj, 0.0), (bi, bj, 0.0), (bi, bj, drop), (ai, aj, drop)] {
            verts.extend_from_slice(&vertex(i, j, dr, shade_at(i, j) * 0.75));
        }
    }
    MeshData::new(verts, leaf_indices())
}

/// The triangles of every leaf: the grid, then a quad a skirt segment, in
/// the order `build_leaf` lays the vertices. One list for all of them.
fn leaf_indices() -> Arc<[u32]> {
    static INDICES: std::sync::OnceLock<Arc<[u32]>> = std::sync::OnceLock::new();
    INDICES
        .get_or_init(|| {
            let n = GRID + 1;
            let mut indices: Vec<u32> = Vec::with_capacity(GRID * GRID * 6 + GRID * 24);
            for j in 0..GRID {
                for i in 0..GRID {
                    let a = (j * n + i) as u32;
                    let (b, c, d) = (a + 1, a + n as u32 + 1, a + n as u32);
                    indices.extend_from_slice(&[a, b, c, a, c, d]);
                }
            }
            for s in 0..GRID * 4 {
                let base = (n * n + s * 4) as u32;
                indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
            }
            indices.into()
        })
        .clone()
}

/// For every vertex `build_leaf` lays, the grid point (row by row) whose
/// height it carries: itself on the grid, the edge point a skirt hangs from.
fn leaf_vertex_grid() -> &'static [u32] {
    static GRID_OF: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    GRID_OF.get_or_init(|| {
        let n = GRID + 1;
        let at = |i: usize, j: usize| (j * n + i) as u32;
        let mut out: Vec<u32> = (0..(n * n) as u32).collect();
        for t in 0..GRID {
            for ((ai, aj), (bi, bj)) in [
                ((t, 0), (t + 1, 0)),
                ((t, GRID), (t + 1, GRID)),
                ((0, t), (0, t + 1)),
                ((GRID, t), (GRID, t + 1)),
            ] {
                out.extend_from_slice(&[at(ai, aj), at(bi, bj), at(bi, bj), at(ai, aj)]);
            }
        }
        out
    })
}

/// A mesh of the same buildings or trees made again on new ground, easing
/// in from where `old` stands at `now`, so it moves with the ground under it
/// instead of jumping ahead of it. One of another shape comes in as it is.
fn eased_from(new: MeshData, old: Option<&MeshData>, now: std::time::Instant) -> MeshData {
    let Some(old) = old.filter(|o| o.verts.len() == new.verts.len()) else {
        return new;
    };
    let same_place = old
        .verts
        .as_chunks::<FLOATS>()
        .0
        .iter()
        .zip(new.verts.as_chunks::<FLOATS>().0)
        .all(|(a, b)| a[0] == b[0] && a[1] == b[1]);
    if !same_place {
        return new;
    }
    let delta = (0..new.verts.len() / FLOATS)
        .map(|v| old.height_now(v, now).unwrap_or(0.0) - new.verts[v * FLOATS + 2])
        .collect();
    new.with_morph(delta, now)
}

/// The heights a leaf mesh shows at `now` on its grid, row by row.
fn grid_now(mesh: &MeshData, now: std::time::Instant) -> Vec<f32> {
    let n = GRID + 1;
    (0..n * n).map(|v| mesh.height_now(v, now).unwrap_or(0.0)).collect()
}

/// The height of a leaf's surface at grid position `(gx, gy)` (0 to `GRID`),
/// on the triangles `leaf_indices` draws, from its grid heights.
fn sample_grid(grid: &[f32], gx: f32, gy: f32) -> f32 {
    let n = GRID + 1;
    let (gx, gy) = (gx.clamp(0.0, GRID as f32), gy.clamp(0.0, GRID as f32));
    let (i, j) = ((gx.floor() as usize).min(GRID - 1), (gy.floor() as usize).min(GRID - 1));
    let (s, t) = (gx - i as f32, gy - j as f32);
    let h = |i: usize, j: usize| grid.get(j * n + i).copied().unwrap_or(0.0);
    let (a, b, c, d) = (h(i, j), h(i + 1, j), h(i + 1, j + 1), h(i, j + 1));
    if s >= t {
        a + s * (b - a) + t * (c - b)
    } else {
        a + t * (d - a) + s * (c - d)
    }
}

/// Per vertex of a new leaf mesh, how far the shape shown before (`from`,
/// its grid heights) lay above it.
fn leaf_delta(mesh: &MeshData, from: &[f32]) -> Vec<f32> {
    leaf_vertex_grid()
        .iter()
        .map(|&g| {
            let g = g as usize;
            let own = mesh.verts.get(g * FLOATS + 2).copied().unwrap_or(0.0);
            from.get(g).map_or(0.0, |f| f - own)
        })
        .collect()
}

/// The part of ancestor tile at zoom `z` that leaf `l` covers, in texture
/// coordinates.
fn uv_of(l: Leaf, z: u8) -> Rect {
    let d = l.z - z.min(l.z);
    let n = (1u32 << d) as f32;
    let (fx, fy) = ((l.x & ((1 << d) - 1)) as f32, (l.y & ((1 << d) - 1)) as f32);
    Rect::from_min_size(Pos2::new(fx / n, fy / n), Vec2::splat(1.0 / n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_obstacle_warning_is_off_until_it_is_switched_on() {
        use serde_json::json;
        assert!(!fly::Flight::default().warn_on);
        assert!(!warning_on(None));
        assert!(!warning_on(Some(&json!({"config": {"map": {"fly_warning": "10"}}}))));
        assert!(!warning_on(Some(
            &json!({"config": {"map": {"fly_warning_on": "off"}}})
        )));
        assert!(warning_on(Some(&json!({"config": {"map": {"fly_warning_on": "on"}}}))));
    }

    #[test]
    fn the_track_on_the_ground_is_a_shadow_when_the_line_in_the_air_is_shown() {
        let red = [1.0, 0.0, 0.0];
        for past in [false, true] {
            let shadow = trail_strokes(past, false, true, red);
            assert!(shadow.iter().all(|s| s.1 == [0.0; 3] && s.2 < 0.5), "{shadow:?}");
            for (air, shown) in [(true, true), (false, false)] {
                let line = trail_strokes(past, air, shown, red);
                assert_eq!(line.len(), 2, "a casing and the colour on it");
                assert!(line[0].0 > line[1].0 && line[1].1 == red);
                assert!(line[1].0 >= 3.0, "{} px is too thin to see", line[1].0);
            }
        }
    }

    #[test]
    fn a_flight_by_speed_is_one_mesh_a_colour_however_often_it_changes() {
        use crate::data::track::Point;
        let flight: Vec<Point> = (0..400)
            .map(|i| Point {
                lng: 11.6 + f64::from(i) * 1e-4,
                lat: 48.0,
                alt: Some(20.0),
                speed: Some(f64::from(i % 20)),
            })
            .collect();
        let local: Vec<V3> = (0..400).map(|i| [f64::from(i), 0.0, 20.0]).collect();
        let scale = crate::map::speed::Scale::of(&flight).expect("speeds");
        let tones = speed_runs(&flight, &local, scale);
        assert!(tones.len() <= 32, "{} meshes", tones.len());
        let segments: usize = tones.iter().flat_map(|(_, r)| r).map(|r| r.len() - 1).sum();
        assert_eq!(segments, 399, "no stretch is left out");
    }

    #[test]
    fn a_leaf_mesh_is_a_height_field_with_skirts_and_sound_indices() {
        let size = 8;
        // A ramp rising to the east: 0 m at the west edge, 700 m at the east.
        let heights: Vec<f32> = (0..size * size).map(|i| (i % size) as f32 * 100.0).collect();
        let dem: Dem = (Arc::new(DemTile::from_heights(size, heights)), (0.0, 0.0, 1.0));
        let leaf = Leaf {
            z: 10,
            x: 540,
            y: 355,
            wrap: 0,
        };
        let m = build_leaf(leaf, Some(&dem), &Carve::default(), 0.67);
        let n = GRID + 1;
        let verts = m.verts.len() / FLOATS;
        assert_eq!(verts, n * n + GRID * 4 * 4, "the grid and four vertices a skirt quad");
        assert_eq!(m.indices.len(), GRID * GRID * 6 + GRID * 4 * 6);
        assert!(m.indices.iter().all(|i| (*i as usize) < verts));
        let z = |i: usize| m.verts[i * FLOATS + 2];
        assert_eq!(z(0), 0.0, "the west edge is at 0 m");
        assert_eq!(z(GRID), 700.0, "the east edge is at 700 m");
        let first_skirt = n * n;
        assert!(z(first_skirt + 2) < z(first_skirt), "a skirt hangs below its edge");
        let shade = |i: usize| m.verts[i * FLOATS + 5];
        assert!(shade(n + 3) <= 1.0 && shade(n + 3) > 0.0);
        let flat = build_leaf(leaf, None, &Carve::default(), 0.67);
        assert!(
            (0..n * n).all(|i| flat.verts[i * FLOATS + 5] == 1.0),
            "no elevation, no shading"
        );

        let leaf18 = Leaf {
            z: 18,
            x: 139_544,
            y: 91_032,
            wrap: 0,
        };
        let dom_dem: Dem = (Arc::new(DemTile::from_heights(8, vec![518.0; 64])), (0.0, 0.0, 1.0));
        let bare_dem: Dem = (Arc::new(DemTile::from_heights(8, vec![500.0; 64])), (0.0, 0.0, 1.0));
        let (ox, oy) = tile_mercator(leaf18.z, leaf18.x_world(), f64::from(leaf18.y));
        let side = 2.0 * std::f64::consts::PI * crate::map3d::camera::R / 2f64.powi(i32::from(leaf18.z));
        let carved = build_leaf(
            leaf18,
            Some(&dom_dem),
            &Carve {
                trees: vec![(ox + side * 0.5, oy - side * 0.5, 10.0)],
                bare: Some(bare_dem),
                footings: Vec::new(),
            },
            0.67,
        );
        let cz = |i: usize, j: usize| carved.verts[(j * n + i) * FLOATS + 2];
        assert!(
            (cz(GRID / 2, GRID / 2) - 500.0).abs() < 1e-3,
            "tree center lowered to bare relief"
        );
        assert!(
            (cz(0, 0) - 518.0).abs() < 1e-3,
            "distant terrain outside tree stays untouched"
        );
    }

    #[test]
    fn neighbouring_leaves_shade_their_shared_edge_alike() {
        let size = 64;
        let heights: Vec<f32> = (0..size * size)
            .map(|i| {
                let (x, y) = ((i % size) as f32, (i / size) as f32);
                300.0 * (x * 0.21).sin() + 200.0 * (y * 0.17).cos()
            })
            .collect();
        let tile = Arc::new(DemTile::from_heights(size, heights));
        let west: Dem = (tile.clone(), (0.0, 0.25, 0.5));
        let east: Dem = (tile, (0.5, 0.25, 0.5));
        let (a, b) = (
            build_leaf(
                Leaf {
                    z: 12,
                    x: 2184,
                    y: 1420,
                    wrap: 0,
                },
                Some(&west),
                &Carve::default(),
                0.68,
            ),
            build_leaf(
                Leaf {
                    z: 12,
                    x: 2185,
                    y: 1420,
                    wrap: 0,
                },
                Some(&east),
                &Carve::default(),
                0.68,
            ),
        );
        let n = GRID + 1;
        for j in 0..n {
            let (right_of_west, left_of_east) = (a.verts[(j * n + GRID) * FLOATS + 5], b.verts[(j * n) * FLOATS + 5]);
            assert!(
                (right_of_west - left_of_east).abs() < 1e-5,
                "row {j}: {right_of_west} against {left_of_east}"
            );
        }
    }

    fn view_at(lng: f64, lat: f64, zoom: f64, pitch: f64) -> Map3d {
        let ctx = egui::Context::default();
        let mut m = Map3d::new(&ctx, &Server::local(9), "satellite", 19);
        m.cam.set_centre((lng, lat));
        m.cam.zoom = zoom;
        m.cam.pitch = pitch;
        m
    }

    fn leaf_mesh_entry(used: u64) -> LeafMesh {
        LeafMesh {
            dem: None,
            carve: 0,
            mesh: Arc::new(build_leaf(
                Leaf {
                    z: 3,
                    x: 1,
                    y: 1,
                    wrap: 0,
                },
                None,
                &Carve::default(),
                1.0,
            )),
            previous: None,
            used,
        }
    }

    #[test]
    fn leaf_meshes_held_stay_under_their_bound_and_keep_what_was_drawn() {
        let mut held: HashMap<(u8, u32, u32), LeafMesh> = HashMap::new();
        for i in 0..2000u32 {
            held.insert((10, i, 0), leaf_mesh_entry(u64::from(i % 50) + 100));
        }
        trim_leaf_meshes(&mut held, 149, 300);
        assert!(held.len() <= 300, "{} held", held.len());
        assert!(
            held.values().filter(|m| m.used == 149).count() == 40,
            "every mesh drawn in this frame stays"
        );
        let mut few: HashMap<(u8, u32, u32), LeafMesh> = HashMap::new();
        few.insert((1, 0, 0), leaf_mesh_entry(0));
        trim_leaf_meshes(&mut few, 10_000, 300);
        assert_eq!(few.len(), 1, "under the bound nothing goes");
    }

    #[test]
    fn every_leaf_shares_one_list_of_triangles() {
        let a = leaf_mesh_entry(0).mesh;
        let b = leaf_mesh_entry(0).mesh;
        assert!(Arc::ptr_eq(&a.indices, &b.indices), "held once, not once a leaf");
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn a_leaf_without_a_mesh_is_stood_in_for_by_its_children_or_its_parent() {
        let mut m = view_at(11.64, 48.08, 14.0, 0.0);
        let leaf = |z: u8, x: u32, y: u32| Leaf { z, x, y, wrap: 0 };
        // Zoomed in: the parent's four children are here from before.
        for (x, y) in [(20, 30), (21, 30), (20, 31), (21, 31)] {
            m.leaf_meshes.insert((13, x, y), leaf_mesh_entry(0));
        }
        let (subs, covered) = m.stand_ins(&[leaf(12, 10, 15)]);
        assert_eq!(subs.len(), 4, "the four children");
        assert!(covered.is_empty());
        // Zoomed in: the parent is here, two of its children are missing.
        m.leaf_meshes.insert((11, 5, 7), leaf_mesh_entry(0));
        let (subs, covered) = m.stand_ins(&[leaf(12, 10, 14), leaf(12, 11, 14)]);
        assert_eq!(subs, vec![leaf(11, 5, 7)], "the parent once, for both");
        assert!(
            covered_by(&covered, leaf(12, 11, 15)),
            "its other children give way to it"
        );
        assert!(covered_by(&covered, leaf(13, 22, 30)), "and what is split under them");
        assert!(!covered_by(&covered, leaf(12, 12, 14)), "a neighbour is not under it");
        assert!(!covered_by(&covered, leaf(11, 5, 7)), "nor is the parent itself");
        let (none, _) = m.stand_ins(&[leaf(16, 1000, 1000)]);
        assert!(none.is_empty(), "nothing to stand in: the leaf waits");
    }

    fn flat_dem(h: f32) -> Dem {
        (Arc::new(DemTile::from_heights(8, vec![h; 64])), (0.0, 0.0, 1.0))
    }

    fn ramp_dem() -> Dem {
        let heights: Vec<f32> = (0..64).map(|i| (i % 8) as f32 * 40.0 + (i / 8) as f32 * 7.0).collect();
        (Arc::new(DemTile::from_heights(8, heights)), (0.0, 0.0, 1.0))
    }

    fn shown_entry(l: Leaf, dem: Dem, used: u64) -> LeafMesh {
        LeafMesh {
            mesh: Arc::new(build_leaf(l, Some(&dem), &Carve::default(), 0.67)),
            dem: Some(dem),
            carve: 0,
            previous: None,
            used,
        }
    }

    fn build_now(m: &mut Map3d, l: Leaf, dem: Dem) -> Arc<MeshData> {
        let (mut cells, mut builds) = (CarveCells::new(), 0);
        let draw = m.leaf_mesh(l, Some(dem), 0, &mut cells, &mut builds, std::time::Instant::now());
        draw.map(|d| d.0).expect("a mesh within the budget")
    }

    #[test]
    fn buildings_made_again_on_new_ground_move_with_it_instead_of_jumping() {
        let box_at = |z: f32| {
            let mut v = vec![0.0; FLOATS * 3];
            for (i, p) in v.as_chunks_mut::<FLOATS>().0.iter_mut().enumerate() {
                p[0] = i as f32 * 4.0;
                p[2] = z + i as f32;
            }
            MeshData::new(v, vec![0, 1, 2])
        };
        let born = std::time::Instant::now();
        let eased = eased_from(box_at(530.0), Some(&box_at(512.0)), born);
        assert_eq!(eased.height_now(2, born), Some(514.0), "it starts where it stood");
        let end = born + std::time::Duration::from_millis(gpu::MORPH_MS as u64 + 1);
        assert_eq!(eased.height_now(2, end), Some(532.0), "and ends on the new ground");
        let mut moved = box_at(512.0);
        moved.verts[0] = 99.0;
        assert!(
            eased_from(box_at(530.0), Some(&moved), born).morph.is_none(),
            "other buildings are not eased from"
        );
        assert!(eased_from(box_at(530.0), None, born).morph.is_none());
    }

    #[test]
    fn every_vertex_of_a_leaf_carries_the_height_of_its_grid_point() {
        let leaf = Leaf {
            z: 12,
            x: 2180,
            y: 1420,
            wrap: 0,
        };
        let m = build_leaf(leaf, Some(&ramp_dem()), &Carve::default(), 0.67);
        let map = leaf_vertex_grid();
        assert_eq!(map.len() * FLOATS, m.verts.len());
        let z = |v: usize| m.verts[v * FLOATS + 2];
        for (v, &g) in map.iter().enumerate() {
            let below = z(g as usize) - z(v);
            assert!(
                below == 0.0 || below >= 25.0,
                "a vertex is its grid point or the skirt under it"
            );
        }
    }

    #[test]
    fn new_elevation_eases_in_from_the_shape_on_screen_and_ends_on_its_own() {
        let mut m = view_at(11.64, 48.08, 13.0, 0.0);
        m.frame = 10;
        let l = Leaf {
            z: 12,
            x: 2180,
            y: 1420,
            wrap: 0,
        };
        m.leaf_meshes
            .insert((l.z, l.x, l.y), shown_entry(l, flat_dem(500.0), 9));
        let mesh = build_now(&mut m, l, flat_dem(520.0));
        let born = mesh.morph.as_ref().map(|g| g.born).expect("the new heights ease in");
        let end = born + std::time::Duration::from_millis(gpu::MORPH_MS as u64 + 1);
        for (v, &g) in leaf_vertex_grid().iter().enumerate() {
            let drop = 520.0 - mesh.verts[v * FLOATS + 2];
            let start = mesh.height_now(v, born).unwrap_or(0.0);
            assert!(
                (start + drop - 500.0).abs() < 1e-3,
                "vertex {v} (grid {g}) starts where it was"
            );
            assert_eq!(mesh.height_now(v, end), Some(mesh.verts[v * FLOATS + 2]));
        }
        // A mesh not drawn last frame is not on screen: easing from it would jump.
        m.frame = 40;
        m.leaf_meshes
            .insert((l.z, l.x, l.y), shown_entry(l, flat_dem(500.0), 20));
        assert!(build_now(&mut m, l, flat_dem(520.0)).morph.is_none());
    }

    #[test]
    fn a_split_leaf_starts_in_its_parents_shape_and_a_merged_one_in_its_childrens() {
        let mut m = view_at(11.64, 48.08, 13.0, 0.0);
        m.frame = 10;
        let parent = Leaf {
            z: 12,
            x: 2180,
            y: 1420,
            wrap: 0,
        };
        m.leaf_meshes
            .insert((12, 2180, 1420), shown_entry(parent, ramp_dem(), 9));
        let pgrid = grid_now(&m.leaf_meshes[&(12, 2180, 1420)].mesh, std::time::Instant::now());
        // The north east child, from a model with nothing like the ramp.
        let child = Leaf {
            z: 13,
            x: 4361,
            y: 2840,
            wrap: 0,
        };
        let mesh = build_now(&mut m, child, flat_dem(900.0));
        let born = mesh.morph.as_ref().map(|g| g.born).expect("the split eases in");
        let n = GRID + 1;
        let start = |i: usize, j: usize| mesh.height_now(j * n + i, born).unwrap_or(0.0);
        let p = |i: usize, j: usize| pgrid[j * n + i];
        assert!(
            (start(0, 0) - p(GRID / 2, 0)).abs() < 1e-3,
            "a shared corner starts on the parent"
        );
        assert!((start(GRID, GRID) - p(GRID, GRID / 2)).abs() < 1e-3);
        let between = (p(GRID / 2, 0) + p(GRID / 2 + 1, 0)) / 2.0;
        assert!(
            (start(1, 0) - between).abs() < 1e-3,
            "between two of the parent's points, on its edge"
        );

        // Zoomed out again: the parent is built anew while its four children are on screen.
        m.frame = 30;
        m.leaf_meshes.remove(&(12, 2180, 1420));
        let kids: Vec<(u32, u32)> = vec![(4360, 2840), (4361, 2840), (4360, 2841), (4361, 2841)];
        for (q, (x, y)) in kids.iter().enumerate() {
            let k = Leaf {
                z: 13,
                x: *x,
                y: *y,
                wrap: 0,
            };
            m.leaf_meshes
                .insert((13, *x, *y), shown_entry(k, flat_dem(600.0 + q as f32 * 10.0), 29));
        }
        let mesh = build_now(&mut m, parent, flat_dem(650.0));
        let born = mesh.morph.as_ref().map(|g| g.born).expect("the merge eases in");
        let start = |i: usize, j: usize| mesh.height_now(j * n + i, born).unwrap_or(0.0);
        assert!((start(0, 0) - 600.0).abs() < 1e-3, "the north west child");
        assert!((start(GRID, 0) - 610.0).abs() < 1e-3, "the north east child");
        assert!((start(0, GRID) - 620.0).abs() < 1e-3, "the south west child");
        assert!((start(GRID, GRID) - 630.0).abs() < 1e-3, "the south east child");
    }

    #[test]
    fn a_surface_model_is_taken_down_to_the_street_under_a_building() {
        let leaf = Leaf {
            z: 18,
            x: 139_544,
            y: 91_032,
            wrap: 0,
        };
        let roofs: Dem = (Arc::new(DemTile::from_heights(8, vec![512.0; 64])), (0.0, 0.0, 1.0));
        let (ox, oy) = tile_mercator(leaf.z, leaf.x_world(), f64::from(leaf.y));
        let side = 2.0 * std::f64::consts::PI * crate::map3d::camera::R / 2f64.powi(i32::from(leaf.z));
        // A house over the middle third of the leaf, standing on 500 m.
        let (a, b) = (side / 3.0, side * 2.0 / 3.0);
        let ring = vec![(ox + a, oy - b), (ox + b, oy - b), (ox + b, oy - a), (ox + a, oy - a)];
        let footing = buildings::Footing {
            min: (ox + a, oy - b),
            max: (ox + b, oy - a),
            ring,
            ground: 500.0,
        };
        let carve = Carve {
            footings: vec![footing],
            ..Carve::default()
        };
        let m = build_leaf(leaf, Some(&roofs), &carve, 0.67);
        let n = GRID + 1;
        let z = |i: usize, j: usize| m.verts[(j * n + i) * FLOATS + 2];
        assert_eq!(z(GRID / 2, GRID / 2), 500.0, "under the house: the street");
        assert_eq!(z(1, 1), 512.0, "away from it: the model as it is");
        let plain = build_leaf(leaf, Some(&roofs), &Carve::default(), 0.67);
        assert_eq!(plain.verts[(GRID / 2 * n + GRID / 2) * FLOATS + 2], 512.0);
    }

    #[test]
    fn the_ground_continues_across_the_antimeridian() {
        let m = view_at(179.95, 10.0, 8.0, 0.0);
        let leaves = m.leaves();
        let n = |z: u8| 1u32 << z;
        assert!(leaves.iter().any(|l| l.wrap == 0), "the east edge of the main world");
        assert!(leaves.iter().any(|l| l.wrap == 1), "its far side, the same tiles again");
        assert!(leaves.iter().all(|l| l.x < n(l.z) && l.y < n(l.z)));
        let east = leaves.iter().find(|l| l.wrap == 1).unwrap();
        let west = leaves
            .iter()
            .find(|l| l.wrap == 0 && l.z == east.z && l.x == n(east.z) - 1);
        assert!(west.is_some(), "the copy sits next to the last column");
        assert!(east.x_world() >= f64::from(n(east.z)), "and is counted past it");
    }

    #[test]
    fn the_view_holds_near_the_poles() {
        for pitch in [0.0, 60.0] {
            let m = view_at(10.0, 89.0, 6.0, pitch);
            let leaves = m.leaves();
            assert!(!leaves.is_empty());
            assert!(leaves.iter().all(|l| l.y < (1 << l.z)), "rows stay on the map");
            assert!(m.cam.lat <= crate::map3d::camera::MAX_LAT);
        }
    }

    #[test]
    fn two_hundred_camera_jumps_leave_the_caches_bounded() {
        let mut m = view_at(0.0, 0.0, 12.0, 60.0);
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let (mut most_meshes, mut most_textures) = (0, 0);
        for _ in 0..200 {
            m.cam.set_centre((next() * 360.0 - 180.0, next() * 140.0 - 70.0));
            m.cam.zoom = 3.0 + next() * 14.0;
            m.cam.bearing = next() * 360.0;
            m.cam.pitch = next() * 60.0;
            m.frame += 40;
            let leaves = m.leaves();
            assert!(leaves.len() <= MAX_LEAVES + 8, "{} leaves", leaves.len());
            let (items, built, _) = m.ground_items(&leaves);
            assert!(built <= MESH_BUILDS_PER_FRAME);
            // A leaf without a mesh may be stood in for by its four children.
            assert!(
                items.len() <= leaves.len() * 4,
                "{} items for {} leaves",
                items.len(),
                leaves.len()
            );
            m.imagery.trim();
            most_meshes = most_meshes.max(m.leaf_meshes.len());
            most_textures = most_textures.max(m.ids().len());
        }
        assert!(most_meshes <= LEAF_MESHES_HELD, "{most_meshes} leaf meshes held");
        assert!(
            most_textures <= TEXTURES + MAX_LEAVES * 2,
            "{most_textures} texture ids held"
        );
    }

    #[test]
    fn a_ridge_hides_what_lies_behind_it_and_not_what_is_above_it() {
        let m = view_at(11.0, 47.0, 14.0, 60.0);
        let cam = m.cam;
        let wall_at = cam.geo_of(0.0, 150.0).1;
        let ridge = move |_: f64, lat: f64| if (lat - wall_at).abs() < 0.0003 { 400.0 } else { 0.0 };
        let behind = cam.local_of(11.0, cam.geo_of(0.0, 600.0).1, 0.0);
        assert!(
            line_blocked(&cam, behind, &ridge),
            "a marker on the ground behind the ridge"
        );
        let high = cam.local_of(11.0, cam.geo_of(0.0, 600.0).1, 900.0);
        assert!(!line_blocked(&cam, high, &ridge), "an aircraft above the ridge line");
        let before = cam.local_of(11.0, cam.geo_of(0.0, -300.0).1, 0.0);
        assert!(!line_blocked(&cam, before, &ridge), "a marker on this side of it");
        assert!(!line_blocked(&cam, behind, &|_, _| 0.0), "flat ground hides nothing");
    }

    #[test]
    fn a_sea_level_flat_view_needs_a_handful_of_leaves() {
        let m = view_at(11.62, 48.1, 14.0, 60.0);
        let n = m.leaves().len();
        assert!((4..=300).contains(&n), "{n} leaves for one screen");
    }

    fn flying(mode: fly::Mode, heading: f64) -> Map3d {
        let mut m = view_at(11.62, 48.1, 14.0, 60.0);
        m.cam.size = (1200.0, 700.0);
        m.set_flight_mode(mode);
        let pose = fly::Pose {
            lng: 11.62,
            lat: 48.1,
            amsl: 80.0,
            heading,
            roll: 0.0,
            pitch: 0.0,
            groundspeed: 8.0,
            climb: 0.0,
            in_air: true,
            craft: fly::Craft::Multirotor,
        };
        let Map3d { flight, cam, .. } = &mut m;
        flight.place(cam, pose, 0.0, 0.016, &|_, _| Some(0.0));
        m
    }

    #[test]
    fn the_flight_view_sees_to_the_horizon_with_a_bounded_number_of_leaves() {
        for mode in [fly::Mode::Cockpit, fly::Mode::Chase] {
            for heading in [0.0, 90.0, 225.0] {
                let m = flying(mode, heading);
                assert!(m.cam.is_sane(), "{:?}", m.cam);
                let (min, max) = m.ground_box();
                let reach = m.flight.sight * 0.9;
                let b = f64::to_radians(heading);
                let ahead = (b.sin() * reach, b.cos() * reach);
                let eye = m.cam.view().pos;
                let far = (eye[0] + ahead.0, eye[1] + ahead.1);
                assert!(
                    (min.0..=max.0).contains(&far.0) && (min.1..=max.1).contains(&far.1),
                    "{mode:?} {heading}: {far:?} outside {min:?} {max:?}"
                );
                let leaves = m.leaves();
                assert!(
                    (8..MAX_LEAVES).contains(&leaves.len()),
                    "{mode:?} {heading}: {} leaves",
                    leaves.len()
                );
                // The ground under the camera is fine, the horizon coarse.
                let deepest = leaves.iter().map(|l| l.z).max().unwrap_or(0);
                let shallowest = leaves.iter().map(|l| l.z).min().unwrap_or(0);
                assert!(deepest >= 17 && shallowest <= 15, "{deepest} {shallowest}");
            }
        }
    }

    #[test]
    fn a_second_view_reads_the_first_ones_caches_and_closing_it_frees_nothing_the_first_needs() {
        let mut main = view_at(11.62, 48.1, 14.0, 60.0);
        let key: Key = (main.source.clone(), 14, 8700, 5680);
        main.imagery.insert_ready(key.clone(), egui::ColorImage::example());
        let mut pip = Map3d::sharing(&main);
        assert!(Arc::ptr_eq(&main.imagery, &pip.imagery));
        assert!(Arc::ptr_eq(&main.tex_ids, &pip.tex_ids));
        assert!(pip.saved.is_none(), "the second view asks for no settings of its own");
        let image = pip.imagery.peek(&key).unwrap();
        let a = main.texture_of(&key, image.clone()).id;
        let b = pip.texture_of(&key, image).id;
        assert_eq!(a, b, "one tile, one texture on the GPU");
        pip.release();
        assert_eq!(
            main.imagery.held(),
            1,
            "closing the small window keeps the main view's tiles"
        );
        assert_eq!(main.ids().len(), 1);
        drop(pip);
        main.release();
        assert_eq!(main.imagery.held(), 0, "alone again, the main view lets go of them");
        assert!(main.ids().is_empty());
    }

    #[test]
    fn trimming_the_texture_ids_keeps_what_either_view_just_drew() {
        let mut main = view_at(11.62, 48.1, 14.0, 60.0);
        let pip = Map3d::sharing(&main);
        {
            // Tiles the cache has let go of: only when they were drawn decides.
            let mut ids = pip.ids();
            for i in 0..(TEXTURES as u32 + 50) {
                let gone = Arc::downgrade(&Arc::new(egui::ColorImage::example()));
                let pass = if i < 40 { 9 } else { 3 };
                ids.insert(("s".into(), 18, i, 0), (gone, u64::from(i) + 1, pass));
            }
        }
        main.pass = 10;
        main.trim_texture_ids();
        assert_eq!(
            pip.ids().len(),
            40,
            "what the small window drew in the last pass keeps its id"
        );
    }

    #[test]
    fn buildings_the_second_view_fetched_pass_to_the_first() {
        let mut main = view_at(11.62, 48.1, 14.0, 60.0);
        let mut pip = Map3d::sharing(&main);
        assert!(main.buildings.is_none());
        let cache: TileCache<Vec<Building>> =
            TileCache::weighed(&main.ctx, &main.server, 4, |v: &Vec<Building>| v.len(), 1024, |_| None);
        pip.buildings = Some(Arc::new(cache));
        main.adopt_features(&pip);
        assert!(main.buildings.is_some() && same(&main.buildings, &pip.buildings));
        pip.share_feeds(&main);
        assert!(same(&main.buildings, &pip.buildings));
        drop(pip);
        assert_eq!(
            main.buildings.as_ref().map(Arc::strong_count),
            Some(1),
            "closing it stops no fetching"
        );
    }

    #[test]
    fn a_new_elevation_model_reaches_the_second_view() {
        let mut main = view_at(11.62, 48.1, 14.0, 60.0);
        let mut pip = Map3d::sharing(&main);
        pip.cell_meshes.insert(
            (1, 1),
            CellMesh {
                cell: Arc::new(Vec::new()),
                terrain_gen: 0,
                terrain_sig: 0,
                previous: None,
                footings: None,
                mesh: None,
                used: 0,
            },
        );
        main.terrain = Some(Arc::new(Terrain::new(&main.ctx, &main.server, own_model(15))));
        main.choice = "dem_0123456789".into();
        pip.share_feeds(&main);
        assert!(same(&main.terrain, &pip.terrain));
        assert_eq!(pip.choice, "dem_0123456789");
        assert!(
            pip.cell_meshes.is_empty(),
            "buildings set on the old ground are made again"
        );
    }

    #[test]
    fn leaving_the_flight_view_looks_down_at_the_map_again() {
        let mut m = flying(fly::Mode::Chase, 90.0);
        assert!(m.cam.fly.is_some() && m.cam.pitch > crate::map3d::camera::MAX_PITCH);
        m.set_flight_mode(fly::Mode::Map);
        assert!(m.cam.fly.is_none());
        assert!(m.cam.is_sane(), "{:?}", m.cam);
        assert_eq!(m.cam.pitch, crate::map3d::camera::THREE_D_PITCH);
    }

    #[test]
    fn a_leaf_covers_its_part_of_an_ancestor() {
        let whole = uv_of(
            Leaf {
                z: 5,
                x: 3,
                y: 4,
                wrap: 0,
            },
            5,
        );
        assert_eq!((whole.min, whole.size()), (Pos2::ZERO, Vec2::splat(1.0)));
        let quarter = uv_of(
            Leaf {
                z: 6,
                x: 7,
                y: 8,
                wrap: 0,
            },
            5,
        );
        assert_eq!((quarter.min, quarter.size()), (Pos2::new(0.5, 0.0), Vec2::splat(0.5)));
        let sixteenth = uv_of(
            Leaf {
                z: 7,
                x: 13,
                y: 14,
                wrap: 0,
            },
            5,
        );
        assert_eq!(
            (sixteenth.min, sixteenth.size()),
            (Pos2::new(0.25, 0.5), Vec2::splat(0.25))
        );
    }

    #[test]
    fn tile_corners_are_on_the_mercator_grid() {
        let (x, y) = tile_mercator(0, 0.0, 0.0);
        let half = std::f64::consts::PI * crate::map3d::camera::R;
        assert!((x + half).abs() < 1e-6 && (y - half).abs() < 1e-6);
        let (x, y) = tile_mercator(1, 1.0, 1.0);
        assert!(x.abs() < 1e-6 && y.abs() < 1e-6);
    }

    #[test]
    fn the_worst_case_the_view_can_hold_stays_under_a_gigabyte() {
        let mib = 1usize << 20;
        let texture = 256 * 256 * 4 * 4 / 3;
        let (mesh_verts, mesh_indices) = ((GRID + 1) * (GRID + 1) + 4 * GRID * 4, GRID * GRID * 6 + GRID * 24);
        let mesh = mesh_verts * gpu::FLOATS * 4 + mesh_indices * 4;
        // Tiles the views draw now stay up to twice the caches' bounds.
        let cpu = IMAGE_BYTES * 2
            + terrain::DEM_BYTES * 2
            + TEXTURES.max(MAX_LEAVES * 2) * std::mem::size_of::<usize>()
            + MAX_LEAVES * 2 * mesh;
        let gpu = gpu::MAX_TEXTURES * texture * 2 + gpu::MAX_MESHES * mesh * 2;
        assert!(
            cpu / mib < 400,
            "{} MiB of decoded tiles and meshes on the CPU side",
            cpu / mib
        );
        assert!(gpu / mib < 600, "{} MiB of textures and meshes for the GPU", gpu / mib);
        assert!((cpu + gpu) / mib < 900, "{} MiB in all", (cpu + gpu) / mib);
    }

    fn own_model(maxzoom: u8) -> terrain::Spec {
        terrain::Spec {
            id: "dem_0123456789".into(),
            label: "Own".into(),
            provider: "custom".into(),
            encoding: terrain::Encoding::Terrarium,
            maxzoom,
            usable: true,
            attribution: String::new(),
            surface: true,
        }
    }

    #[test]
    fn a_fine_own_model_is_drawn_with_cells_as_fine_as_its_tiles() {
        // A 20 cm surface model has tiles to zoom 18. Leaves stopped at the
        // base layer's 19 and read the tile four zooms above with 16
        // cells, three metres a cell, and roofs came out as tents.
        let mut m = view_at(11.6385, 48.0795, 21.0, 60.0);
        m.cam.size = (1400.0, 900.0);
        let deepest = |m: &Map3d| m.leaves().iter().map(|l| l.z).max().unwrap();
        assert_eq!(deepest(&m), 19, "no elevation: the base layer's last zoom");
        let server = Server::local(9);
        m.terrain = Some(Arc::new(Terrain::new(&m.ctx, &server, own_model(15))));
        assert_eq!(deepest(&m), 19, "a model to zoom 15 needs nothing deeper");
        let mut model_b = own_model(18);
        model_b.id = "dem_9876543210".into();
        m.terrain = Some(Arc::new(Terrain::new(&m.ctx, &server, model_b)));
        let leaves = m.leaves();
        let fine = 18 + terrain::LEAF_LEVELS;
        assert_eq!(deepest(&m), fine, "zoom 18 tiles, one pixel a cell");
        assert!(leaves.len() <= MAX_LEAVES + 8, "{} leaves", leaves.len());
        let leaf = leaves.iter().find(|l| l.z == fine).unwrap();
        let ((z, ..), _) = terrain::leaf_part(leaf.z, leaf.x, leaf.y);
        assert_eq!(z, 18);
        let side =
            2.0 * std::f64::consts::PI * crate::map3d::camera::R * 48.08f64.to_radians().cos() / 2f64.powi(fine.into());
        assert!(side / GRID as f64 <= 0.45, "{} m a cell", side / GRID as f64);
        m.terrain = Some(Arc::new(Terrain::new(&m.ctx, &server, own_model(24))));
        assert_eq!(deepest(&m), DEEPEST_LEAF, "and never deeper than the limit");
        m.cam.zoom = 15.0;
        assert!(deepest(&m) < 20, "far out the leaves stay coarse whatever the model");
    }

    #[test]
    fn a_leaf_deeper_than_the_base_layer_reads_the_tile_it_lies_in() {
        let mut m = view_at(11.6385, 48.0795, 21.0, 60.0);
        let leaf = Leaf {
            z: 22,
            x: 2_195_000,
            y: 1_420_000,
            wrap: 0,
        };
        m.imagery_for(leaf);
        let asked = m.imagery.queued();
        assert!(!asked.is_empty());
        for k in &asked {
            let shift = 22 - k.1;
            assert_eq!((k.2, k.3), (leaf.x >> shift, leaf.y >> shift), "zoom {} tile", k.1);
            assert!(k.1 <= 19, "never past the base layer's last zoom");
        }
    }

    #[test]
    fn a_broken_camera_goes_back_to_the_last_sane_one() {
        let mut m = view_at(11.6385, 48.0795, 18.0, 60.0);
        m.keep_sane();
        let good = m.cam;
        m.cam.zoom = f64::NAN;
        m.zoom_goal = Some(f64::NAN);
        m.keep_sane();
        assert!(m.cam.is_sane());
        assert_eq!((m.cam.lng, m.cam.lat, m.cam.zoom), (good.lng, good.lat, good.zoom));
        assert!(m.zoom_goal.is_none(), "the easing that broke it is dropped");
        m.cam.pitch = 82.0;
        m.keep_sane();
        assert_eq!(
            (m.cam.lng, m.cam.pitch),
            (good.lng, crate::map3d::camera::MAX_PITCH),
            "a tilt too far is only clamped"
        );
        let mut fresh = view_at(0.0, 0.0, 10.0, 60.0);
        fresh.cam.ground = f64::INFINITY;
        fresh.keep_sane();
        assert!(fresh.cam.is_sane(), "without a sane one, a default");
        assert!(!fresh.leaves().is_empty());
    }

    #[test]
    fn building_meshes_rebuild_when_terrain_changes() {
        let mut m = view_at(11.642, 48.0802, 16.0, 55.0);
        m.cam.size = (1200.0, 800.0);
        m.full = true;
        let server = Server::local(9);
        m.terrain = Some(Arc::new(Terrain::new(&m.ctx, &server, own_model(15))));
        let gen_a = m.terrain_generation();
        let (cx, cy) = (17443u32, 11379u32);
        let cell = Arc::new(vec![Building {
            ring: vec![(11.641, 48.08), (11.6414, 48.08), (11.6414, 48.0803), (11.641, 48.0803)],
            height: 12.0,
            min_height: 0.0,
        }]);
        m.cell_meshes.insert(
            (cx, cy),
            CellMesh {
                cell: cell.clone(),
                terrain_gen: gen_a,
                terrain_sig: 0,
                previous: None,
                footings: None,
                mesh: None,
                used: 0,
            },
        );
        let mut model_b = own_model(18);
        model_b.id = "dem_9876543210".into();
        m.terrain = Some(Arc::new(Terrain::new(&m.ctx, &server, model_b)));
        let gen_b = m.terrain_generation();
        assert_ne!(gen_a, gen_b);
        let entry = m.cell_meshes.get(&(cx, cy)).unwrap();
        assert_ne!(
            entry.terrain_gen, gen_b,
            "terrain switch invalidates cached building mesh"
        );
        let mut stale_meshes: HashMap<(u32, u32), CellMesh<Building>> = HashMap::new();
        let cells: Vec<(u32, u32)> = buildings::cells_in((11.63, 48.07, 11.65, 48.09), (11.642, 48.0802))
            .into_iter()
            .take(CELL_MESHES_PER_FRAME + 2)
            .collect();
        assert!(cells.len() > CELL_MESHES_PER_FRAME);
        let dummy = || Arc::new(MeshData::new(vec![0.0; gpu::FLOATS], vec![0, 0, 0]));
        let cache = TileCache::weighed_with_path(
            &m.ctx,
            &server,
            16,
            |list: &Vec<Building>| buildings::bytes_of(list),
            1 << 20,
            |_| "/none".into(),
            std::time::Duration::from_secs(60),
            buildings::decode,
        );
        for &(x, y) in &cells {
            let key = ("b".to_string(), buildings::CELL_Z, x, y);
            cache.insert_ready(key.clone(), (*cell).clone());
            let held = cache.get(&key).unwrap();
            stale_meshes.insert(
                (x, y),
                CellMesh {
                    cell: held,
                    terrain_gen: gen_a,
                    terrain_sig: 0,
                    previous: None,
                    footings: None,
                    mesh: Some(dummy()),
                    used: 1,
                },
            );
        }
        let mut cache_opt = Some(Arc::new(cache));
        let items = Map3d::feature_items(
            &m.cam,
            &m.ctx,
            &server,
            None,
            None,
            gen_b,
            2,
            buildings::MIN_ZOOM,
            "b",
            "/api/buildings",
            |list: &Vec<Building>| buildings::bytes_of(list),
            buildings::decode,
            |_, _, _, _| Some(MeshData::new(vec![0.0; gpu::FLOATS], vec![0, 0, 0])),
            None,
            buildings::color(),
            buildings::opacity(),
            &mut cache_opt,
            &mut stale_meshes,
        );
        assert!(
            items.len() >= cells.len(),
            "stale building cells remain visible while awaiting terrain rebuild ({} vs {})",
            items.len(),
            cells.len()
        );
        let rebuilt = cells
            .iter()
            .filter(|k| stale_meshes.get(k).is_some_and(|e| e.terrain_gen == gen_b))
            .count();
        assert_eq!(rebuilt, CELL_MESHES_PER_FRAME);
    }

    #[test]
    fn toggle_switches_clear_meshes_and_tex_ids_stay_weak() {
        let mut m = view_at(11.642, 48.0802, 16.0, 55.0);
        m.set_full(true);
        m.set_trees(true);
        let (cx, cy) = (17443u32, 11379u32);
        m.cell_meshes.insert(
            (cx, cy),
            CellMesh {
                cell: Arc::new(Vec::new()),
                terrain_gen: 0,
                terrain_sig: 0,
                previous: None,
                footings: None,
                mesh: None,
                used: 0,
            },
        );
        m.tree_meshes.insert(
            (cx, cy),
            CellMesh {
                cell: Arc::new(Vec::new()),
                terrain_gen: 0,
                terrain_sig: 0,
                previous: None,
                footings: None,
                mesh: None,
                used: 0,
            },
        );
        m.set_full(false);
        assert!(m.cell_meshes.is_empty());
        assert!(!m.full && m.user_set_full);
        m.set_trees(false);
        assert!(m.tree_meshes.is_empty());
        assert!(!m.trees_on && m.user_set_trees);

        let img = Arc::new(egui::ColorImage::example());
        m.ids().insert(("s".into(), 12, 0, 0), (Arc::downgrade(&img), 1, 0));
        assert!(m.ids().get(&("s".into(), 12, 0, 0)).unwrap().0.strong_count() == 1);
        drop(img);
        assert_eq!(m.ids().get(&("s".into(), 12, 0, 0)).unwrap().0.strong_count(), 0);
        m.release();
        assert!(m.ids().is_empty());
        assert!(m.leaf_meshes.is_empty());
    }
}
