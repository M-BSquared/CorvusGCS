//! What a parameter's codes mean in the firmware that is running. The schemas
//! describe a page once per stack; a code can still be new in one release, gone
//! in the next, or mean something else on another vehicle (a low battery action
//! of 2 is RTL on a copter, Hold on a rover and Disarm on a submarine). Offered
//! wrongly it is a failsafe that does not do what the page says, so the pages
//! pass through here on their way out.
//!
//! `data/releases.json` is taken from the parameter reference each release was
//! published with: PX4 v1.14 to v1.18, ArduPilot 4.3 to 4.7 by vehicle. Per
//! parameter (`#` stands for an instance number) the rows are `[code, label,
//! first, last]`, the ends indexing `releases`. A row with -1 names a code no
//! release offers any more: it is shown only while the vehicle holds it.
//! `tests/firmware_versions.rs` holds every page to the full references.

use std::sync::LazyLock;

use serde_json::{json, Value};

static DATA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("data/releases.json"))
        .unwrap_or_else(|e| panic!("setup_schemas/data/releases.json: {e}"))
});

/// `BATT2_FS_LOW_ACT` as `BATT#_FS_LOW_ACT`: a number that ends a word.
fn pattern(name: &str) -> String {
    let words: Vec<String> = name
        .split('_')
        .map(|word| {
            let stem = word.trim_end_matches(|c: char| c.is_ascii_digit());
            if stem.is_empty() || stem.len() == word.len() {
                word.to_string()
            } else {
                format!("{stem}#")
            }
        })
        .collect();
    words.join("_")
}

/// The place of `version` among a family's releases: the newest one that is not
/// newer than it, the oldest for something older still, None while unknown.
fn release_index(family: &str, version: Option<(i64, i64)>) -> Option<i64> {
    let version = version?;
    let releases = DATA["releases"][family].as_array()?;
    let known = releases.iter().filter_map(|r| {
        let (major, minor) = r.as_str()?.split_once('.')?;
        Some((major.parse::<i64>().ok()?, minor.parse::<i64>().ok()?))
    });
    let older = known.filter(|r| *r <= version).count() as i64;
    Some((older - 1).max(0))
}

/// The codes of one field in this release: `[(code, label)]`, or None when the
/// schema already has them right.
fn codes(family: &str, key: &str, name: &str, at: Option<i64>, held: Option<i64>) -> Option<Vec<(i64, String)>> {
    let rows = DATA[key][family][pattern(name)].as_array()?;
    let row = |r: &Value| {
        Some((
            r[0].as_i64()?,
            r[1].as_str()?.to_string(),
            r[2].as_i64()?,
            r[3].as_i64()?,
        ))
    };
    let rows: Vec<(i64, String, i64, i64)> = rows.iter().filter_map(row).collect();
    let has = |code: i64, i: i64| {
        rows.iter()
            .any(|(c, _, first, last)| *c == code && *first >= 0 && (*first..=*last).contains(&i))
    };
    let known = rows.iter().filter(|r| r.2 >= 0);
    let (oldest, newest) = known.fold((i64::MAX, -1), |(a, b), r| (a.min(r.2), b.max(r.3)));
    // Without a release to go by, only what every one of them understands: a
    // failsafe action the firmware does not know is no failsafe.
    let everywhere = |code: i64| (oldest..=newest).all(|i| has(code, i));
    let offered = |common: bool| -> Vec<(i64, String)> {
        let mut out: Vec<(i64, String)> = Vec::new();
        for (code, label, first, last) in &rows {
            let current = match at.filter(|_| !common) {
                Some(i) => *first >= 0 && (*first..=*last).contains(&i),
                None => *first >= 0 && everywhere(*code),
            };
            if (current || held == Some(*code)) && !out.iter().any(|(c, _)| c == code) {
                out.push((*code, label.clone()));
            }
        }
        out
    };
    // A release whose reference lists no codes at all says nothing about them.
    let silent = at.is_some_and(|i| !rows.iter().any(|r| has(r.0, i)));
    Some(offered(silent))
}

fn fit_field(field: &mut serde_json::Map<String, Value>, family: &str, at: Option<i64>) {
    let Some(name) = field.get("param").and_then(Value::as_str).map(str::to_string) else {
        return;
    };
    let value = field.get("value").and_then(Value::as_f64).map(|v| v.round() as i64);
    if field.contains_key("options") {
        if let Some(rows) = codes(family, "options", &name, at, value) {
            let mut out: Vec<Value> = rows.iter().map(|(v, l)| json!({"value": v, "label": l})).collect();
            // Never a field that shows another value than the vehicle's.
            if let Some(held) = value.filter(|h| !rows.iter().any(|(c, _)| c == h)) {
                out.push(json!({"value": held, "label": format!("Unknown ({held})")}));
            }
            field.insert("options".into(), Value::Array(out));
        }
    }
    if field.contains_key("bits") {
        if let Some(rows) = codes(family, "bits", &name, at, None) {
            let out = rows.iter().map(|(b, l)| json!({"bit": b, "label": l})).collect();
            field.insert("bits".into(), Value::Array(out));
        }
        show_held_bits(field, value.unwrap_or(0));
    }
}

