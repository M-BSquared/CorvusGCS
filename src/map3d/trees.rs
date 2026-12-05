//! OSM trees for the 3D map: the tree points and rows served at
//! `/api/trees/15/x/y.json`, decoded and extruded into compact 3D canopies.

use std::io::Read;

use serde_json::Value;

use crate::map3d::buildings::{self, CELL_Z};
use crate::map3d::camera::mercator;
use crate::map3d::gpu::{MeshData, FLOATS};

/// Same zoom grid and fetch window as OSM buildings.
pub const MIN_ZOOM: f64 = buildings::MIN_ZOOM;
pub const MAX_DRAWN: usize = buildings::MAX_DRAWN;
/// Foliage green base tint multiplied by per-vertex shading in the shader.
const COLOR: [f32; 3] = [0.24, 0.49, 0.25];
const OPACITY: f32 = 0.94;
const SIDES: usize = 6;
const FOUNDATION: f64 = 1.5;

/// One mapped tree: position, total height and crown radius in metres.
#[derive(Debug, Clone, PartialEq)]
pub struct Tree {
    pub lng: f64,
    pub lat: f64,
    pub height: f64,
    pub crown: f64,
}

/// Approximate memory footprint of a decoded tree cell, in bytes.
pub fn bytes_of(list: &[Tree]) -> usize {
    std::mem::size_of_val(list)
}

/// Decodes a gzipped or plain GeoJSON `FeatureCollection` of Point trees.
/// Returns `None` for pending/unavailable/invalid payloads.
pub fn decode(bytes: &[u8]) -> Option<Vec<Tree>> {
    let mut plain = Vec::new();
    let body: &[u8] = if bytes.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(bytes).read_to_end(&mut plain).ok()?;
        &plain
    } else {
        bytes
    };
    let doc: Value = serde_json::from_slice(body).ok()?;
    if doc.get("pending") == Some(&Value::Bool(true))
        || doc.get("unavailable").is_some_and(|u| u != &Value::Bool(false))
    {
        return None;
    }
    let list = doc.get("features")?.as_array()?;
    Some(list.iter().filter_map(feature).collect())
}

fn feature(f: &Value) -> Option<Tree> {
    let coords = f.pointer("/geometry/coordinates")?.as_array()?;
    let (lng, lat) = (coords.first()?.as_f64()?, coords.get(1)?.as_f64()?);
    let num = |k: &str| f.pointer(&format!("/properties/{k}")).and_then(Value::as_f64);
    Some(Tree {
        lng,
        lat,
        height: num("height").unwrap_or(9.0).clamp(3.0, 45.0),
        crown: num("crown").unwrap_or(3.5).clamp(1.5, 12.0),
    })
}

pub fn color() -> [f32; 3] {
    COLOR
}

pub const fn opacity() -> f32 {
    OPACITY
}

