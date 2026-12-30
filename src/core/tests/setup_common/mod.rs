//! Helpers shared by the setup schema tests: fixtures dumped from the Python
//! (`python/tools/dump_setup_schema_cases.py`) and their inputs.
#![allow(dead_code)]

use corvus_core::setup_schemas::fields::Values;
use serde_json::{json, Value};

pub fn cases(name: &str) -> Value {
    let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&text).unwrap()
}

pub fn values_of(v: &Value) -> Values {
    v.as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_f64().unwrap()))
        .collect()
}

pub fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect()
}

/// The path and the two values where `a` and `b` first differ.
pub fn first_diff(a: &Value, b: &Value, path: &str) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, v) in x {
                match y.get(k) {
                    None => return Some(format!("{path}/{k}: only here: {v}")),
                    Some(w) => {
                        if let Some(d) = first_diff(v, w, &format!("{path}/{k}")) {
                            return Some(d);
                        }
                    }
                }
            }
            y.keys()
                .find(|k| !x.contains_key(*k))
                .map(|k| format!("{path}/{k}: only in Python: {}", y[k]))
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (v, w)) in x.iter().zip(y.iter()).enumerate() {
                if let Some(d) = first_diff(v, w, &format!("{path}[{i}]")) {
                    return Some(d);
                }
            }
            (x.len() != y.len()).then(|| format!("{path}: {} items here, {} in Python", x.len(), y.len()))
        }
        _ => (a != b).then(|| format!("{path}: {a} here, {b} in Python")),
    }
}

/// Fails with the first difference between a built page and the Python one.
pub fn assert_page(got: &Value, want: &Value, what: &str) {
    if let Some(d) = first_diff(got, want, "") {
        panic!("{what}\n  {d}");
    }
}

/// A frozen page with the answers the Python had wrong put right. Each entry
/// contradicts the firmware's own source and is held to the official parameter
/// references by `firmware_versions.rs`; the fixture itself stays as it was.
///
/// - `COM_QC_ACT` started at 0, one off: PX4 counts from -1, so Return landed.
/// - `GF_SOURCE` had its two sources the wrong way round.
/// - `FS_OPTIONS` named bits ArduCopter does not have.
/// - `FS_SHORT_ACTN` 3 is Disabled, not a return.
/// - `BATTx_FS_VOLTSRC` started with a Disabled that does not exist.
/// - `FS_EKF_THRESH` is a variance of 0.6 to 1.0 and was a picker of 0 to 3.
/// - `RTL_CLIMB_MIN` is in metres on a plane, `RTL_SPEED` in m/s on a rover.
/// - `RCx_OPTION` 17 is Autotune, and 41 has done nothing since 4.2.
pub fn corrected(page: &Value, vehicle: &str) -> Value {
    let mut page = page.clone();
    correct(&mut page, vehicle);
    page
}

