//! The setup page schemas of the Vehicle area: for every page (safety,
//! battery, mounting, motors, radio control, tuning, first setup) one schema
//! per flight stack with the same output shape, so the interface cannot tell
//! which stack built a page. The Python originals are `python/corvus/*_config.py`
//! and `ardupilot_*.py`; the tests hold each schema to the JSON the Python
//! builds for the same parameter values.

pub mod ardupilot_battery;
pub mod ardupilot_motors;
pub mod ardupilot_mounting;
pub mod ardupilot_rc;
pub mod ardupilot_safety;
pub mod ardupilot_tuning;
pub mod battery;
mod control_routes;
pub mod fields;
pub mod first_setup;
mod first_setup_routes;
mod metadata_fetch;
pub mod motors;
pub mod mounting;
pub mod param_metadata;
mod params_routes;
pub mod rc;
pub mod releases;
pub mod remote_id_page;
mod remote_id_routes;
mod routes;
pub mod safety;
mod tables;

pub use metadata_fetch::MetadataFetch;
pub use routes::SetupSchemasModule;
pub mod tuning;
