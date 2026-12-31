//! The 3D map's renderer: the ground and the buildings drawn by OpenGL, in an
//! egui paint callback, with a depth buffer.
//!
//! Every mesh is built once on the CPU in metres around its own origin
//! (`MeshData`) and kept on the GPU as long as it is used. A frame is only
//! uniforms: the view projection of the camera, where each mesh's origin
//! lies against the view centre, and the texture to drape. The depth buffer
//! settles what hides what, so a ridge hides the valley behind it and a
//! building hides the one beyond, whatever order the draws come in.
//!
//! The shaders write sRGB values straight to the framebuffer and read the
//! imagery as stored, which is how the flat map and the browser composite.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui;
use eframe::egui_glow;
use eframe::glow::{self, HasContext};

/// Floats per vertex: position (3), texture coordinate (2), shade (1).
pub const FLOATS: usize = 6;
/// Frames a mesh or a texture may go unused before the GPU lets it go.
const KEEP_FRAMES: u64 = 120;
/// Textures uploaded in one frame at most, so a pan does not stall on them.
const UPLOADS_PER_FRAME: usize = 16;
/// ...and none are started once the frame has spent this long on uploads, so
/// a pan stays smooth where a texture is slow to make (milliseconds).
const UPLOAD_MS: f32 = 5.0;
/// Meshes uploaded in one frame at most, for the same reason.
const MESH_UPLOADS_PER_FRAME: usize = 64;
/// What the GPU holds at most. Past it the longest unused go first, so a long
/// session over the whole world stays bounded whatever the camera did.
pub const MAX_MESHES: usize = 900;
pub const MAX_TEXTURES: usize = 320;
/// `CORVUS_GUI_3D_FAIL=reason` makes the renderer report that reason as if the
/// OpenGL had refused it, to look at the fallback without a broken driver.
const FAIL_ENV: &str = "CORVUS_GUI_3D_FAIL";

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A fresh id for a mesh or a texture; an id is never reused, so the GPU can
/// key on it.
pub fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// A mesh the GPU keeps: interleaved vertices (`FLOATS` each) and triangles.
/// Positions are east and north in web mercator metres from the mesh's
/// origin, and the height above sea level in metres.
pub struct MeshData {
    pub id: u64,
    pub verts: Vec<f32>,
    /// Shared where many meshes have the same triangles (every leaf of the
    /// ground has), so they are held once.
    pub indices: Arc<[u32]>,
    /// Where the mesh grows out of: what it replaced is drawn first and
    /// eases into this one (`Morph`), so new heights never jump.
    pub morph: Option<Morph>,
}

/// Per vertex, how far the shape a mesh replaced lay above it (metres, may
/// be negative), and when it was made. The vertex shader draws
/// `height + delta * (1 - progress)`, so the old shape turns into the new
/// one over `MORPH_MS`.
pub struct Morph {
    pub delta: Vec<f32>,
    pub born: Instant,
}

/// How long the ground takes to ease from an old shape to a new one, and a
/// map image to fade in over the coarser one it replaces (milliseconds).
pub const MORPH_MS: f32 = 450.0;
pub const FADE_MS: f32 = 300.0;

/// How far an ease begun at `born` has come at `now`, 0 to 1, smoothed at
/// both ends.
pub fn progress(born: Instant, now: Instant, ms: f32) -> f32 {
    let t = (now.saturating_duration_since(born).as_secs_f32() * 1000.0 / ms).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl MeshData {
    pub fn new(verts: Vec<f32>, indices: impl Into<Arc<[u32]>>) -> MeshData {
        debug_assert!(verts.len().is_multiple_of(FLOATS));
        MeshData {
            id: next_id(),
            verts,
            indices: indices.into(),
            morph: None,
        }
    }

    /// The mesh easing in from a shape `delta` metres above it per vertex.
    /// A delta of the wrong length, or one too small to see, is dropped.
    pub fn with_morph(mut self, delta: Vec<f32>, born: Instant) -> MeshData {
        let whole = delta.len() * FLOATS == self.verts.len();
        if whole && delta.iter().any(|d| d.abs() > 0.05) {
            self.morph = Some(Morph { delta, born });
        }
        self
    }

    /// How far the mesh has eased into its own shape at `now`; 1 when it
    /// eases in from nothing.
    pub fn morph_progress(&self, now: Instant) -> f32 {
        self.morph.as_ref().map_or(1.0, |m| progress(m.born, now, MORPH_MS))
    }

    /// The height drawn at `now` for vertex `v`.
    pub fn height_now(&self, v: usize, now: Instant) -> Option<f32> {
        let z = *self.verts.get(v * FLOATS + 2)?;
        Some(match &self.morph {
            Some(m) => z + m.delta.get(v).copied().unwrap_or(0.0) * (1.0 - self.morph_progress(now)),
            None => z,
        })
    }
}

/// An image on its way to a texture.
#[derive(Clone)]
pub struct Texture {
    pub id: u64,
    pub image: Arc<egui::ColorImage>,
}

/// One draw: a mesh at a place, with what covers it.
pub struct Item {
    pub mesh: Arc<MeshData>,
    /// Web mercator metres of the mesh's origin.
    pub origin: (f64, f64),
    pub texture: Option<Texture>,
    /// The part of the texture the mesh's `(0..1, 0..1)` maps to: x, y, w, h.
    pub uv: [f32; 4],
    /// What to draw while `texture` is not on the GPU yet: the nearest
    /// ancestor's image and its own `uv`, so a tile arriving never blinks.
    pub fallback: Option<(Texture, [f32; 4])>,
    /// The mesh this one replaced, drawn in its stead while this one waits
    /// for the upload budget of a later frame, so the ground there never
    /// blinks out when its elevation changes.
    pub previous: Option<Arc<MeshData>>,
    /// Draw at the view centre's height, for ground with no elevation yet.
    pub flat: bool,
    /// What the vertex shade multiplies where there is no texture.
    pub color: [f32; 3],
    pub alpha: f32,
    /// A mesh made for this frame only (a ribbon follows the camera): it is
    /// uploaded, drawn and freed in the same paint, and never kept.
    pub transient: bool,
    /// A closed volume that colours the ground and the buildings inside it,
    /// to the pixel, and is itself not seen: an area or a line laid on the
    /// ground (`overlays.rs`). Needs a stencil buffer.
    pub volume: bool,
}

/// Everything one frame of the 3D view draws.
pub struct Scene {
    /// `Camera::view_projection`.
    pub mvp: [f32; 16],
    /// Web mercator metres of the view centre, and the scale of its latitude.
    pub centre: (f64, f64),
    pub k: f64,
    /// The height of the view centre: local `up` is measured from it.
    pub ground: f64,
    pub ground_items: Vec<Item>,
    pub building_items: Vec<Item>,
    /// What lies on the ground: areas and outlines, drawn after the ground
    /// and the buildings they lie on and before the lines above them.
    pub area_items: Vec<Item>,
    /// The track and other lines: ribbons the depth test hides behind the
    /// ground, blended, a little nearer than the ground they lie on.
    pub line_items: Vec<Item>,
    /// The flight view's haze, which thickens with distance from the eye.
    pub fog: Option<Fog>,
    /// egui.s pass this is drawn in. Two views drawn in one pass (the map
    /// and the small flight view) count as one frame, so neither lets go of
    /// what the other just drew.
    pub pass: u64,
}

/// Distance fog: what is farther than `start` metres from `eye` (local
/// metres) fades into `color`, wholly at `end`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fog {
    pub eye: [f32; 3],
    pub start: f32,
    pub end: f32,
    pub color: [f32; 3],
}

