//! The telemetry review against what `tlog_review.py` makes of the same
//! recordings (synthetic tlogs from `python/tools/tlog_kit.py`).

mod logs_util;

use corvus_core::logs::flight_review::SENSITIVITIES;
use corvus_core::logs::tlog_review::{clear_cache, review_bytes, review_file};
use logs_util::{data_path, diff, load, without_track_speeds};
use serde_json::{json, Value};

const TOLERANCE: f64 = 1e-9;

#[test]
fn every_recording_reviews_as_python_reviews_it() {
    let index = load("logs/tlog_index.json");
    let names: Vec<&str> = index.as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(names.len() >= 20);
    let mut failures = Vec::new();
    for name in names {
        // Decided difference, see `a_damaged_tail_keeps_every_frame_that_is_there`.
        if name == "damaged_tail" {
            continue;
        }
        let blob = std::fs::read(data_path(&format!("logs/{name}.tlog"))).unwrap();
        let expected = load(&format!("logs/{name}.tlog.review.json"));
        for sens in SENSITIVITIES {
            let want = &expected[sens];
            let got = review_bytes(&blob, &format!("{name}.tlog"), sens);
            let got: Value = match got {
                Err(e) => json!({"error": e.0}),
                Ok(v) if sens == "normal" => without_track_speeds(v),
                Ok(v) => json!({"summary": v["summary"], "findings": v["findings"]}),
            };
            let d = diff(want, &got, TOLERANCE);
            if !d.is_empty() {
                failures.push(format!(
                    "{name} [{sens}]: {} differences\n  {}",
                    d.len(),
                    d.iter().take(12).cloned().collect::<Vec<_>>().join("\n  ")
                ));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// The recording with `vel` (cm/s, 65535 for unknown) in every GPS_RAW_INT.
fn with_gps_speed(blob: &[u8], vel: i128) -> Vec<u8> {
    use corvus_core::link::plain::frame::{encode, Proto};
    use corvus_core::link::plain::Value as Wv;
    let mut out = Vec::new();
    let (mut stamp, mut n) = (0u64, 0u8);
    corvus_core::logs::tlog_review::each_frame(blob, |_, frame, message| {
        let mut message = message.clone();
        if message.name() == "GPS_RAW_INT" {
            message = message.with("vel", Wv::Int(vel));
        }
        stamp += 100_000;
        n = n.wrapping_add(1);
        out.extend_from_slice(&stamp.to_be_bytes());
        out.extend_from_slice(&encode(Proto::V2, n, frame.sysid, frame.compid, &message, None).unwrap());
    })
    .unwrap();
    out
}

#[test]
fn a_track_from_either_position_says_how_fast_it_was_flown() {
    let track = |blob: &[u8], name: &str| {
        let review = review_bytes(blob, "a.tlog", "normal").unwrap();
        let plots = review["plots"].as_array().unwrap();
        let track = plots.iter().find(|p| p["id"] == "track").unwrap();
        let series = track["series"].as_array().unwrap();
        series.iter().find(|s| s["name"] == name).unwrap().clone()
    };
    let clean = std::fs::read(data_path("logs/clean.tlog")).unwrap();
    let line = track(&clean, "Estimated position");
    let speeds = line["speed"].as_array().unwrap();
    assert_eq!(speeds.len(), line["x"].as_array().unwrap().len());
    assert!(speeds
        .iter()
        .all(|v| v.as_f64().is_some_and(|v| (0.0..200.0).contains(&v))));
    let gps = std::fs::read(data_path("logs/gps_only_track.tlog")).unwrap();
    let line = track(&with_gps_speed(&gps, 850), "GPS");
    let speeds = line["speed"].as_array().unwrap();
    assert_eq!(speeds.len(), line["x"].as_array().unwrap().len());
    assert!(speeds.iter().all(|v| *v == 8.5));
    let unknown = track(&with_gps_speed(&gps, 65535), "GPS");
    assert!(unknown.get("speed").is_none(), "an unknown speed is not a speed");
}

#[test]
fn a_file_is_reviewed_once_and_its_errors_read_as_python_words() {
    clear_cache();
    let dir = std::env::temp_dir().join(format!("corvus-tlog-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.tlog");
    std::fs::write(&path, std::fs::read(data_path("logs/clean.tlog")).unwrap()).unwrap();
    let first = review_file(&path, "", "normal").unwrap();
    assert_eq!(first["summary"]["name"], "a.tlog");
    assert!(std::sync::Arc::ptr_eq(
        &first,
        &review_file(&path, "", "normal").unwrap()
    ));
    let err = review_file(&dir.join("missing.tlog"), "", "normal").unwrap_err();
    assert_eq!(err.0, "could not read that recording (No such file or directory)");
    std::fs::remove_dir_all(&dir).ok();
}

/// The recording holds 279 frames with a valid checksum, between garbage, frames with a
/// bad checksum, a frame of an unknown message and a cut last frame. `corvus_link`'s
/// pymavlink compatible parser keeps 261 of them: a stray byte that looks like a start
/// of frame makes it swallow the length that byte claims, valid frames included. The
/// Rust parser resyncs byte by byte and keeps all 279. A review that counts frames the
/// file does not hold, or drops frames it does, is wrong, so the Rust answer is the one
/// to keep and the Python is the one that loses data.
#[test]
fn a_damaged_tail_keeps_every_frame_that_is_there() {
    let blob = std::fs::read(data_path("logs/damaged_tail.tlog")).unwrap();
    let python = load("logs/damaged_tail.tlog.review.json");
    assert_eq!(python["normal"]["summary"]["frames"], 261);
    let got = review_bytes(&blob, "damaged_tail.tlog", "normal").unwrap();
    assert_eq!(got["summary"]["frames"], 279);
}

/// The recording with a frame of a camera (component 100, a clock of its own)
/// after every tenth frame, and a radio's report as system 51.
fn with_company(blob: &[u8]) -> Vec<u8> {
    use corvus_core::link::plain::defs::Wire;
    use corvus_core::link::plain::frame::{encode, Proto};
    use corvus_core::link::plain::{Message, Value as Wv};
    let int = |v: i64| Wv::Int(i128::from(v));
    let mut stamp = 0u64;
    let mut out = Vec::new();
    let mut n = 0u32;
    corvus_core::logs::tlog_review::each_frame(blob, |_, frame, message| {
        let mut put = |system: u8, component: u8, m: &Message| {
            stamp += 1000;
            out.extend_from_slice(&stamp.to_be_bytes());
            out.extend_from_slice(&encode(Proto::V2, n as u8, system, component, m, None).unwrap());
        };
        put(frame.sysid, frame.compid, message);
        if n.is_multiple_of(10) {
            let beat = Message::named("HEARTBEAT", Wire::V2)
                .unwrap()
                .with("type", int(30))
                .with("autopilot", int(8));
            put(frame.sysid, 100, &beat);
            let clock = Message::named("SYSTEM_TIME", Wire::V2)
                .unwrap()
                .with("time_boot_ms", int(9_000_000));
            put(frame.sysid, 100, &clock);
            let radio = Message::named("RADIO_STATUS", Wire::V2).unwrap().with("rssi", int(120));
            put(51, 68, &radio);
        }
        n += 1;
    })
    .unwrap();
    out
}

#[test]
fn a_camera_on_board_changes_nothing_about_the_flight_and_a_sik_radio_is_heard() {
    let blob = std::fs::read(data_path("logs/clean.tlog")).unwrap();
    let alone = review_bytes(&blob, "a.tlog", "normal").unwrap();
    let company = review_bytes(&with_company(&blob), "a.tlog", "normal").unwrap();
    assert_eq!(company["modes"], alone["modes"]);
    assert_eq!(company["armed"], alone["armed"]);
    assert_eq!(company["summary"]["duration"], alone["summary"]["duration"]);
    let plots = company["plots"].to_string();
    assert!(plots.contains("Radio") && !alone["plots"].to_string().contains("Radio"));
}
