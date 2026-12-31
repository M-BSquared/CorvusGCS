//! Every setup page against the official parameter list of every firmware
//! release Corvus supports: PX4 1.14 to 1.18 and ArduPilot 4.3 to 4.7.
//!
//! `px4_params.json.gz` is PX4's own parameter reference of each release (type,
//! default, minimum, maximum, the enum codes, the bits), `ardupilot_params.json.gz`
//! the `apm.pdef.xml` of each stable release (unit, enum codes, bits). They hold
//! facts about the firmware and are not made from this code, so a page that offers
//! a value a release does not know, or misses one it has, is a bug of the page.

use std::collections::BTreeMap;
use std::io::Read;

use corvus_core::setup_schemas::fields::Values;
use corvus_core::setup_schemas::{
    ardupilot_battery, ardupilot_motors, ardupilot_mounting, ardupilot_rc, ardupilot_safety, ardupilot_tuning, battery,
    motors, mounting, rc, releases, remote_id_page, safety, tuning,
};
use serde_json::Value;

type Release = BTreeMap<String, Value>;

fn load(name: &str) -> BTreeMap<String, Release> {
    let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut text = String::new();
    flate2::read::GzDecoder::new(raw.as_slice())
        .read_to_string(&mut text)
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

/// Every object of a page that describes one parameter, and every write in it.
fn walk(page: &Value, fields: &mut Vec<Value>, writes: &mut Vec<(String, f64)>) {
    match page {
        Value::Object(m) => {
            if let Some(name) = m.get("param").and_then(Value::as_str) {
                if m.contains_key("kind") {
                    fields.push(page.clone());
                } else if let Some(v) = m.get("value").and_then(Value::as_f64) {
                    writes.push((name.to_string(), v));
                }
            }
            m.values().for_each(|v| walk(v, fields, writes));
        }
        Value::Array(a) => a.iter().for_each(|v| walk(v, fields, writes)),
        _ => {}
    }
}

fn codes(row: &Value, at: usize) -> Vec<i64> {
    row[at]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_f64).map(|v| v as i64).collect())
        .unwrap_or_default()
}

fn field_codes(field: &Value, key: &str) -> Vec<i64> {
    field[key]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|o| o["value"].as_i64().or_else(|| o["bit"].as_i64()))
                .collect()
        })
        .unwrap_or_default()
}

/// `4.6.3` or `1.18` as the pair a page is fitted to.
fn release_of(version: &str) -> Option<(i64, i64)> {
    let mut parts = version.split('.').filter_map(|p| p.parse().ok());
    Some((parts.next()?, parts.next()?))
}

/// The parameters a page offers a choice of codes for on purpose: a stick switch
/// has two hundred functions, a rangefinder thirty drivers, and a held code that
/// is not listed is shown by its number.
fn is_a_selection(name: &str) -> bool {
    (name.starts_with("RC") && name.ends_with("_OPTION"))
        || name.ends_with("_MONITOR")
        || name.ends_with("_ORIENT")
        || name == "AHRS_ORIENTATION"
}

/// The reference describes one board; which timers speak DShot is the board's.
fn is_the_boards(name: &str) -> bool {
    name.starts_with("PWM_") && name.contains("_TIM")
}

fn compare_codes(field: &Value, row: &Value, columns: [(&str, usize); 2]) -> Vec<String> {
    let name = field["param"].as_str().unwrap();
    let mut out = Vec::new();
    for (key, at) in columns {
        let (ours, theirs) = (field_codes(field, key), codes(row, at));
        if ours.is_empty() || theirs.is_empty() || is_the_boards(name) {
            continue;
        }
        let held = field["value"].as_f64().map(|v| v.round() as i64);
        let extra: Vec<_> = ours
            .iter()
            .filter(|v| {
                let is_held = match held {
                    Some(word) if key == "bits" => word >> **v & 1 == 1,
                    other => other == Some(**v),
                };
                !theirs.contains(v) && !is_held
            })
            .collect();
        let missing: Vec<_> = theirs
            .iter()
            .filter(|v| !ours.contains(v) && !is_a_selection(name))
            .collect();
        if !extra.is_empty() || !missing.is_empty() {
            out.push(format!(
                "{name} {key}: not in the firmware {extra:?}, missing {missing:?}"
            ));
        }
    }
    out
}