/// What a frame cost, for the debug overlay and for tests.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stats {
    /// Leaves of ground drawn, and meshes built on the CPU for them this frame.
    pub leaves: usize,
    pub built: usize,
    pub draws: u32,
    /// Draws that wore an image of the map, the rest the plain ground colour.
    pub textured: u32,
    pub meshes_uploaded: u32,
    pub textures_uploaded: u32,
    pub transient: u32,
    /// Something waited for the next frame because the budget was spent.
    pub deferred: bool,
    pub live_meshes: usize,
    pub live_textures: usize,
    /// Milliseconds the view took to plan the frame, and the GL calls to submit it.
    pub plan_ms: f32,
    pub submit_ms: f32,
}

static STATS: Mutex<Stats> = Mutex::new(Stats {
    leaves: 0,
    built: 0,
    draws: 0,
    textured: 0,
    meshes_uploaded: 0,
    textures_uploaded: 0,
    transient: 0,
    deferred: false,
    live_meshes: 0,
    live_textures: 0,
    plan_ms: 0.0,
    submit_ms: 0.0,
});
static DEFERRED: AtomicBool = AtomicBool::new(false);
/// Something drawn last frame was still easing in: a mesh into its shape or
/// an image over the one before it.
static EASING: AtomicBool = AtomicBool::new(false);
/// Set once the window is known to have no stencil buffer.
static NO_STENCIL: AtomicBool = AtomicBool::new(false);

/// Whether volumes can be drawn (`Item::volume`). True until the first paint
/// finds the window without a stencil buffer; the view then lays its shapes
/// as plain meshes instead.
pub fn stencil_ok() -> bool {
    !NO_STENCIL.load(Ordering::Relaxed)
}