/// Names the bits the vehicle has set that the page does not list, so a word is
/// never shown as less than it is.
fn show_held_bits(field: &mut serde_json::Map<String, Value>, word: i64) {
    let Some(bits) = field.get_mut("bits").and_then(Value::as_array_mut) else {
        return;
    };
    // A negative word is a value of its own ("everything"), not thirty bits.
    for bit in (0..32).filter(|b| word > 0 && word >> b & 1 == 1) {
        if !bits.iter().any(|b| b["bit"].as_i64() == Some(bit)) {
            bits.push(json!({"bit": bit, "label": format!("Unknown ({bit})")}));
        }
    }
}

/// Puts every field of a built page right for the firmware that is running.
/// `family` is `px4` or the ArduPilot vehicle; `version` its major and minor
/// release, None before the vehicle named it: then only what all of them know is
/// offered, and the meaning is still the family's own.
pub fn fit(page: &mut Value, family: &str, version: Option<(i64, i64)>) {
    // What the schemas build for a vehicle nobody listed.
    let family = if DATA["releases"].get(family).is_some() {
        family
    } else {
        "copter"
    };
    walk(page, family, release_index(family, version));
}

fn walk(node: &mut Value, family: &str, at: Option<i64>) {
    match node {
        Value::Object(m) => {
            if m.contains_key("kind") {
                fit_field(m, family, at);
            }
            m.values_mut().for_each(|v| walk(v, family, at));
        }
        Value::Array(a) => a.iter_mut().for_each(|v| walk(v, family, at)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(family: &str, name: &str, value: i64, version: Option<(i64, i64)>) -> Vec<(i64, String)> {
        let mut page = json!({"fields": [{"param": name, "kind": "enum", "value": value, "options": []}]});
        fit(&mut page, family, version);
        page["fields"][0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| (o["value"].as_i64().unwrap(), o["label"].as_str().unwrap().to_string()))
            .collect()
    }

    fn numbers(rows: &[(i64, String)]) -> Vec<i64> {
        rows.iter().map(|r| r.0).collect()
    }

    #[test]
    fn a_name_loses_its_instance_number_only() {
        assert_eq!(pattern("BATT2_FS_LOW_ACT"), "BATT#_FS_LOW_ACT");
        assert_eq!(pattern("RC10_OPTION"), "RC#_OPTION");
        assert_eq!(pattern("COM_FLTMODE3"), "COM_FLTMODE#");
        assert_eq!(pattern("COM_LOW_BAT_ACT"), "COM_LOW_BAT_ACT");
        assert_eq!(pattern("EK3_SRC1_POSZ"), "EK#_SRC#_POSZ");
    }

    #[test]
    fn the_release_decides_what_is_offered() {
        let act = |v| numbers(&offered("px4", "COM_LOW_BAT_ACT", 3, v));
        for old in [(1, 14), (1, 15), (1, 16), (1, 17)] {
            assert_eq!(act(Some(old)), [0, 2, 3], "{old:?}");
        }
        assert_eq!(act(Some((1, 18))), [0, 2, 3, 5]);
        assert_eq!(
            act(Some((1, 19))),
            [0, 2, 3, 5],
            "a newer one is read as the newest known"
        );
        assert_eq!(act(Some((1, 12))), [0, 2, 3], "an older one as the oldest");
        assert_eq!(act(None), [0, 2, 3], "an unnamed one gets what all of them know");
    }

    #[test]
    fn a_held_code_is_never_hidden() {
        let deprecated = offered("px4", "COM_LOW_BAT_ACT", 1, Some((1, 18)));
        assert!(deprecated.contains(&(1, "Return, even at emergency (deprecated)".into())));
        let strange = offered("px4", "COM_LOW_BAT_ACT", 42, Some((1, 16)));
        assert_eq!(strange.last().unwrap(), &(42, "Unknown (42)".to_string()));
    }

    #[test]
    fn a_held_bit_is_never_hidden() {
        let mut page = json!({"param": "FS_OPTIONS", "kind": "bitmask", "value": 65.0, "bits": []});
        fit(&mut page, "rover", Some((4, 6)));
        let bits: Vec<i64> = page["bits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["bit"].as_i64().unwrap())
            .collect();
        assert_eq!(bits, [0, 6]);
        assert_eq!(page["bits"][1]["label"], "Unknown (6)");
    }

    #[test]
    fn a_vehicle_gets_its_own_meaning() {
        let label = |family: &str| {
            let rows = offered(family, "BATT_FS_LOW_ACT", 0, None);
            rows.into_iter().find(|r| r.0 == 2).unwrap().1
        };
        assert_eq!(label("copter"), "RTL");
        assert_eq!(label("plane"), "Land");
        assert_eq!(label("rover"), "Hold");
        assert_eq!(label("sub"), "Disarm");
        assert_eq!(label("other"), "RTL");
    }
}