fn px4_values(release: &Release) -> Values {
    release
        .iter()
        .map(|(n, r)| (n.clone(), r[1].as_f64().unwrap_or(0.0)))
        .collect()
}

fn px4_pages(values: &Values) -> Vec<(&'static str, Value)> {
    let only = |names: Vec<String>| -> Values {
        names
            .into_iter()
            .filter_map(|n| values.get(&n).map(|v| (n, *v)))
            .collect()
    };
    let mut motor_names = motors::param_names();
    motor_names.extend(motors::output_param_names(&only(motors::param_names())));
    vec![
        ("safety", safety::build(&only(safety::param_names()), &[])),
        ("tuning copter", tuning::build(&only(tuning::param_names()), "copter")),
        ("tuning plane", tuning::build(&only(tuning::param_names()), "plane")),
        ("battery", battery::build(&only(battery::param_names()))),
        ("mounting", mounting::build(&only(mounting::param_names()))),
        ("rc", rc::build(&only(rc::param_names(18)), 18)),
        ("motors", motors::build(&only(motor_names))),
        (
            "remote id",
            remote_id_page::px4_build(&only(remote_id_page::px4_param_names())),
        ),
    ]
}

#[test]
fn px4_pages_match_every_release() {
    let mut wrong: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (version, mut release) in load("px4_params.json.gz") {
        if version == "1.16" {
            // Missing from the reference published for v1.16, but in the source
            // of v1.16.0 to v1.16.2, which flies it (`rtl.cpp`).
            let codes = release.get_mut("RTL_TYPE").and_then(|r| r[4].as_array_mut()).unwrap();
            assert!(!codes.contains(&Value::from(4)));
            codes.push(Value::from(4));
        }
        for (page, mut built) in px4_pages(&px4_values(&release)) {
            releases::fit(&mut built, "px4", release_of(&version));
            let (mut fields, mut writes) = (Vec::new(), Vec::new());
            walk(&built, &mut fields, &mut writes);
            let mut note = |text: String| {
                wrong
                    .entry(format!("{page}: {text}"))
                    .or_default()
                    .push(version.clone())
            };
            // PX4 has the Remote ID arming check since v1.15.
            if fields.is_empty() && (page, version.as_str()) != ("remote id", "1.14") {
                note("is empty".into());
            }
            for f in &fields {
                let name = f["param"].as_str().unwrap();
                let Some(row) = release.get(name) else {
                    note(format!("{name} does not exist"));
                    continue;
                };
                compare_codes(f, row, [("options", 4), ("bits", 5)])
                    .into_iter()
                    .for_each(&mut note);
                for (key, at) in [("min", 2), ("max", 3)] {
                    if let (Some(ours), Some(theirs)) = (f[key].as_f64(), row[at].as_f64()) {
                        // A page may be wider than the reference, which PX4
                        // does not enforce; narrower keeps an operator from a
                        // value the firmware allows.
                        if (key == "min" && ours > theirs) || (key == "max" && ours < theirs) {
                            note(format!("{name} {key}: {ours}, the firmware says {theirs}"));
                        }
                    }
                }
            }
            for (name, _) in &writes {
                // `{port}` is the serial port the operator picks.
                if !release.contains_key(&name.replace("{port}", "1")) {
                    note(format!("writes {name}, which does not exist"));
                }
            }
        }
    }
    let report: Vec<String> = wrong.iter().map(|(k, v)| format!("{k}  [{}]", v.join(" "))).collect();
    assert!(report.is_empty(), "\n{}", report.join("\n"));
}