/// The last finished frame.
pub fn stats() -> Stats {
    *STATS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The view's side of the numbers: what it planned and how long that took.
pub fn note_plan(leaves: usize, built: usize, ms: f32) {
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    s.leaves = leaves;
    s.built = built;
    s.plan_ms = ms;
}

/// Whether the last frame left work for the next one, so the view asks for it.
pub fn deferred() -> bool {
    DEFERRED.load(Ordering::Relaxed)
}

/// Whether the last frame drew something still easing in, so the view asks
/// for the next one.
pub fn easing() -> bool {
    EASING.load(Ordering::Relaxed)
}

/// Objects the GPU keeps by id, each with the frame it was last drawn in.
struct Pool<V> {
    items: HashMap<u64, (V, u64)>,
}

impl<V> Pool<V> {
    fn new() -> Pool<V> {
        Pool { items: HashMap::new() }
    }

    fn contains(&self, id: u64) -> bool {
        self.items.contains_key(&id)
    }

    fn len(&self) -> usize {
        self.items.len()
    }

    fn insert(&mut self, id: u64, v: V, frame: u64) {
        self.items.insert(id, (v, frame));
    }

    /// The object, marked as drawn in `frame`.
    fn touch(&mut self, id: u64, frame: u64) -> Option<&V> {
        self.items.get_mut(&id).map(|(v, used)| {
            *used = frame;
            &*v
        })
    }

    /// Lets go of what has gone unused for `keep` frames, then of the longest
    /// unused until no more than `max` are left. What `frame` drew stays.
    fn sweep(&mut self, frame: u64, keep: u64, max: usize, mut free: impl FnMut(V)) {
        let old: Vec<u64> = self
            .items
            .iter()
            .filter(|(_, (_, used))| used + keep < frame)
            .map(|(id, _)| *id)
            .collect();
        for id in old {
            if let Some((v, _)) = self.items.remove(&id) {
                free(v);
            }
        }
        if self.items.len() > max {
            let mut by_age: Vec<(u64, u64)> = self
                .items
                .iter()
                .filter(|(_, (_, used))| *used < frame)
                .map(|(id, (_, used))| (*used, *id))
                .collect();
            by_age.sort_unstable();
            for (_, id) in by_age.into_iter().take(self.items.len() - max) {
                if let Some((v, _)) = self.items.remove(&id) {
                    free(v);
                }
            }
        }
    }

    fn drain(&mut self, mut free: impl FnMut(V)) {
        for (_, (v, _)) in self.items.drain() {
            free(v);
        }
    }
}

struct GlMesh {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    /// `Morph::delta`, for a mesh that eases in.
    delta: Option<glow::Buffer>,
    count: i32,
}

struct GlTexture {
    texture: glow::Texture,
    /// When it was uploaded: it fades in over the image drawn before it.
    born: Instant,
}

struct Uniforms {
    mvp: Option<glow::UniformLocation>,
    off: Option<glow::UniformLocation>,
    k: Option<glow::UniformLocation>,
    flat: Option<glow::UniformLocation>,
    uv: Option<glow::UniformLocation>,
    color: Option<glow::UniformLocation>,
    alpha: Option<glow::UniformLocation>,
    use_tex: Option<glow::UniformLocation>,
    tex: Option<glow::UniformLocation>,
    eye: Option<glow::UniformLocation>,
    fog: Option<glow::UniformLocation>,
    fog_color: Option<glow::UniformLocation>,
    morph: Option<glow::UniformLocation>,
    uv2: Option<glow::UniformLocation>,
    tex2: Option<glow::UniformLocation>,
    mix: Option<glow::UniformLocation>,
}

struct Gpu {
    program: glow::Program,
    uniforms: Uniforms,
    meshes: Pool<GlMesh>,
    textures: Pool<GlTexture>,
    /// Meshes made for one frame, freed when it is drawn.
    scratch: Vec<GlMesh>,
    /// The egui pass last drawn in; every view drawn in one pass shares it.
    frame: u64,
    /// What the views drawn so far in this pass have uploaded, so a second
    /// view does not get a budget of its own on top of the first.
    spent: Spent,
    anisotropy: Option<f32>,
    /// The time the frame being drawn eases to.
    now: Instant,
}

/// The uploads of one pass, over all the views drawn in it.
#[derive(Default, Clone, Copy)]
struct Spent {
    textures: usize,
    meshes: usize,
    upload_ms: f32,
}

/// What a frame may still upload, and what it did.
#[derive(Default)]
struct Budget {
    textures: usize,
    /// Milliseconds spent making textures in this pass.
    upload_ms: f32,
    meshes: usize,
    transient: u32,
    draws: u32,
    textured: u32,
    deferred: bool,
    /// Something drawn is still easing in.
    easing: bool,
}

/// None until first used. `Err` when this GL cannot run the shaders; the map
/// then says so instead of drawing.
static GPU: Mutex<Option<Result<Gpu, String>>> = Mutex::new(None);

const VERTEX: &str = r#"
uniform mat4 u_mvp;
uniform vec3 u_off;   // east, north in metres from the view centre, and minus its height
uniform float u_k;    // true metres per mercator metre at the centre
uniform float u_flat; // 1 draws at the centre's height
uniform vec4 u_uv;
uniform vec3 u_eye;
uniform float u_morph; // 1 draws the mesh's own heights, 0 those it replaced
uniform vec4 u_uv2;
in vec3 a_pos;
in vec2 a_uv;
in float a_shade;
in float a_delta;
out vec2 v_uv;
out vec2 v_uv2;
out float v_shade;
out float v_dist;
void main() {
    float z = u_morph < 1.0 ? a_pos.z + a_delta * (1.0 - u_morph) : a_pos.z;
    float up = u_flat > 0.5 ? 0.0 : z + u_off.z;
    vec3 p = vec3(a_pos.xy * u_k + u_off.xy, up);
    gl_Position = u_mvp * vec4(p, 1.0);
    v_uv = u_uv.xy + a_uv * u_uv.zw;
    v_uv2 = u_uv2.xy + a_uv * u_uv2.zw;
    v_shade = a_shade;
    v_dist = length(p - u_eye);
}
"#;

const FRAGMENT: &str = r#"
uniform sampler2D u_tex;
uniform sampler2D u_tex2;
uniform float u_mix;  // below 1 the image fades in over u_tex2
uniform float u_use_tex;
uniform vec3 u_color;
uniform float u_alpha;
uniform vec3 u_fog;   // start, end, and 1 when there is fog
uniform vec3 u_fog_color;
in vec2 v_uv;
in vec2 v_uv2;
in float v_shade;
in float v_dist;
out vec4 frag;
void main() {
    vec3 base = u_use_tex > 0.5 ? texture(u_tex, v_uv).rgb : u_color;
    if (u_use_tex > 0.5 && u_mix < 1.0) {
        base = mix(texture(u_tex2, v_uv2).rgb, base, u_mix);
    }
    float f = u_fog.z > 0.5 ? smoothstep(u_fog.x, u_fog.y, v_dist) : 0.0;
    frag = vec4(mix(base * v_shade, u_fog_color, f), u_alpha);
}
"#;

/// What the OpenGL context offers, as far as the 3D view needs to know.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Caps {
    /// GLSL with `in` and `out` (330 core, or ES 300).
    pub new_glsl: bool,
    /// Bits of the window's depth buffer; `None` when the driver would not say.
    pub depth_bits: Option<i32>,
    /// Largest texture side; 0 when unknown.
    pub max_texture: i32,
    /// Bits of the window's stencil buffer; `None` when the driver would not say.
    pub stencil_bits: Option<i32>,
}

/// Whether the 3D view can run on a context with these `caps`, and why not.
pub fn check_caps(c: &Caps) -> Result<(), String> {
    if !c.new_glsl {
        return Err("this OpenGL has no GLSL with `in` and `out`".into());
    }
    if c.depth_bits == Some(0) {
        return Err("the window has no depth buffer".into());
    }
    if c.max_texture > 0 && c.max_texture < 256 {
        return Err(format!(
            "this OpenGL cannot hold a 256 pixel map tile (its limit is {})",
            c.max_texture
        ));
    }
    Ok(())
}

/// Drops the errors so far. Bounded: a lost context answers with one for ever.
unsafe fn clear_errors(gl: &glow::Context) {
    for _ in 0..64 {
        if gl.get_error() == glow::NO_ERROR {
            break;
        }
    }
}

unsafe fn read_caps(gl: &glow::Context) -> Caps {
    let version = egui_glow::ShaderVersion::get(gl);
    clear_errors(gl);
    let mut depth = gl.get_framebuffer_attachment_parameter_i32(
        glow::FRAMEBUFFER,
        glow::DEPTH,
        glow::FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE,
    );
    if gl.get_error() != glow::NO_ERROR {
        depth = -1;
    }
    if depth == 0 {
        // A compatibility context answers this one where the first is refused.
        let old = gl.get_parameter_i32(glow::DEPTH_BITS);
        depth = if gl.get_error() == glow::NO_ERROR { old } else { 0 };
    }
    clear_errors(gl);
    let mut stencil = gl.get_framebuffer_attachment_parameter_i32(
        glow::FRAMEBUFFER,
        glow::STENCIL,
        glow::FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE,
    );
    if gl.get_error() != glow::NO_ERROR {
        stencil = -1;
    }
    if stencil <= 0 {
        let old = gl.get_parameter_i32(glow::STENCIL_BITS);
        stencil = if gl.get_error() == glow::NO_ERROR { old } else { stencil };
    }
    clear_errors(gl);
    let max_texture = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
    clear_errors(gl);
    Caps {
        new_glsl: version.is_new_shader_interface(),
        depth_bits: (depth >= 0).then_some(depth),
        max_texture,
        stencil_bits: (stencil >= 0).then_some(stencil),
    }
}