fn correct(node: &mut Value, vehicle: &str) {
    if let Value::Array(a) = node {
        a.iter_mut().for_each(|v| correct(v, vehicle));
    }
    let Value::Object(m) = node else { return };
    m.values_mut().for_each(|v| correct(v, vehicle));
    let (Some(name), true) = (m.get("param").and_then(Value::as_str), m.contains_key("kind")) else {
        return;
    };
    let name = name.to_string();
    let choice = |rows: &[(i64, &str)]| -> Value {
        let mut out: Vec<Value> = rows.iter().map(|(v, l)| json!({"value": v, "label": l})).collect();
        let held = m["value"].as_f64().unwrap().round_ties_even() as i64;
        if !rows.iter().any(|r| r.0 == held) {
            out.push(json!({"value": held, "label": format!("Unknown ({held})")}));
        }
        Value::Array(out)
    };
    if name == "COM_QC_ACT" {
        m["options"] = choice(&[(-1, "Warning only"), (0, "Return"), (1, "Land"), (2, "Hold")]);
    } else if name == "GF_SOURCE" {
        m["options"] = choice(&[(0, "Global position"), (1, "GPS")]);
    } else if name == "FS_SHORT_ACTN" {
        m["options"] = choice(&[
            (0, "Circle, unless in Auto, Guided or Loiter"),
            (1, "Circle"),
            (2, "Glide in FBWA without throttle"),
            (3, "Disabled"),
            (4, "Fly on in FBWB"),
        ]);
    } else if name.ends_with("_FS_VOLTSRC") {
        m["options"] = choice(&[(0, "Raw voltage"), (1, "Voltage compensated for current draw")]);
    } else if name == "FS_OPTIONS" {
        let bits = [
            "Continue the mission if RC is lost",
            "Continue the mission if the GCS link is lost",
            "Continue in Guided if RC is lost",
            "Continue a landing on any failsafe",
            "Continue in pilot controlled modes if the GCS link is lost",
            "Release the gripper",
        ];
        m["bits"] = bits
            .iter()
            .enumerate()
            .map(|(i, l)| json!({"bit": i, "label": l}))
            .collect();
    } else if name == "FS_EKF_THRESH" {
        m.remove("options");
        m.insert("kind".into(), json!("number"));
        m.insert("step".into(), json!(0.1));
        m.insert("min".into(), json!(0));
        m.insert("max".into(), json!(1));
        m.insert("hint".into(), json!("0.6 is strict, 0.8 the default, 1.0 relaxed."));
    } else if name == "RTL_CLIMB_MIN" && vehicle == "plane" {
        m.insert("unit".into(), json!("m"));
        m.insert("step".into(), json!(1));
    } else if name == "RTL_SPEED" && vehicle == "rover" {
        m.insert("unit".into(), json!("m/s"));
        m.insert("step".into(), json!(1));
    } else if name.starts_with("RC") && name.ends_with("_OPTION") {
        for option in m["options"].as_array_mut().unwrap() {
            let label = match option["value"].as_i64() {
                Some(17) => "Autotune",
                Some(29) => "Landing gear",
                Some(41) => "Arm / disarm (does nothing since 4.2)",
                Some(153) => "Arm / disarm",
                _ => continue,
            };
            option["label"] = json!(label);
        }
    }
}

/// `names` without the parameters ArduPilot 4.7 introduced. The frozen lists
/// know 4.3 to 4.6; 4.7 renamed what it moved from centimetres to metres.
pub fn before_4_7(names: Vec<String>) -> Vec<String> {
    const NEW: [&str; 34] = [
        "ATC_ACC_R_MAX",
        "ATC_ACC_P_MAX",
        "ATC_ACC_Y_MAX",
        "PSC_NE_VEL_P",
        "PSC_NE_VEL_I",
        "PSC_NE_VEL_D",
        "PSC_NE_VEL_IMAX",
        "PSC_NE_VEL_FLTE",
        "PSC_NE_VEL_FLTD",
        "PSC_D_VEL_P",
        "PSC_D_VEL_I",
        "PSC_D_VEL_D",
        "PSC_D_VEL_IMAX",
        "PSC_D_ACC_P",
        "PSC_D_ACC_I",
        "PSC_D_ACC_D",
        "PSC_D_ACC_IMAX",
        "PSC_D_ACC_FLTT",
        "PSC_D_ACC_FLTE",
        "PSC_D_ACC_FLTD",
        "PSC_NE_POS_P",
        "PSC_D_POS_P",
        "PSC_NE_JERK",
        "PSC_D_JERK",
        "WP_SPD",
        "WP_ACC",
        "WP_RADIUS_M",
        "RTL_ALT_M",
        "RTL_ALT_FINAL_M",
        "RTL_CLIMB_MIN_M",
        "RTL_SPEED_MS",
        "LAND_SPD_MS",
        "LAND_ALT_LOW_M",
        "ARMING_SKIPCHK",
    ];
    names.into_iter().filter(|n| !NEW.contains(&n.as_str())).collect()
}
