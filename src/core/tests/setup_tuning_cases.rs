//! The tuning schemas (PX4 and ArduPilot) build what `tuning_config.py` and
//! `ardupilot_tuning.py` build for the same parameter values
//! (`python/tools/dump_setup_schema_cases.py tuning`). The PX4 cases carry no
//! vehicle of their own, so the harness derives it: a parameter set without a
//! multicopter rate gain is a plane, everything else a multicopter.

mod setup_common;

use corvus_core::setup_schemas::fields::Values;
use corvus_core::setup_schemas::{ardupilot_tuning as ap, tuning as px4};
use setup_common::*;

/// The multicopter rate gains, the parameters that mark a case as a
/// multicopter rather than a fixed wing (`MC_RATE_SECTIONS`).
const MC_RATE_PARAMS: [&str; 18] = [
    "MC_ROLLRATE_P",
    "MC_ROLLRATE_I",
    "MC_ROLLRATE_D",
    "MC_ROLLRATE_FF",
    "MC_ROLLRATE_K",
    "MC_RR_INT_LIM",
    "MC_PITCHRATE_P",
    "MC_PITCHRATE_I",
    "MC_PITCHRATE_D",
    "MC_PITCHRATE_FF",
    "MC_PITCHRATE_K",
    "MC_PR_INT_LIM",
    "MC_YAWRATE_P",
    "MC_YAWRATE_I",
    "MC_YAWRATE_D",
    "MC_YAWRATE_FF",
    "MC_YAWRATE_K",
    "MC_YR_INT_LIM",
];

/// The vehicle class a PX4 case stands for.
fn vehicle_of(values: &Values) -> &'static str {
    if MC_RATE_PARAMS.iter().any(|p| values.contains_key(*p)) {
        "copter"
    } else {
        "plane"
    }
}

#[test]
fn px4_pages_equal_the_python_pages() {
    let c = &cases("setup_tuning_cases.json")["px4"];
    assert_eq!(px4::param_names(), strings(&c["names"]));
    for (i, row) in c["cases"].as_array().unwrap().iter().enumerate() {
        let values = values_of(&row[0]);
        assert_page(
            &px4::build(&values, vehicle_of(&values)),
            &row[1],
            &format!("px4 case {i}: {}", row[0]),
        );
    }
}

#[test]
fn ardupilot_pages_equal_the_python_pages() {
    let c = &cases("setup_tuning_cases.json")["ardupilot"];
    assert_eq!(before_4_7(ap::param_names()), strings(&c["names"]));
    for (i, row) in c["cases"].as_array().unwrap().iter().enumerate() {
        let got = ap::build(&values_of(&row[0]), row[1].as_str().unwrap_or("copter"));
        assert_page(&got, &row[2], &format!("ardupilot case {i} ({}): {}", row[1], row[0]));
    }
}