unsafe fn compile(gl: &glow::Context, kind: u32, header: &str, body: &str) -> Result<glow::Shader, String> {
    let shader = gl.create_shader(kind)?;
    gl.shader_source(shader, &format!("{header}\nprecision highp float;\n{body}"));
    gl.compile_shader(shader);
    if gl.get_shader_compile_status(shader) {
        Ok(shader)
    } else {
        let log = gl.get_shader_info_log(shader);
        gl.delete_shader(shader);
        Err(format!("a shader does not compile: {}", log.trim()))
    }
}

unsafe fn create(gl: &glow::Context) -> Result<Gpu, String> {
    if let Ok(reason) = std::env::var(FAIL_ENV) {
        return Err(reason);
    }
    let caps = read_caps(gl);
    check_caps(&caps)?;
    // A driver that will not say is taken at the window's word: it was asked for one.
    NO_STENCIL.store(caps.stencil_bits == Some(0), Ordering::Relaxed);
    let version = egui_glow::ShaderVersion::get(gl);
    let header = version.version_declaration();
    let vs = compile(gl, glow::VERTEX_SHADER, header, VERTEX)?;
    let fs = match compile(gl, glow::FRAGMENT_SHADER, header, FRAGMENT) {
        Ok(fs) => fs,
        Err(e) => {
            gl.delete_shader(vs);
            return Err(e);
        }
    };
    let program = match gl.create_program() {
        Ok(program) => program,
        Err(e) => {
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            return Err(e);
        }
    };
    gl.attach_shader(program, vs);
    gl.attach_shader(program, fs);
    gl.bind_attrib_location(program, 0, "a_pos");
    gl.bind_attrib_location(program, 1, "a_uv");
    gl.bind_attrib_location(program, 2, "a_shade");
    gl.bind_attrib_location(program, 3, "a_delta");
    gl.link_program(program);
    gl.detach_shader(program, vs);
    gl.detach_shader(program, fs);
    gl.delete_shader(vs);
    gl.delete_shader(fs);
    if !gl.get_program_link_status(program) {
        let log = gl.get_program_info_log(program);
        gl.delete_program(program);
        return Err(format!("the shaders do not link: {}", log.trim()));
    }
    let u = |name: &str| gl.get_uniform_location(program, name);
    let anisotropy = gl
        .supported_extensions()
        .iter()
        .any(|e| e.ends_with("texture_filter_anisotropic"))
        .then(|| gl.get_parameter_f32(0x84FF).clamp(1.0, 8.0));
    clear_errors(gl);
    Ok(Gpu {
        uniforms: Uniforms {
            mvp: u("u_mvp"),
            off: u("u_off"),
            k: u("u_k"),
            flat: u("u_flat"),
            uv: u("u_uv"),
            color: u("u_color"),
            alpha: u("u_alpha"),
            use_tex: u("u_use_tex"),
            tex: u("u_tex"),
            eye: u("u_eye"),
            fog: u("u_fog"),
            fog_color: u("u_fog_color"),
            morph: u("u_morph"),
            uv2: u("u_uv2"),
            tex2: u("u_tex2"),
            mix: u("u_mix"),
        },
        program,
        meshes: Pool::new(),
        textures: Pool::new(),
        scratch: Vec::new(),
        frame: 0,
        spent: Spent::default(),
        anisotropy,
        now: Instant::now(),
    })
}

unsafe fn make_mesh(gl: &glow::Context, mesh: &MeshData) -> Option<GlMesh> {
    if mesh.indices.is_empty() {
        return None;
    }
    let vao = gl.create_vertex_array().ok()?;
    let Ok(vbo) = gl.create_buffer() else {
        gl.delete_vertex_array(vao);
        return None;
    };
    let Ok(ebo) = gl.create_buffer() else {
        gl.delete_vertex_array(vao);
        gl.delete_buffer(vbo);
        return None;
    };
    gl.bind_vertex_array(Some(vao));
    gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
    gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&mesh.verts), glow::STATIC_DRAW);
    gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
    gl.buffer_data_u8_slice(
        glow::ELEMENT_ARRAY_BUFFER,
        as_bytes(&mesh.indices[..]),
        glow::STATIC_DRAW,
    );
    let stride = (FLOATS * 4) as i32;
    gl.enable_vertex_attrib_array(0);
    gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, stride, 0);
    gl.enable_vertex_attrib_array(1);
    gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 12);
    gl.enable_vertex_attrib_array(2);
    gl.vertex_attrib_pointer_f32(2, 1, glow::FLOAT, false, stride, 20);
    let delta = match &mesh.morph {
        Some(m) => {
            let Ok(buf) = gl.create_buffer() else {
                gl.bind_vertex_array(None);
                gl.delete_vertex_array(vao);
                gl.delete_buffer(vbo);
                gl.delete_buffer(ebo);
                return None;
            };
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buf));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&m.delta), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(3);
            gl.vertex_attrib_pointer_f32(3, 1, glow::FLOAT, false, 4, 0);
            Some(buf)
        }
        None => None,
    };
    gl.bind_vertex_array(None);
    Some(GlMesh {
        vao,
        vbo,
        ebo,
        delta,
        count: mesh.indices.len() as i32,
    })
}

unsafe fn free_mesh(gl: &glow::Context, m: &GlMesh) {
    gl.delete_vertex_array(m.vao);
    gl.delete_buffer(m.vbo);
    gl.delete_buffer(m.ebo);
    if let Some(d) = m.delta {
        gl.delete_buffer(d);
    }
}