fn ardupilot_pages(values: &Values, vehicle: &str, mav_type: i64) -> Vec<(&'static str, Value)> {
    let only = |names: Vec<String>| -> Values {
        names
            .into_iter()
            .filter_map(|n| values.get(&n).map(|v| (n, *v)))
            .collect()
    };
    vec![
        (
            "safety",
            ardupilot_safety::build(&only(ardupilot_safety::param_names()), &[], vehicle),
        ),
        (
            "tuning",
            ardupilot_tuning::build(&only(ardupilot_tuning::param_names()), vehicle),
        ),
        (
            "battery",
            ardupilot_battery::build(&only(ardupilot_battery::param_names()), vehicle),
        ),
        (
            "mounting",
            ardupilot_mounting::build(&only(ardupilot_mounting::param_names())),
        ),
        (
            "rc",
            ardupilot_rc::build(&only(ardupilot_rc::param_names(16)), 16, mav_type),
        ),
        (
            "motors",
            ardupilot_motors::build(&only(ardupilot_motors::param_names())),
        ),
    ]
}

#[test]
fn ardupilot_pages_match_every_release() {
    let mut wrong: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (version, release) in load("ardupilot_params.json.gz") {
        let vehicle = version.split(' ').next().unwrap();
        let mav_type = match vehicle {
            "copter" => 2,
            "plane" => 1,
            "rover" => 10,
            _ => 12,
        };
        let values: Values = release
            .iter()
            .map(|(n, r)| (n.clone(), codes(r, 1).first().map_or(1.0, |v| *v as f64)))
            .collect();
        for (page, mut built) in ardupilot_pages(&values, vehicle, mav_type) {
            releases::fit(&mut built, vehicle, release_of(version.split(' ').nth(1).unwrap()));
            let (mut fields, mut writes) = (Vec::new(), Vec::new());
            walk(&built, &mut fields, &mut writes);
            let mut note = |text: String| {
                wrong
                    .entry(format!("{page}: {text}"))
                    .or_default()
                    .push(version.clone())
            };
            for f in &fields {
                let name = f["param"].as_str().unwrap();
                let Some(row) = release.get(name) else {
                    note(format!("{name} does not exist"));
                    continue;
                };
                let (ours, theirs) = (f["unit"].as_str().unwrap_or(""), row[0].as_str().unwrap_or(""));
                let same = ours == theirs || (ours, theirs) == ("us", "PWM");
                if !ours.is_empty() && !theirs.is_empty() && !same {
                    note(format!("{name} is shown in {ours}, the firmware says {theirs}"));
                }
                // The reference of ArduSub 4.5 names a handful of the switch
                // functions its source has.
                if version == "sub 4.5.3" && name.ends_with("_OPTION") {
                    continue;
                }
                compare_codes(f, row, [("options", 1), ("bits", 2)])
                    .into_iter()
                    .for_each(&mut note);
            }
            for (name, _) in &writes {
                // `{port}` is the serial port the operator picks.
                if !release.contains_key(&name.replace("{port}", "1")) {
                    note(format!("writes {name}, which does not exist"));
                }
            }
        }
    }
    let report: Vec<String> = wrong.iter().map(|(k, v)| format!("{k}  [{}]", v.join(", "))).collect();
    assert!(report.is_empty(), "\n{}", report.join("\n"));
}