/// Builds one batched 3D mesh for all trees in a cell around `origin` (Mercator metres).
/// Returns `None` while the terrain ground height under the first tree is still unknown.
/// When a custom surface model (DOM) sits over bare relief (`bare`) and rises at least
/// 2 m at the tree position, the tree fuses onto `bare` up to the DOM peak height instead
/// of stacking an extra 9 m cone on top of the surface hill.
pub fn cell_mesh(
    list: &[Tree],
    origin: (f64, f64),
    ground: &dyn Fn(f64, f64) -> Option<f64>,
    bare: &dyn Fn(f64, f64) -> Option<f64>,
) -> Option<MeshData> {
    let mut verts: Vec<f32> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let push = |verts: &mut Vec<f32>, x: f64, y: f64, z: f64, shade: f32| -> u32 {
        verts.extend_from_slice(&[x as f32, y as f32, z as f32, 0.0, 0.0, shade]);
        (verts.len() / FLOATS - 1) as u32
    };
    let mut resolved = false;
    for t in list.iter().take(MAX_DRAWN) {
        let g = match ground(t.lng, t.lat) {
            Some(g) => {
                resolved = true;
                g
            }
            None if resolved => continue,
            None => return None,
        };
        let k = t.lat.to_radians().cos().max(0.1);
        let d_lat = (t.crown * 0.5) / 110_540.0;
        let d_lon = (t.crown * 0.5) / (111_320.0 * k);
        let mut peak_surface = g;
        for (ox, oy) in [(d_lon, 0.0), (-d_lon, 0.0), (0.0, d_lat), (0.0, -d_lat)] {
            if let Some(h) = ground(t.lng + ox, t.lat + oy) {
                peak_surface = peak_surface.max(h);
            }
        }
        let (base_z, skirt_z, top_z, radius_m) = match bare(t.lng, t.lat) {
            Some(bare_h) if peak_surface - bare_h > 2.0 => {
                let dom_h = (peak_surface - bare_h).clamp(3.0, 45.0);
                (
                    bare_h - FOUNDATION,
                    bare_h + dom_h * 0.25,
                    (peak_surface + 0.8).max(bare_h + dom_h),
                    t.crown.max(dom_h * 0.36).min(11.0),
                )
            }
            _ => (g - FOUNDATION, g + t.height * 0.28, g + t.height, t.crown),
        };
        let (mx, my) = mercator(t.lng, t.lat);
        let (cx, cy) = (mx - origin.0, my - origin.1);
        let r_merc = radius_m / k;
        let trunk_r = r_merc * 0.22;

        let foot_start = (verts.len() / FLOATS) as u32;
        for i in 0..SIDES {
            let a = std::f64::consts::TAU * i as f64 / SIDES as f64;
            push(&mut verts, cx + trunk_r * a.cos(), cy + trunk_r * a.sin(), base_z, 0.42);
        }
        let mid_start = (verts.len() / FLOATS) as u32;
        for i in 0..SIDES {
            let a = std::f64::consts::TAU * i as f64 / SIDES as f64;
            let (nx, ny) = (a.cos(), a.sin());
            let lit = 0.78 + 0.22 * (nx * -0.45 + ny * 0.89).max(0.0) as f32;
            push(&mut verts, cx + r_merc * nx, cy + r_merc * ny, skirt_z, lit);
        }
        let apex = push(&mut verts, cx, cy, top_z, 1.08);
        for i in 0..SIDES {
            let next = (i + 1) % SIDES;
            let (f0, f1) = (foot_start + i as u32, foot_start + next as u32);
            let (m0, m1) = (mid_start + i as u32, mid_start + next as u32);
            indices.extend_from_slice(&[f0, f1, m1, f0, m1, m0, m0, m1, apex]);
        }
    }
    let _ = CELL_Z;
    (!indices.is_empty()).then(|| MeshData::new(verts, indices))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELL: &str = r#"{"type":"FeatureCollection","features":[
        {"type":"Feature","geometry":{"type":"Point","coordinates":[11.64,48.08]},"properties":{"height":12.0,"crown":4.0}},
        {"type":"Feature","geometry":{"type":"Polygon","coordinates":[[[11.64,48.08]]]},"properties":{}}]}"#;

    #[test]
    fn a_tree_cell_is_decoded_and_extruded() {
        let trees = decode(CELL.as_bytes()).unwrap();
        assert_eq!(trees.len(), 1);
        assert_eq!((trees[0].height, trees[0].crown), (12.0, 4.0));
        let origin = mercator(11.64, 48.08);
        let mesh = cell_mesh(&trees, origin, &|_, _| Some(500.0), &|_, _| None).unwrap();
        assert_eq!(mesh.verts.len() / FLOATS, SIDES * 2 + 1);
        assert_eq!(mesh.indices.len(), SIDES * 9);
        let top = mesh.verts.chunks(FLOATS).map(|v| v[2]).fold(0.0f32, f32::max);
        assert!((top - 512.0).abs() < 1e-3);
        assert!(decode(br#"{"type":"FeatureCollection","features":[],"pending":true}"#).is_none());

        // When a DOM bump sits 18 m over bare relief, fuse onto bare ground up to DOM height.
        let fused = cell_mesh(&trees, origin, &|_, _| Some(518.0), &|_, _| Some(500.0)).unwrap();
        let f_top = fused.verts.chunks(FLOATS).map(|v| v[2]).fold(0.0f32, f32::max);
        let f_low = fused.verts.chunks(FLOATS).map(|v| v[2]).fold(f32::MAX, f32::min);
        assert!((f_low - 498.5).abs() < 1e-3, "grounded at bare relief: {f_low}");
        assert!((f_top - 518.8).abs() < 1e-3, "crown meets DOM elevation: {f_top}");
    }
}