impl Gpu {
    unsafe fn upload_texture(&mut self, gl: &glow::Context, t: &Texture) -> Option<()> {
        if self.textures.contains(t.id) {
            return Some(());
        }
        let [w, h] = t.image.size;
        let texture = gl.create_texture().ok()?;
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        let bytes = as_bytes(&t.image.pixels);
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w as i32,
            h as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(bytes)),
        );
        gl.generate_mipmap(glow::TEXTURE_2D);
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR_MIPMAP_LINEAR as i32,
        );
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        if let Some(a) = self.anisotropy {
            gl.tex_parameter_f32(glow::TEXTURE_2D, 0x84FE, a);
        }
        self.textures.insert(
            t.id,
            GlTexture {
                texture,
                born: Instant::now(),
            },
            self.frame,
        );
        Some(())
    }

    /// The first of the item's images that is on the GPU or fits this
    /// frame's upload budget, with the part of it the item covers.
    unsafe fn pick_texture(&mut self, gl: &glow::Context, item: &Item, b: &mut Budget) -> Option<(u64, [f32; 4])> {
        let wanted = item.texture.iter().map(|t| (t, item.uv));
        let spare = item.fallback.iter().map(|(t, uv)| (t, *uv));
        for (t, uv) in wanted.chain(spare) {
            if self.textures.contains(t.id) {
                return Some((t.id, uv));
            }
            if b.textures < UPLOADS_PER_FRAME && (b.textures == 0 || b.upload_ms < UPLOAD_MS) {
                let began = std::time::Instant::now();
                let made = self.upload_texture(gl, t);
                b.upload_ms += began.elapsed().as_secs_f32() * 1000.0;
                if made.is_some() {
                    b.textures += 1;
                    return Some((t.id, uv));
                }
            } else {
                b.deferred = true;
            }
        }
        None
    }

    /// What the item's own image, `picked` and only just uploaded, fades in
    /// over: the coarser image drawn before it, with its `uv` and how far the
    /// fade has come.
    fn fading_over(&mut self, item: &Item, picked: u64) -> Option<(glow::Texture, [f32; 4], f32)> {
        if item.texture.as_ref().map(|t| t.id) != Some(picked) {
            return None;
        }
        let born = self.textures.touch(picked, self.frame)?.born;
        let (under, uv) = item.fallback.as_ref()?;
        let mix = fade(born, self.now, self.textures.contains(under.id))?;
        let texture = self.textures.touch(under.id, self.frame)?.texture;
        Some((texture, *uv, mix))
    }

    unsafe fn draw(&mut self, gl: &glow::Context, scene: &Scene, item: &Item, b: &mut Budget) {
        if let Some(count) = self.bind(gl, scene, item, b) {
            gl.draw_elements(glow::TRIANGLES, count, glow::UNSIGNED_INT, 0);
        }
    }

    /// A volume: what the depth buffer holds inside it is counted in the
    /// stencil (the faces behind it, front against back, so a hill in front
    /// of the volume counts nothing), then coloured once and the count put
    /// back to zero. Depth is neither written nor, for the colour, tested.
    unsafe fn draw_volume(&mut self, gl: &glow::Context, scene: &Scene, item: &Item, b: &mut Budget) {
        let Some(count) = self.bind(gl, scene, item, b) else {
            return;
        };
        gl.color_mask(false, false, false, false);
        gl.stencil_func(glow::ALWAYS, 0, 0xFF);
        gl.stencil_op_separate(glow::FRONT, glow::KEEP, glow::DECR_WRAP, glow::KEEP);
        gl.stencil_op_separate(glow::BACK, glow::KEEP, glow::INCR_WRAP, glow::KEEP);
        gl.draw_elements(glow::TRIANGLES, count, glow::UNSIGNED_INT, 0);
        gl.color_mask(true, true, true, true);
        gl.disable(glow::DEPTH_TEST);
        gl.stencil_func(glow::NOTEQUAL, 0, 0xFF);
        gl.stencil_op(glow::ZERO, glow::ZERO, glow::ZERO);
        gl.draw_elements(glow::TRIANGLES, count, glow::UNSIGNED_INT, 0);
        gl.enable(glow::DEPTH_TEST);
    }

    /// Makes the item's mesh, texture and uniforms current; the number of
    /// indices to draw, or `None` when it has to wait for another frame.
    unsafe fn bind(&mut self, gl: &glow::Context, scene: &Scene, item: &Item, b: &mut Budget) -> Option<i32> {
        let (vao, count) = if item.transient {
            let m = make_mesh(gl, &item.mesh)?;
            let r = (m.vao, m.count);
            self.scratch.push(m);
            b.transient += 1;
            r
        } else {
            let id = match resident_mesh(item, |id| self.meshes.contains(id), b.meshes < MESH_UPLOADS_PER_FRAME) {
                Resident::Here(id) => id,
                Resident::Upload => {
                    let m = make_mesh(gl, &item.mesh)?;
                    self.meshes.insert(item.mesh.id, m, self.frame);
                    b.meshes += 1;
                    item.mesh.id
                }
                Resident::Stand(id) => {
                    b.deferred = true;
                    id
                }
                Resident::Wait => {
                    b.deferred = true;
                    return None;
                }
            };
            let m = self.meshes.touch(id, self.frame)?;
            (m.vao, m.count)
        };
        let drawn = match &item.previous {
            Some(p) if !item.transient && !self.meshes.contains(item.mesh.id) => p.as_ref(),
            _ => item.mesh.as_ref(),
        };
        let morph = drawn.morph_progress(self.now);
        let picked = self.pick_texture(gl, item, b);
        let under = picked.and_then(|(id, _)| self.fading_over(item, id));
        b.easing |= morph < 1.0 || under.is_some();
        let u = &self.uniforms;
        let off = (
            ((item.origin.0 - scene.centre.0) * scene.k) as f32,
            ((item.origin.1 - scene.centre.1) * scene.k) as f32,
            (-scene.ground) as f32,
        );
        let uv = picked.map_or(item.uv, |(_, uv)| uv);
        gl.uniform_3_f32(u.off.as_ref(), off.0, off.1, off.2);
        gl.uniform_1_f32(u.flat.as_ref(), if item.flat { 1.0 } else { 0.0 });
        gl.uniform_4_f32(u.uv.as_ref(), uv[0], uv[1], uv[2], uv[3]);
        gl.uniform_3_f32(u.color.as_ref(), item.color[0], item.color[1], item.color[2]);
        gl.uniform_1_f32(u.alpha.as_ref(), item.alpha);
        gl.uniform_1_f32(u.morph.as_ref(), morph);
        match under {
            Some((texture, uv2, mix)) => {
                gl.active_texture(glow::TEXTURE1);
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.active_texture(glow::TEXTURE0);
                gl.uniform_4_f32(u.uv2.as_ref(), uv2[0], uv2[1], uv2[2], uv2[3]);
                gl.uniform_1_f32(u.mix.as_ref(), mix);
            }
            None => gl.uniform_1_f32(u.mix.as_ref(), 1.0),
        }
        match picked.and_then(|(id, _)| self.textures.touch(id, self.frame)) {
            Some(t) => {
                gl.uniform_1_f32(u.use_tex.as_ref(), 1.0);
                gl.bind_texture(glow::TEXTURE_2D, Some(t.texture));
            }
            None => gl.uniform_1_f32(u.use_tex.as_ref(), 0.0),
        }
        gl.bind_vertex_array(Some(vao));
        b.draws += 1;
        if picked.is_some() {
            b.textured += 1;
        }
        Some(count)
    }

    /// Frees the meshes made for one paint only.
    unsafe fn free_scratch(&mut self, gl: &glow::Context) {
        for m in self.scratch.drain(..) {
            free_mesh(gl, &m);
        }
    }

    /// Lets go of what the frames before stopped drawing. Run as a new frame
    /// begins, so what any view drew in the last one stays.
    unsafe fn forget_unused(&mut self, gl: &glow::Context) {
        let frame = self.frame;
        self.meshes.sweep(frame, KEEP_FRAMES, MAX_MESHES, |m| free_mesh(gl, &m));
        self.textures
            .sweep(frame, KEEP_FRAMES, MAX_TEXTURES, |t| gl.delete_texture(t.texture));
    }
}