/// Codes whose meaning a page once had wrong, against the source that acts on
/// them: PX4's `failsafe.h` and `geofence.cpp`, ArduPilot's `events.cpp`,
/// `defines.h` and `AP_BattMonitor_Params.h`.
#[test]
fn failsafe_codes_mean_what_the_firmware_does() {
    let px4 = |name: &str| {
        let page = safety::build(&Values::from([(name.to_string(), 0.0)]), &[]);
        labels(page, "px4", name)
    };
    assert_eq!(
        px4("COM_QC_ACT"),
        ["-1 Warning only", "0 Return", "1 Land", "2 Hold"],
        "a quad-chute set to Return has to return"
    );
    assert_eq!(px4("GF_SOURCE"), ["0 Global position", "1 GPS"]);

    let safety_of = |name: &str, vehicle: &str| {
        let page = ardupilot_safety::build(&Values::from([(name.to_string(), 0.0)]), &[], vehicle);
        labels(page, vehicle, name)
    };
    // `defines.h`: 3, 4 and 5 are other actions for the ground station than for the receiver.
    assert_eq!(
        safety_of("FS_THR_ENABLE", "copter")[1..6],
        [
            "1 Always RTL",
            "2 RTL, in Auto too (since 4.0)",
            "3 Always land",
            "4 SmartRTL, or RTL",
            "5 SmartRTL, or land"
        ]
    );
    assert_eq!(
        safety_of("FS_GCS_ENABLE", "copter")[1..6],
        [
            "1 Always RTL",
            "2 RTL, in Auto too (since 4.0)",
            "3 SmartRTL, or RTL",
            "4 SmartRTL, or land",
            "5 Always land"
        ]
    );
    assert_eq!(
        safety_of("FS_GCS_ENABL", "plane"),
        [
            "0 Disabled",
            "1 No heartbeat",
            "2 No heartbeat, or the radio reports a one way link",
            "3 No heartbeat, in Auto only"
        ]
    );
    assert!(safety_of("FS_SHORT_ACTN", "plane").contains(&"3 Disabled".to_string()));
    assert!(safety_of("FS_OPTIONS", "copter").contains(&"5 Release the gripper".to_string()));
    assert_eq!(safety_of("FS_OPTIONS", "rover").len(), 1);
    assert!(safety_of("FS_GCS_ENABLE", "sub").contains(&"2 Disarm".to_string()));
    assert!(safety_of("FS_EKF_ACTION", "rover").contains(&"1 Hold".to_string()));

    let battery_of = |name: &str, vehicle: &str| {
        let values = Values::from([("BATT_MONITOR".to_string(), 4.0), (name.to_string(), 0.0)]);
        labels(ardupilot_battery::build(&values, vehicle), vehicle, name)
    };
    assert_eq!(
        battery_of("BATT_FS_VOLTSRC", "copter"),
        ["0 Raw voltage", "1 Voltage compensated for current draw"]
    );
    assert_eq!(
        battery_of("BATT_FS_LOW_ACT", "sub"),
        ["0 Nothing", "2 Disarm", "3 Surface"]
    );
}

fn labels(mut page: Value, family: &str, name: &str) -> Vec<String> {
    releases::fit(&mut page, family, None);
    let (mut fields, mut writes) = (Vec::new(), Vec::new());
    walk(&page, &mut fields, &mut writes);
    let field = fields.iter().find(|f| f["param"] == name).unwrap();
    let rows = field["options"]
        .as_array()
        .or_else(|| field["bits"].as_array())
        .unwrap();
    rows.iter()
        .map(|o| {
            let code = o["value"].as_i64().or_else(|| o["bit"].as_i64()).unwrap();
            format!("{code} {}", o["label"].as_str().unwrap())
        })
        .collect()
}

/// A number whose unit differs by vehicle, and one that was offered as a choice.
#[test]
fn heights_and_thresholds_are_in_the_vehicles_own_unit() {
    let field = |name: &str, vehicle: &str| {
        let page = ardupilot_safety::build(&Values::from([(name.to_string(), 0.8)]), &[], vehicle);
        let (mut fields, mut writes) = (Vec::new(), Vec::new());
        walk(&page, &mut fields, &mut writes);
        fields.into_iter().find(|f| f["param"] == name).unwrap()
    };
    assert_eq!(field("RTL_CLIMB_MIN", "plane")["unit"], "m");
    assert_eq!(field("RTL_CLIMB_MIN", "copter")["unit"], "cm");
    assert_eq!(field("RTL_SPEED", "rover")["unit"], "m/s");
    assert_eq!(field("RTL_SPEED", "copter")["unit"], "cm/s");
    let threshold = field("FS_EKF_THRESH", "copter");
    assert_eq!(
        (&threshold["kind"], &threshold["value"]),
        (&Value::from("number"), &Value::from(0.8))
    );
}

