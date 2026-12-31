//! An operator's model meets the default elevation around it without a step:
//! the tile server fades it in over `EDGE_FEATHER_M` inside its edge, and two
//! neighbouring tiles agree where they meet.

use corvus_core::mapdata::custom_dem as cd;
use corvus_core::mapdata::dem_tiles;
use std::path::PathBuf;

const BASE: f64 = 500.0;
const MODEL: f64 = 600.0;
const Z: i64 = 17;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("corvus-dem-edges-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A 400 m square at 1 m, 600 m high, with a 30 m hole of no data in it.
fn model_file(dir: &std::path::Path) -> PathBuf {
    let n = 400;
    let mut text =
        format!("ncols {n}\nnrows {n}\nxllcorner 692000\nyllcorner 5330000\ncellsize 1\nNODATA_value -9999\n");
    for r in 0..n {
        let row: Vec<&str> = (0..n)
            .map(|c| {
                if (250..280).contains(&r) && (250..280).contains(&c) {
                    "-9999"
                } else {
                    "600"
                }
            })
            .collect();
        text.push_str(&row.join(" "));
        text.push('\n');
    }
    let file = dir.join("square.asc");
    std::fs::write(&file, text).unwrap();
    file
}

/// The largest step between two pixels side by side or one above the other.
fn steepest(h: &[f64]) -> f64 {
    let mut most = 0.0f64;
    for r in 0..256 {
        for c in 0..256 {
            let v = h[r * 256 + c];
            if c + 1 < 256 {
                most = most.max((h[r * 256 + c + 1] - v).abs());
            }
            if r + 1 < 256 {
                most = most.max((h[(r + 1) * 256 + c] - v).abs());
            }
        }
    }
    most
}

fn flat_base(_z: i64, _x: i64, _y: i64) -> Option<Vec<f64>> {
    Some(vec![BASE; 256 * 256])
}

fn heights(store: &cd::CustomDemStore, id: &str, x: i64, y: i64) -> Vec<f64> {
    let (blob, complete) = store.tile(id, Z, x, y, Some(&flat_base)).unwrap();
    assert!(complete, "a tile with the default around it is complete");
    dem_tiles::decode(&blob)
        .unwrap()
        .values
        .iter()
        .map(|v| f64::from(*v) / 256.0 - 32768.0)
        .collect()
}

fn setup(name: &str, feather: f64) -> (PathBuf, cd::CustomDemStore, String, [f64; 4]) {
    let dir = scratch(name);
    let store = cd::CustomDemStore::new(dir.join("store")).with_edge_feather(feather);
    std::fs::create_dir_all(store.root()).unwrap();
    let model = store
        .import_file(&model_file(&dir), "square.asc", "Square", Some(25832), None)
        .unwrap();
    let id = model["id"].as_str().unwrap().to_string();
    let b = [0, 1, 2, 3].map(|i| model["bounds"][i].as_f64().unwrap());
    (dir, store, id, b)
}

#[test]
fn a_model_fades_into_the_default_inside_its_edge() {
    let (dir, store, id, [w, s, _e, n]) = setup("fade", cd::EDGE_FEATHER_M);
    let (px, py) = cd::lonlat_pixel(Z, w, (s + n) / 2.0);
    let (tx, ty) = ((px / 256.0).floor() as i64, (py / 256.0).floor() as i64);
    let h = heights(&store, &id, tx, ty);
    let row = (py - (ty * 256) as f64).floor() as usize;
    let edge = (px - (tx * 256) as f64).round() as usize;
    let line: Vec<f64> = (0..256).map(|i| h[row * 256 + i]).collect();
    for (i, v) in line.iter().enumerate().take(edge.saturating_sub(2)) {
        assert!(
            (v - BASE).abs() < 0.05,
            "outside the model is the default: px {i} = {v}"
        );
    }
    let ground = 156_543.033_928 * ((s + n) / 2.0).to_radians().cos() / f64::from(1u32 << Z);
    // The grid is turned a little against the map (UTM against mercator), and the
    // distance is a chamfer: a few pixels of slack.
    let inside = edge + (cd::EDGE_FEATHER_M / ground * 1.15).ceil() as usize + 3;
    if inside < 256 {
        assert!(
            (line[inside] - MODEL).abs() < 0.05,
            "past the fade is the model: {}",
            line[inside]
        );
    }
    let steepest = line.windows(2).map(|p| (p[1] - p[0]).abs()).fold(0.0, f64::max);
    assert!(
        steepest < 4.0,
        "100 m are spread over the fade, not a step: {steepest} m between two pixels"
    );
    assert!(
        line.windows(2).all(|p| p[1] >= p[0] - 0.05),
        "the fade rises toward the model"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn neighbouring_tiles_meet_without_a_seam_at_the_fade() {
    let (dir, store, id, [w, s, e, n]) = setup("seam", cd::EDGE_FEATHER_M);
    let (px0, py0) = cd::lonlat_pixel(Z, w, n);
    let (px1, py1) = cd::lonlat_pixel(Z, e, s);
    let (x0, x1) = ((px0 / 256.0).floor() as i64, (px1 / 256.0).floor() as i64);
    let (y0, y1) = ((py0 / 256.0).floor() as i64, (py1 / 256.0).floor() as i64);
    assert!(x1 > x0 || y1 > y0, "the model spans more than one tile");
    for ty in y0..=y1 {
        for tx in x0..x1 {
            let (a, b) = (heights(&store, &id, tx, ty), heights(&store, &id, tx + 1, ty));
            for r in 0..256 {
                let jump = (a[r * 256 + 255] - b[r * 256]).abs();
                assert!(jump < 4.0, "tiles {tx} and {} at row {r}: {jump} m", tx + 1);
            }
        }
    }
    for tx in x0..=x1 {
        for ty in y0..y1 {
            let (a, b) = (heights(&store, &id, tx, ty), heights(&store, &id, tx, ty + 1));
            for c in 0..256 {
                let jump = (a[255 * 256 + c] - b[c]).abs();
                assert!(jump < 4.0, "tiles {ty} and {} at column {c}: {jump} m", ty + 1);
            }
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_hole_in_the_data_fades_too_and_no_fade_keeps_the_hard_cut() {
    let (dir, store, id, [w, s, e, n]) = setup("hole", cd::EDGE_FEATHER_M);
    // The hole is rows 250 to 280 from the top and columns 250 to 280 of a 400 m square.
    let (lng, lat) = (w + (e - w) * 265.0 / 400.0, n - (n - s) * 265.0 / 400.0);
    let (px, py) = cd::lonlat_pixel(Z, lng, lat);
    let (tx, ty) = ((px / 256.0).floor() as i64, (py / 256.0).floor() as i64);
    let at = |h: &[f64]| h[(py - (ty * 256) as f64) as usize * 256 + (px - (tx * 256) as f64) as usize];
    let faded = heights(&store, &id, tx, ty);
    assert!(
        (at(&faded) - BASE).abs() < 1.0,
        "the middle of the hole is the default: {}",
        at(&faded)
    );
    let rim = steepest(&faded);
    assert!(rim < 4.0, "no step at the hole's rim: {rim}");
    drop(store);
    let _ = std::fs::remove_dir_all(dir);

    let (dir, hard, id, _) = setup("hard", 0.0);
    let cut = heights(&hard, &id, tx, ty);
    let cliff = steepest(&cut);
    assert!(cliff > 50.0, "without a fade the model is cut off as before: {cliff}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_damaged_model_is_skipped_and_the_others_stay() {
    let (dir, store, id, [w, s, e, n]) = setup("damaged", 0.0);
    let root = store.root().to_path_buf();
    drop(store);
    let good: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join(&id).join("model.json")).unwrap()).unwrap();
    let mut damaged = Vec::new();
    let mut add = |name: &str, change: &dyn Fn(&mut serde_json::Value)| {
        let mut meta = good.clone();
        meta["id"] = serde_json::json!(name);
        change(&mut meta);
        std::fs::create_dir_all(root.join(name)).unwrap();
        for f in std::fs::read_dir(root.join(&id)).unwrap().flatten() {
            std::fs::copy(f.path(), root.join(name).join(f.file_name())).unwrap();
        }
        std::fs::write(root.join(name).join("model.json"), meta.to_string()).unwrap();
        damaged.push(name.to_string());
    };
    add("dem_0000000001", &|m| {
        m["grids"][0]["levels"] = serde_json::json!([]);
        m["grids"][0].as_object_mut().unwrap().remove("kind");
    });
    add("dem_0000000002", &|m| {
        let mut second = m["grids"][0].clone();
        second["levels"] = serde_json::json!([]);
        m["grids"].as_array_mut().unwrap().push(second);
    });
    add("dem_0000000003", &|m| {
        m["grids"][0]["levels"][0]["width"] = serde_json::json!(1u64 << 62);
    });
    add("dem_0000000004", &|m| {
        m["grids"][0]["levels"][0]["width"] = serde_json::json!(0);
    });

    let store = cd::CustomDemStore::new(&root);
    let (px, py) = cd::lonlat_pixel(Z, (w + e) / 2.0, (s + n) / 2.0);
    let (x, y) = ((px / 256.0) as i64, (py / 256.0) as i64);
    for name in &damaged {
        assert!(store.tile(name, Z, x, y, None).is_none(), "{name}");
        assert!(root.join(name).join("model.json").is_file(), "{name} keeps its files");
        assert!(std::fs::read_dir(root.join(name)).unwrap().count() > 1, "{name}");
    }
    let listed: Vec<_> = store.list_models().iter().map(|m| m["id"].clone()).collect();
    assert_eq!(listed, [serde_json::json!(id)]);
    assert!(store.tile(&id, Z, x, y, None).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}