/// Which mesh an item is drawn with this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Resident {
    /// Its own, already on the GPU.
    Here(u64),
    /// Its own, uploaded now.
    Upload,
    /// The one it replaced, still on the GPU, while its own waits.
    Stand(u64),
    /// Nothing yet.
    Wait,
}

/// How far an image uploaded at `born` has faded in over the one drawn
/// before it, or `None` once it is wholly in or when there is nothing on the
/// GPU under it to fade from.
fn fade(born: Instant, now: Instant, under_here: bool) -> Option<f32> {
    let mix = progress(born, now, FADE_MS);
    (under_here && mix < 1.0).then_some(mix)
}

fn resident_mesh(item: &Item, on_gpu: impl Fn(u64) -> bool, may_upload: bool) -> Resident {
    if on_gpu(item.mesh.id) {
        Resident::Here(item.mesh.id)
    } else if may_upload {
        Resident::Upload
    } else {
        match item.previous.as_ref().map(|p| p.id).filter(|id| on_gpu(*id)) {
            Some(id) => Resident::Stand(id),
            None => Resident::Wait,
        }
    }
}

fn as_bytes<T: Copy>(v: &[T]) -> &[u8] {
    // SAFETY: f32 and u32 have no padding and any bit pattern is a valid u8.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), std::mem::size_of_val(v)) }
}

/// Why the 3D view cannot draw on this machine, once that is known.
pub fn failure() -> Option<String> {
    let guard = GPU.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(Err(e)) => Some(e.clone()),
        _ => None,
    }
}

/// Draws `scene` into the callback's viewport: depth cleared inside the
/// clip, ground opaque, buildings blended after it.
///
/// # Safety
/// Must be called on egui_glow's context, from inside its paint.
pub unsafe fn paint(gl: &glow::Context, scene: &Scene) {
    let started = std::time::Instant::now();
    let mut guard = GPU.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let made = create(gl);
        if let Err(e) = &made {
            eprintln!("corvus-gcs: no 3D map: {e}");
        }
        *guard = Some(made);
    }
    let Some(Ok(gpu)) = guard.as_mut() else { return };
    let first_of_pass = scene.pass > gpu.frame;
    if first_of_pass {
        gpu.forget_unused(gl);
        DEFERRED.store(false, Ordering::Relaxed);
        EASING.store(false, Ordering::Relaxed);
        gpu.frame = scene.pass;
        gpu.spent = Spent::default();
    }

    gl.depth_mask(true);
    gl.clear_depth_f32(1.0);
    gl.stencil_mask(0xFF);
    gl.clear_stencil(0);
    gl.clear(glow::DEPTH_BUFFER_BIT | glow::STENCIL_BUFFER_BIT);
    gl.enable(glow::DEPTH_TEST);
    gl.depth_func(glow::LEQUAL);
    gl.disable(glow::CULL_FACE);

    gl.use_program(Some(gpu.program));
    gl.uniform_matrix_4_f32_slice(gpu.uniforms.mvp.as_ref(), false, &scene.mvp);
    gl.uniform_1_f32(gpu.uniforms.k.as_ref(), scene.k as f32);
    gl.uniform_1_i32(gpu.uniforms.tex.as_ref(), 0);
    gl.uniform_1_i32(gpu.uniforms.tex2.as_ref(), 1);
    gpu.now = Instant::now();
    match scene.fog {
        Some(f) => {
            gl.uniform_3_f32(gpu.uniforms.eye.as_ref(), f.eye[0], f.eye[1], f.eye[2]);
            gl.uniform_3_f32(gpu.uniforms.fog.as_ref(), f.start, f.end.max(f.start + 1.0), 1.0);
            gl.uniform_3_f32(gpu.uniforms.fog_color.as_ref(), f.color[0], f.color[1], f.color[2]);
        }
        None => {
            gl.uniform_3_f32(gpu.uniforms.eye.as_ref(), 0.0, 0.0, 0.0);
            gl.uniform_3_f32(gpu.uniforms.fog.as_ref(), 0.0, 1.0, 0.0);
        }
    }
    gl.active_texture(glow::TEXTURE0);

    let mut budget = Budget {
        textures: gpu.spent.textures,
        upload_ms: gpu.spent.upload_ms,
        meshes: gpu.spent.meshes,
        ..Budget::default()
    };
    gl.disable(glow::BLEND);
    for item in &scene.ground_items {
        gpu.draw(gl, scene, item, &mut budget);
    }
    if !scene.building_items.is_empty() {
        gl.enable(glow::BLEND);
        gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
        for item in &scene.building_items {
            gpu.draw(gl, scene, item, &mut budget);
        }
        gl.disable(glow::BLEND);
    }
    if !(scene.area_items.is_empty() && scene.line_items.is_empty()) {
        gl.enable(glow::BLEND);
        gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
        let stencil = stencil_ok();
        if stencil && scene.area_items.iter().any(|i| i.volume) {
            gl.enable(glow::STENCIL_TEST);
            gl.depth_mask(false);
            for item in scene.area_items.iter().filter(|i| i.volume) {
                gpu.draw_volume(gl, scene, item, &mut budget);
            }
            gl.depth_mask(true);
            gl.disable(glow::STENCIL_TEST);
            gl.stencil_op(glow::KEEP, glow::KEEP, glow::KEEP);
            gl.stencil_func(glow::ALWAYS, 0, 0xFF);
        } else if scene.area_items.iter().any(|i| i.volume) {
            // The view made these before the missing buffer was known: it
            // lays them again as meshes for the next frame.
            budget.deferred = true;
        }
        gl.enable(glow::POLYGON_OFFSET_FILL);
        gl.polygon_offset(-2.0, -2.0);
        for item in scene.area_items.iter().filter(|i| !i.volume) {
            gpu.draw(gl, scene, item, &mut budget);
        }
        // A line's casing and its colour lie in one plane: were the casing
        // to write depth, it would hide the colour drawn on it in patches.
        gl.depth_mask(false);
        for item in &scene.line_items {
            gpu.draw(gl, scene, item, &mut budget);
        }
        gl.depth_mask(true);
        gl.disable(glow::POLYGON_OFFSET_FILL);
        gl.disable(glow::BLEND);
    }
    gl.bind_vertex_array(None);
    gl.disable(glow::DEPTH_TEST);
    gpu.free_scratch(gl);
    if budget.deferred {
        DEFERRED.store(true, Ordering::Relaxed);
    }
    if budget.easing {
        EASING.store(true, Ordering::Relaxed);
    }
    gpu.spent = Spent {
        textures: budget.textures,
        meshes: budget.meshes,
        upload_ms: budget.upload_ms,
    };
    // The numbers are those of the whole pass: every view drawn in it.
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    if first_of_pass {
        s.draws = 0;
        s.textured = 0;
        s.transient = 0;
        s.deferred = false;
        s.submit_ms = 0.0;
    }
    s.draws += budget.draws;
    s.textured += budget.textured;
    s.meshes_uploaded = budget.meshes as u32;
    s.textures_uploaded = budget.textures as u32;
    s.transient += budget.transient;
    s.deferred |= budget.deferred;
    s.live_meshes = gpu.meshes.len();
    s.live_textures = gpu.textures.len();
    s.submit_ms += started.elapsed().as_secs_f32() * 1000.0;
}