#[path = "support/px4_rules.rs"]
mod px4_rules;

/// PX4 v1.18 refuses a whole mission for one parameter it does not use
/// (`mavlink_command_params.hpp`). Every item the planner and the fence make
/// leaves those at 0 or NaN, whatever the operator filled in.
#[test]
fn a_mission_leaves_what_px4_does_not_use_unset() {
    use corvus_core::dialect::{dialect_for_stack, Stack};
    use corvus_core::mission::{lower_circles, plan_to_items};
    use corvus_core::protocol::missions::{fence_items, is_positionless_command};

    for aircraft in ["multirotor", "fixedwing", "vtol"] {
        let place = |kind: &str, more: Value| {
            let mut item = serde_json::json!({"type": kind, "lat": 48.1, "lon": 11.5, "alt": 30, "speed": 7});
            item.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            item
        };
        let plan = serde_json::json!({"name": "All", "aircraft": aircraft, "speed": 5, "items": [
            place("takeoff", serde_json::json!({"pitch": 12})),
            place("waypoint", serde_json::json!({"hold": 3, "accept_radius": 4})),
            place("loiter_turns", serde_json::json!({"turns": 2, "radius": 40, "direction": -1})),
            place("loiter_time", serde_json::json!({"seconds": 9, "radius": 40, "direction": -1})),
            place("land", serde_json::json!({"approach_alt": 20})),
            {"type": "rtl"},
        ]});
        let mut items = lower_circles(&plan_to_items(&plan));
        items.extend(fence_items(&[(11.5, 48.1), (11.6, 48.1), (11.6, 48.2)]));
        assert!(items.len() > 20, "{aircraft}: {}", items.len());
        for item in &items {
            let place = |v: f64| {
                if is_positionless_command(item.command) {
                    0.0
                } else {
                    (v * 1e7).round()
                }
            };
            let mut params = [0.0; 7];
            params.iter_mut().zip(&item.params).for_each(|(p, v)| *p = *v);
            (params[4], params[5], params[6]) = (place(item.lat), place(item.lon), item.alt);
            let bad = px4_rules::refused_param(item.command, &params, true, px4_rules::Place::Plain);
            assert_eq!(bad, None, "{aircraft}: command {} {params:?}", item.command);
        }
    }
    // The same table for the commands the dialect words itself.
    for mav_type in [1, 2, 13, 22] {
        let px4 = dialect_for_stack(Stack::Px4);
        let mut plans = vec![px4.autotune_plan(mav_type, true), px4.autotune_plan(mav_type, false)];
        plans.push(px4.motor_test(1, 10.0, 2.0));
        plans.push(px4.motor_stop(1));
        plans.extend(
            ["gyro", "accel", "compass", "level", "airspeed", "esc"]
                .iter()
                .filter_map(|s| px4.calibration(s)),
        );
        for plan in plans.iter().filter(|p| p.ok()) {
            let mut params = [f64::NAN; 7];
            params.iter_mut().zip(&plan.params).for_each(|(p, v)| *p = *v);
            let bad = px4_rules::refused_param(plan.command, &params, false, px4_rules::Place::Plain);
            assert_eq!(bad, None, "command {} {params:?}", plan.command);
        }
    }
    // The climb pitch is a wing's: the upload drops it for a multicopter.
    let px4 = dialect_for_stack(Stack::Px4);
    assert!(!px4.mission_takeoff_takes_pitch(2) && !px4.mission_takeoff_takes_pitch(13));
    assert!(px4.mission_takeoff_takes_pitch(1) && px4.mission_takeoff_takes_pitch(22));
    assert!(dialect_for_stack(Stack::ArduPilot).mission_takeoff_takes_pitch(2));
}