static RELEASE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Asks for every GL object to go at the next paint of the flat map, which is
/// the first thing that has the context once the 3D view is left.
pub fn request_release() {
    RELEASE.store(true, Ordering::Relaxed);
}

pub fn release_pending() -> bool {
    RELEASE.load(Ordering::Relaxed)
}

/// Frees the GL objects when a release was asked for; the next 3D paint makes
/// them again.
///
/// # Safety
/// Must be called on egui_glow's context, from inside its paint.
pub unsafe fn release_if_requested(gl: &glow::Context, pass: u64) {
    if !RELEASE.load(Ordering::Relaxed) || still_drawn(pass) {
        return;
    }
    RELEASE.store(false, Ordering::Relaxed);
    destroy(gl);
}

/// Whether a 3D view drew in `pass` or the one before: the flat map is drawn
/// before the small flight view over it, so a release asked for then waits
/// until no view draws any more instead of taking the objects from one that
/// still does.
fn still_drawn(pass: u64) -> bool {
    let guard = GPU.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(Ok(gpu)) => drawn_since(gpu.frame, pass),
        _ => false,
    }
}

/// Whether a view last drawn in pass `last` (0: never) drew in `pass` or the
/// one before.
fn drawn_since(last: u64, pass: u64) -> bool {
    last > 0 && last.saturating_add(1) >= pass
}

/// Frees the GL objects. Called with the context on the way out.
pub fn destroy(gl: &glow::Context) {
    let mut guard = GPU.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Ok(mut gpu)) = guard.take() {
        // SAFETY: the objects were made on this context and nothing uses
        // them once the window is closing.
        unsafe {
            gl.delete_program(gpu.program);
            gpu.meshes.drain(|m| free_mesh(gl, &m));
            gpu.textures.drain(|t| gl.delete_texture(t.texture));
            for m in gpu.scratch.drain(..) {
                free_mesh(gl, &m);
            }
        }
    }
    *STATS.lock().unwrap_or_else(|e| e.into_inner()) = Stats::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_never_reused() {
        let a = next_id();
        let b = next_id();
        assert!(b > a);
    }

    #[test]
    fn a_mesh_has_whole_vertices() {
        let m = MeshData::new(vec![0.0; FLOATS * 3], vec![0, 1, 2]);
        assert_eq!(m.verts.len() / FLOATS, 3);
    }

    #[test]
    fn a_rebuilt_mesh_waiting_for_upload_is_stood_in_for_by_the_one_it_replaced() {
        let old = Arc::new(MeshData::new(vec![0.0; FLOATS * 3], vec![0, 1, 2]));
        let new = Arc::new(MeshData::new(vec![0.0; FLOATS * 3], vec![0, 1, 2]));
        let item = Item {
            mesh: new.clone(),
            origin: (0.0, 0.0),
            texture: None,
            uv: [0.0, 0.0, 1.0, 1.0],
            fallback: None,
            previous: Some(old.clone()),
            flat: false,
            color: [1.0; 3],
            alpha: 1.0,
            transient: false,
            volume: false,
        };
        let only_old = |id: u64| id == old.id;
        assert_eq!(resident_mesh(&item, only_old, true), Resident::Upload);
        assert_eq!(
            resident_mesh(&item, only_old, false),
            Resident::Stand(old.id),
            "past the budget the ground keeps its old shape instead of a hole"
        );
        assert_eq!(resident_mesh(&item, |id| id == new.id, false), Resident::Here(new.id));
        assert_eq!(resident_mesh(&item, |_| false, false), Resident::Wait);
    }

    #[test]
    fn a_new_shape_eases_in_from_the_one_it_replaced() {
        let born = Instant::now();
        let at = |ms: u64| born + std::time::Duration::from_millis(ms);
        let mut verts = vec![0.0; FLOATS * 2];
        verts[2] = 100.0;
        verts[FLOATS + 2] = 50.0;
        let m = MeshData::new(verts, vec![0, 1, 1]).with_morph(vec![20.0, -10.0], born);
        assert_eq!(m.height_now(0, born), Some(120.0), "it starts where the old one was");
        assert_eq!(m.height_now(1, born), Some(40.0));
        let half = m.height_now(0, at(MORPH_MS as u64 / 2)).unwrap_or(0.0);
        assert!((half - 110.0).abs() < 0.5, "half way it is half way: {half}");
        assert_eq!(m.height_now(0, at(MORPH_MS as u64 + 1)), Some(100.0));
        assert_eq!(m.morph_progress(at(MORPH_MS as u64 + 1)), 1.0);
        let mut last = f32::MAX;
        for ms in (0..=MORPH_MS as u64).step_by(15) {
            let h = m.height_now(0, at(ms)).unwrap_or(0.0);
            assert!(h <= last + 1e-4, "the ease never turns back");
            last = h;
        }
    }

    #[test]
    fn a_shape_too_close_or_of_another_mesh_does_not_ease() {
        let born = Instant::now();
        let same = MeshData::new(vec![0.0; FLOATS * 2], vec![0, 1, 1]).with_morph(vec![0.01, -0.02], born);
        assert!(same.morph.is_none(), "nothing to see, nothing held");
        let other = MeshData::new(vec![0.0; FLOATS * 2], vec![0, 1, 1]).with_morph(vec![5.0; 3], born);
        assert!(
            other.morph.is_none(),
            "a delta of another mesh is never read past its end"
        );
        assert_eq!(other.morph_progress(born), 1.0);
    }

    #[test]
    fn a_finer_image_fades_in_over_the_coarser_one_and_then_stands_alone() {
        let born = Instant::now();
        let at = |ms: u64| born + std::time::Duration::from_millis(ms);
        assert_eq!(
            fade(born, born, true),
            Some(0.0),
            "the first frame still shows the old image"
        );
        let mid = fade(born, at(FADE_MS as u64 / 2), true).unwrap_or(-1.0);
        assert!(mid > 0.3 && mid < 0.7, "{mid}");
        assert_eq!(
            fade(born, at(FADE_MS as u64 + 1), true),
            None,
            "then only the new one is read"
        );
        assert_eq!(fade(born, born, false), None, "with nothing under it, it shows at once");
    }

    fn caps() -> Caps {
        Caps {
            new_glsl: true,
            depth_bits: Some(24),
            max_texture: 8192,
            stencil_bits: Some(8),
        }
    }

    #[test]
    fn a_good_context_is_accepted() {
        assert_eq!(check_caps(&caps()), Ok(()));
        let unknown = Caps {
            depth_bits: None,
            max_texture: 0,
            ..caps()
        };
        assert_eq!(check_caps(&unknown), Ok(()), "a driver that will not say is trusted");
    }

    #[test]
    fn a_context_that_cannot_run_the_view_says_why() {
        let old = Caps {
            new_glsl: false,
            ..caps()
        };
        assert!(check_caps(&old).unwrap_err().contains("GLSL"));
        let flat = Caps {
            depth_bits: Some(0),
            ..caps()
        };
        assert!(check_caps(&flat).unwrap_err().contains("depth buffer"));
        let tiny = Caps {
            max_texture: 128,
            ..caps()
        };
        assert!(check_caps(&tiny).unwrap_err().contains("256 pixel"));
    }

    #[test]
    fn a_pool_lets_go_of_what_went_unused() {
        let mut pool: Pool<u32> = Pool::new();
        for i in 0..1000u64 {
            pool.insert(i, i as u32, i);
            pool.sweep(i, 10, usize::MAX, |_| {});
            assert!(pool.len() <= 11, "frame {i}: {} held", pool.len());
        }
        let mut freed = Vec::new();
        pool.sweep(5000, 10, usize::MAX, |v| freed.push(v));
        assert_eq!(pool.len(), 0, "an idle view holds nothing");
        assert_eq!(freed.len(), 11);
    }

    #[test]
    fn a_pool_stays_under_its_bound_however_fast_it_fills() {
        let mut pool: Pool<u32> = Pool::new();
        let mut freed = 0;
        for i in 0..5000u64 {
            for j in 0..10 {
                pool.insert(i * 10 + j, 0, i);
            }
            pool.sweep(i + 1, KEEP_FRAMES, 300, |_| freed += 1);
            assert!(pool.len() <= 300, "frame {i}: {} held", pool.len());
        }
        assert_eq!(freed + pool.len(), 50_000, "every object was freed or is still held");
    }

    #[test]
    fn a_pool_keeps_what_the_frame_drew_even_past_its_bound() {
        let mut pool: Pool<u32> = Pool::new();
        for i in 0..20u64 {
            pool.insert(i, 0, 7);
        }
        pool.insert(100, 0, 1);
        let mut freed = 0;
        pool.sweep(7, 240, 5, |_| freed += 1);
        assert_eq!(freed, 1, "only the one not drawn this frame goes");
        assert_eq!(pool.len(), 20);
        let mut left = 0;
        pool.drain(|_| left += 1);
        assert_eq!(left, 20);
        assert_eq!(pool.len(), 0);
    }

    #[test]
    fn touching_marks_an_object_used() {
        let mut pool: Pool<u32> = Pool::new();
        pool.insert(1, 10, 0);
        pool.insert(2, 20, 0);
        assert_eq!(pool.touch(1, 500).copied(), Some(10));
        let mut freed = Vec::new();
        pool.sweep(500, 240, 100, |v| freed.push(v));
        assert_eq!(freed, vec![20]);
        assert!(pool.touch(3, 500).is_none());
    }

    #[test]
    fn the_gpu_is_let_go_of_only_once_no_view_draws() {
        assert!(!drawn_since(0, 5), "never drawn");
        // The flat map asks in pass 42; the small window drew in 41 and will
        // draw in 42 after it.
        assert!(drawn_since(41, 42) && drawn_since(42, 42));
        assert!(!drawn_since(41, 43));
    }

    #[test]
    fn a_refused_context_is_reported_and_clears_with_the_gpu() {
        *GPU.lock().unwrap() = Some(Err("no depth buffer".into()));
        assert_eq!(failure().as_deref(), Some("no depth buffer"));
        *GPU.lock().unwrap() = None;
        assert_eq!(failure(), None);
    }
}
