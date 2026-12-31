//! The tools about the station itself: its settings, the links and what they are
//! passed on to, the cameras, and the offline maps.
//!
//! What can be read and changed is [`SETTINGS`] and nothing else of the config, so
//! a password, a key, a folder, a saved connection or an MCP permission cannot be
//! named here, and a value is checked before it is written: the config drops what
//! it does not know without a word.

use serde_json::{json, Value};

use super::engine::{num, obj, req_str, McpService, ToolError};
use super::geo::{self, Place};
use super::more::{err, place, place_schema, round, Craft, ToolResult};
use super::tools::{fmt, get, pick, tool, Run, Tool};
use crate::battery::{CHEMISTRIES, MAX_CELLS, MAX_RESISTANCE_MOHM};
use crate::json::Map;
use crate::mapdata::tile_downloader::{tile_count, MAX_TILES_PER_JOB};
use crate::peripherals::video::model::split_credentials;

/// The names of the tools here, in the order a client lists them.
pub const NAMES: [&str; 11] = [
    "list_settings",
    "change_setting",
    "list_connections",
    "connect_vehicle",
    "disconnect_vehicle",
    "select_vehicle",
    "set_forwarding",
    "edit_camera",
    "list_offline_maps",
    "download_offline_map",
    "edit_offline_map",
];

const RADIUS_MAX_M: f64 = 50_000.0;
const ZOOM_MIN: i64 = 8;
const ZOOM_MAX: i64 = 17;

// ------------------------------------------------------------- settings

#[derive(Clone, Copy)]
enum Kind {
    Switch(bool),
    Choice(&'static [&'static str], &'static str),
    /// One of these numbers.
    Step(&'static [f64], f64),
    /// One of these numbers, which the config keeps as text.
    TextStep(&'static [f64], f64),
    Range(f64, f64, f64),
    Whole(i64, i64, i64),
    Chemistry,
    Language,
    Layer,
    Terrain,
}

struct Setting {
    /// Where it is in the config: `block.key`, or `ui.units.quantity`.
    key: &'static str,
    label: &'static str,
    kind: Kind,
}

const fn set(key: &'static str, label: &'static str, kind: Kind) -> Setting {
    Setting { key, label, kind }
}

const ON: Kind = Kind::Switch(true);
const OFF: Kind = Kind::Switch(false);

const SETTINGS: [Setting; 62] = [
    set("language", "Interface language", Kind::Language),
    set(
        "theme.name",
        "Theme",
        Kind::Choice(&["light", "light-orange", "green", "blue", "pink", "orange"], "light"),
    ),
    set(
        "ui.scale",
        "Interface size, 1 is 100 percent",
        Kind::Step(&[0.8, 0.9, 1.0, 1.1, 1.25, 1.5], 1.0),
    ),
    set(
        "ui.units.length",
        "Unit of altitudes and lengths",
        Kind::Choice(&["m", "ft"], "m"),
    ),
    set(
        "ui.units.distance",
        "Unit of distances",
        Kind::Choice(&["km", "mi", "nmi"], "km"),
    ),
    set(
        "ui.units.speed",
        "Unit of speeds",
        Kind::Choice(&["ms", "kmh", "mph", "kn"], "ms"),
    ),
    set(
        "ui.units.temperature",
        "Unit of temperatures",
        Kind::Choice(&["c", "f"], "c"),
    ),
    set("ui.mission_page", "Mission planner in the left rail", OFF),
    set("ui.betaflight_always", "Always show Betaflight", OFF),
    set("ui.console_tab", "MAVLink console tab", ON),
    set("ui.ssh_tab", "SSH tab", ON),
    set("ui.notification_marks", "Severity marks on notifications", OFF),
    set("ui.topbar_show_altitude", "Altitude in the top bar", ON),
    set("ui.topbar_show_groundspeed", "Groundspeed in the top bar", ON),
    set("ui.topbar_show_vspeed", "Climb rate in the top bar", ON),
    set("ui.topbar_show_rangefinder", "Distance sensor in the top bar", OFF),
    set(
        "ui.topbar_altitude",
        "Altitude shown in the top bar: above sea level or above home",
        Kind::Choice(&["amsl", "relative"], "amsl"),
    ),
    set("ui.flight_bar_shrink", "Flight bar shrinks with the window", OFF),
    set("ui.takeoff_land_split", "Separate Takeoff and Land buttons", OFF),
    set("ui.flight_hud", "Flight HUD", ON),
    set("ui.hud_square", "Square HUD corners", OFF),
    set("ui.compass_nose_up", "Compass locked nose up", OFF),
    set(
        "ui.windows_in_app",
        "Cameras and terminals open inside the Corvus window",
        OFF,
    ),
    set("ui.solid_terminals", "Solid terminals", OFF),
    set("ui.measure_tool", "Distance tool on the map", ON),
    set("ui.regions_button", "Downloaded areas button on the map", OFF),
    set(
        "ui.speed_button",
        "Button on the map that colours the last flight by speed",
        OFF,
    ),
    set("ui.onboard_button", "Onboard view button on the map", ON),
    set("ui.track_earlier_flights", "Earlier flights in their own colour", ON),
    set("ui.track_rainbow", "Rainbow colours for earlier flights", OFF),
    set("ui.track_clear_on_restart", "Clear the track on restart", OFF),
    set("ui.track_in_air", "Track in the air in 3D", ON),
    set("ui.track_speed_colors", "Last flight coloured by speed", ON),
    set(
        "ui.track_width",
        "Width of the track",
        Kind::Choice(&["thin", "normal", "wide"], "normal"),
    ),
    set("map.base_layer", "Map layer", Kind::Layer),
    set("map.terrain_source", "Elevation model of the 3D map", Kind::Terrain),
    set(
        "map.three_d_detail",
        "Detail of the 3D map",
        Kind::Choice(&["simple", "full"], "simple"),
    ),
    set(
        "map.three_d_trees",
        "Trees in the 3D map",
        Kind::Choice(&["on", "off"], "off"),
    ),
    set(
        "map.fly_sight",
        "How far the 3D view sees while flying, metres",
        Kind::TextStep(&[1000.0, 2000.0, 3000.0, 5000.0, 8000.0], 3000.0),
    ),
    set(
        "map.fly_warning_on",
        "Obstacle warning in the 3D view",
        Kind::Choice(&["on", "off"], "off"),
    ),
    set(
        "map.fly_warning",
        "Obstacle warning distance in the 3D view, metres",
        Kind::TextStep(&[5.0, 10.0, 15.0, 20.0, 30.0, 50.0, 100.0], 10.0),
    ),
    set("controls.virtual_joystick", "Virtual joystick", OFF),
    set("controls.gamepad", "USB gamepad", OFF),
    set("controls.arrow_keys", "Fly with the arrow keys", OFF),
    set("controls.wasd_keys", "Fly with the WASD keys", OFF),
    set(
        "controls.key_gain",
        "Strength of the keys, 1 is full travel",
        Kind::Step(&[0.25, 0.5, 0.75, 1.0], 0.5),
    ),
    set("autoconnect.enabled", "Connect to a vehicle by itself", ON),
    set("autoconnect.usb", "Connect by itself over USB", ON),
    set("autoconnect.sik", "Connect by itself over a telemetry radio", ON),
    set(
        "autoconnect.udp_fallback",
        "Listen on UDP when nothing is plugged in",
        ON,
    ),
    set("battery.estimate", "Estimate the charge from the voltage", OFF),
    set("battery.chemistry", "Battery chemistry", Kind::Chemistry),
    set(
        "battery.cells",
        "Battery cells in series, 0 works it out",
        Kind::Whole(0, MAX_CELLS, 0),
    ),
    set(
        "battery.full_cell",
        "Full cell, volts, 0 takes the chemistry's",
        Kind::Range(0.0, 5.0, 0.0),
    ),
    set(
        "battery.empty_cell",
        "Empty cell, volts, 0 takes the chemistry's",
        Kind::Range(0.0, 5.0, 0.0),
    ),
    set(
        "battery.resistance",
        "Internal resistance per cell, milliohms, 0 works it out",
        Kind::Range(0.0, MAX_RESISTANCE_MOHM, 0.0),
    ),
    set(
        "battery.capacity_mah",
        "Battery capacity, mAh, 0 is unknown",
        Kind::Range(0.0, 1e6, 0.0),
    ),
    set("updates.check", "Look for a new version of Corvus", ON),
    set("updates.plugins", "Look for new versions of the plugins", ON),
    set(
        "parameters.cache_defaults",
        "Keep downloaded parameter descriptions",
        OFF,
    ),
    set(
        "review.sensitivity",
        "How strict Flight Review is",
        Kind::Choice(&["relaxed", "normal", "strict"], "normal"),
    ),
    set("review.pdf_version", "Corvus version in the PDF of a review", ON),
];

fn numbers(list: &[f64]) -> Vec<Value> {
    list.iter().map(|n| json!(n)).collect()
}

/// The ids of a list in the answer of `path`.
fn ids(svc: &McpService, path: &str, list: &str, id: &str) -> Result<Vec<Value>, ToolError> {
    let all = svc.api("GET", path, None, None)?;
    Ok(all[list]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| e[id].clone())
        .collect())
}

impl Setting {
    /// What it may be, when that is a list.
    fn allowed(&self, svc: &McpService) -> Result<Option<Vec<Value>>, ToolError> {
        Ok(match self.kind {
            Kind::Choice(list, _) => Some(list.iter().map(|c| json!(c)).collect()),
            Kind::Step(list, _) | Kind::TextStep(list, _) => Some(numbers(list)),
            Kind::Chemistry => Some(CHEMISTRIES.iter().map(|c| json!(c.key)).collect()),
            Kind::Language => Some(ids(svc, "/api/languages", "languages", "code")?),
            Kind::Layer => Some(ids(svc, "/api/tiles/sources", "sources", "id")?),
            Kind::Terrain => Some(ids(svc, "/api/tiles/sources", "terrain", "id")?),
            Kind::Switch(_) | Kind::Range(..) | Kind::Whole(..) => None,
        })
    }

    fn default(&self) -> Value {
        match self.kind {
            Kind::Switch(on) => json!(on),
            Kind::Choice(_, d) => json!(d),
            Kind::Step(_, d) | Kind::TextStep(_, d) | Kind::Range(_, _, d) => json!(d),
            Kind::Whole(_, _, d) => json!(d),
            Kind::Chemistry => json!(crate::battery::DEFAULT_CHEMISTRY),
            Kind::Language => json!(crate::languages::DEFAULT_CODE),
            Kind::Layer | Kind::Terrain => Value::Null,
        }
    }

    fn stored(&self, config: &Value) -> Value {
        let at = format!("/{}", self.key.replace('.', "/"));
        let raw = config.pointer(&at).cloned().unwrap_or(Value::Null);
        match self.kind {
            Kind::TextStep(..) => raw
                .as_str()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .map_or(Value::Null, |n| json!(n)),
            _ => raw,
        }
    }

    /// The value in force: what is stored, else what it is without that.
    fn now(&self, config: &Value) -> Value {
        match self.stored(config) {
            Value::Null => self.default(),
            v => v,
        }
    }

    /// `v` as this setting takes it, or why it does not.
    fn check(&self, svc: &McpService, v: &Value) -> ToolResult {
        let as_text = v.as_str().map(str::trim);
        let number = v.as_f64().or_else(|| as_text.and_then(|s| s.parse().ok()));
        let number = number.filter(|n: &f64| n.is_finite());
        let refuse = |what: String| err(format!("{} is {what}, not {}.", self.key, fmt(Some(v))));
        match self.kind {
            Kind::Switch(_) => match (v, as_text) {
                (Value::Bool(b), _) => Ok(json!(b)),
                (_, Some("true" | "on")) => Ok(json!(true)),
                (_, Some("false" | "off")) => Ok(json!(false)),
                _ => Err(refuse("true or false".into())),
            },
            Kind::Range(lo, hi, _) => match number.filter(|n| (lo..=hi).contains(n)) {
                Some(n) => Ok(json!(n)),
                None => Err(refuse(format!("a number from {lo} to {hi}"))),
            },
            Kind::Whole(lo, hi, _) => {
                let whole = number.filter(|n| n.fract() == 0.0 && (lo as f64..=hi as f64).contains(n));
                match whole {
                    Some(n) => Ok(json!(n as i64)),
                    None => Err(refuse(format!("a whole number from {lo} to {hi}"))),
                }
            }
            _ => {
                let list = self.allowed(svc)?.unwrap_or_default();
                let same = |a: &Value| match a.as_f64() {
                    Some(n) => number.is_some_and(|m| (n - m).abs() < 1e-9),
                    None => a
                        .as_str()
                        .is_some_and(|a| as_text.is_some_and(|t| a.eq_ignore_ascii_case(t))),
                };
                match list.iter().find(|a| same(a)) {
                    Some(a) => Ok(a.clone()),
                    None => {
                        let names: Vec<String> = list.iter().map(|a| fmt(Some(a))).collect();
                        Err(refuse(format!("one of {}", names.join(", "))))
                    }
                }
            }
        }
    }

    /// The part of the config that has it at `v`.
    fn patch(&self, svc: &McpService, config: &Value, v: &Value) -> ToolResult {
        let v = match self.kind {
            Kind::TextStep(..) => json!(fmt(Some(v))),
            _ => v.clone(),
        };
        let parts: Vec<&str> = self.key.split('.').collect();
        let mut out = match parts.as_slice() {
            // The units are replaced as a whole.
            ["ui", "units", quantity] => {
                let mut units = config
                    .pointer("/ui/units")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                units.insert((*quantity).to_string(), v.clone());
                json!({"ui": {"units": units}})
            }
            [block, key] => json!({*block: {*key: v}}),
            _ => json!({self.key: v}),
        };
        if matches!(self.kind, Kind::Layer) {
            let all = svc.api("GET", "/api/tiles/sources", None, None)?;
            let source = all["sources"]
                .as_array()
                .and_then(|l| l.iter().find(|s| s["id"] == v).cloned());
            if let Some(s) = source {
                out["map"]["provider"] = s["provider"].clone();
            }
        }
        Ok(out)
    }
}

fn config(svc: &McpService) -> ToolResult {
    Ok(svc.api("GET", "/api/config", None, None)?["config"].take())
}

fn plain(v: &Value) -> String {
    match v {
        Value::Bool(true) => "on".into(),
        Value::Bool(false) => "off".into(),
        Value::Null => "the default".into(),
        other => fmt(Some(other)),
    }
}

fn setting(args: &Map) -> Result<&'static Setting, ToolError> {
    let name = req_str(args, "name")?;
    SETTINGS
        .iter()
        .find(|s| s.key == name)
        .ok_or_else(|| err(format!("There is no setting {name} here. list_settings names them.")))
}

fn list_settings(svc: &McpService, args: &Map) -> ToolResult {
    let config = config(svc)?;
    let text = args.get("text").and_then(Value::as_str).unwrap_or("").to_lowercase();
    let mut rows = Vec::new();
    for s in &SETTINGS {
        let hay = format!("{} {}", s.key, s.label).to_lowercase();
        if !text.split_whitespace().all(|w| hay.contains(w)) {
            continue;
        }
        let mut row = obj(json!({"name": s.key, "what": s.label, "value": s.now(&config)}));
        match s.kind {
            Kind::Range(lo, hi, _) => {
                row.insert("from_to".into(), json!([lo, hi]));
            }
            Kind::Whole(lo, hi, _) => {
                row.insert("from_to".into(), json!([lo, hi]));
            }
            _ => {
                if let Some(list) = s.allowed(svc)? {
                    row.insert("one_of".into(), json!(list));
                }
            }
        }
        rows.push(Value::Object(row));
    }
    Ok(json!({"settings": rows}))
}

fn change_setting(svc: &McpService, args: &Map) -> ToolResult {
    let s = setting(args)?;
    let v = s.check(svc, &get(args, "value"))?;
    let before = config(svc)?;
    let patch = s.patch(svc, &before, &v)?;
    svc.api("POST", "/api/config", Some(obj(patch)), None)?;
    let after = s.stored(&config(svc)?);
    let kept = after == v || matches!((after.as_f64(), v.as_f64()), (Some(a), Some(b)) if (a - b).abs() < 1e-6);
    svc.emit(json!({"type": "settings"}));
    if !kept {
        return Err(err(format!("Corvus did not take {} for {}.", plain(&v), s.key)));
    }
    Ok(json!({"name": s.key, "from": s.now(&before), "to": v}))
}

// ---------------------------------------------------------- connections

/// An address without a name and password in it.
fn bare(address: &str) -> String {
    let (scheme, rest) = address.split_once("://").map_or(("", address), |(s, r)| (s, r));
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let host = rest[..end].rfind('@').map_or(rest, |i| &rest[i + 1..]);
    let host = host.split('?').next().unwrap_or(host);
    if scheme.is_empty() {
        host.to_string()
    } else {
        format!("{scheme}://{host}")
    }
}

fn rows(from: &Value, keys: &[&str]) -> Vec<Value> {
    let list = from.as_array().into_iter().flatten().filter_map(Value::as_object);
    list.map(|o| Value::Object(pick(o, keys))).collect()
}

/// An area this station does not have (a core without cameras) is left out.
fn ask(svc: &McpService, path: &str) -> Value {
    svc.api("GET", path, None, None).unwrap_or(Value::Null)
}

fn list_connections(svc: &McpService, _args: &Map) -> ToolResult {
    let fleet = svc.api("GET", "/api/fleet", None, None)?;
    let mut links = rows(
        &fleet["links"],
        &["id", "label", "connection", "status", "error", "vehicles"],
    );
    for l in &mut links {
        l["connection"] = json!(bare(l["connection"].as_str().unwrap_or("")));
        l["active"] = json!(l["id"] == fleet["active_link"]);
    }
    let vehicles = rows(
        &fleet["vehicles"],
        &["id", "name", "color", "link", "sysid", "active", "status"],
    );
    let forwarding = ask(svc, "/api/forwarding");
    let forwarding = forwarding.as_object().map(|f| {
        pick(
            f,
            &[
                "enabled",
                "running",
                "host",
                "port",
                "listen_host",
                "listen_port",
                "allow_commands",
                "endpoints",
                "tcp_listen_host",
                "tcp_listen_port",
                "error",
            ],
        )
    });
    Ok(json!({
        "links": links,
        "vehicles": vehicles,
        "serial_ports": rows(&ask(svc, "/api/mavlink/serial-ports")["ports"], &["device", "description"]),
        "forwarding": forwarding,
        "cameras": rows(&ask(svc, "/api/video/status")["streams"], &["id", "name", "address", "kind", "transport", "state", "message"]),
        "ssh_connections": rows(&ask(svc, "/api/ssh/connections")["connections"], &["name"]),
    }))
}

fn connect(svc: &McpService, args: &Map) -> ToolResult {
    let body = obj(json!({"connection": req_str(args, "connection")?}));
    if get(args, "replace") == json!(true) {
        svc.api("POST", "/api/mavlink/connect", Some(body), None)?;
    } else {
        svc.api("POST", "/api/fleet/links/add", Some(body), None)?;
    }
    Ok(json!({"opened": true, "hint": "list_connections shows when a vehicle answers"}))
}

fn disconnect(svc: &McpService, args: &Map) -> ToolResult {
    let link = args.get("link").and_then(Value::as_str).unwrap_or("");
    let fleet = svc.api("GET", "/api/fleet", None, None)?;
    if link.is_empty() || fleet["active_link"] == link {
        svc.api("POST", "/api/mavlink/disconnect", None, None)?;
        return Ok(json!({"closed": fleet["active_link"]}));
    }
    svc.api("POST", "/api/fleet/links/remove", Some(obj(json!({"id": link}))), None)?;
    Ok(json!({"closed": link}))
}

fn select(svc: &McpService, args: &Map) -> ToolResult {
    let id = req_str(args, "id")?;
    let named = pick(args, &["name", "color"]);
    let fly = args.get("fly").and_then(Value::as_bool).unwrap_or(named.is_empty());
    if fly && svc.settings().get("fleet") != Some(&json!(true)) {
        return Err(err(
            "The operator allows only the vehicle they fly, so they choose it themselves.",
        ));
    }
    if !named.is_empty() {
        let mut body = named;
        body.insert("id".into(), json!(id));
        svc.api("POST", "/api/fleet/vehicle", Some(body), None)?;
    }
    if fly {
        svc.api("POST", "/api/fleet/select", Some(obj(json!({"id": id}))), None)?;
    }
    Ok(json!({"id": id, "flown": fly}))
}

const FORWARDING: [&str; 7] = [
    "enabled",
    "host",
    "port",
    "listen_port",
    "tcp_listen_port",
    "endpoints",
    "allow_commands",
];

fn forward(svc: &McpService, args: &Map) -> ToolResult {
    let body = pick(args, &FORWARDING);
    if body.is_empty() {
        return Err(err("Say what to change."));
    }
    let reply = svc.api("POST", "/api/forwarding", Some(body), None)?;
    let status = reply["status"].as_object().cloned().unwrap_or_default();
    Ok(Value::Object(pick(
        &status,
        &[
            "enabled",
            "running",
            "host",
            "port",
            "listen_port",
            "tcp_listen_port",
            "endpoints",
            "allow_commands",
            "error",
        ],
    )))
}

fn cameras(svc: &McpService) -> Result<Vec<Value>, ToolError> {
    let status = svc.api("GET", "/api/video/status", None, None)?;
    Ok(status["streams"].as_array().cloned().unwrap_or_default())
}

fn camera(svc: &McpService, id: &str) -> ToolResult {
    let found = cameras(svc)?.into_iter().find(|c| c["id"] == id);
    found.ok_or_else(|| err(format!("There is no camera {id}. list_connections names them.")))
}

/// The camera as it would be saved, and the one it was.
fn camera_wanted(svc: &McpService, args: &Map) -> Result<(Map, Option<Value>), ToolError> {
    let id = args.get("id").and_then(Value::as_str).unwrap_or("");
    let old = if id.is_empty() { None } else { Some(camera(svc, id)?) };
    let mut body = pick(args, &["name", "url", "kind", "transport"]);
    if let Some(url) = args.get("url").and_then(Value::as_str) {
        let (_, user, password) = split_credentials(url);
        if !user.is_empty() || !password.is_empty() {
            return Err(err(
                "Leave the name and password out of the address. The operator enters them on the video page.",
            ));
        }
    }
    if let Some(old) = old.as_ref().and_then(Value::as_object) {
        for (k, v) in pick(old, &["id", "name", "url", "kind", "transport", "username"]) {
            body.entry(k).or_insert(v);
        }
    }
    for key in ["name", "url"] {
        req_str(&body, key)?;
    }
    Ok((body, old))
}

fn edit_camera(svc: &McpService, args: &Map) -> ToolResult {
    if get(args, "remove") == json!(true) {
        let id = req_str(args, "id")?;
        camera(svc, &id)?;
        svc.api("POST", "/api/video/streams/remove", Some(obj(json!({"id": id}))), None)?;
        return Ok(json!({"removed": id}));
    }
    let (body, _) = camera_wanted(svc, args)?;
    let reply = svc.api("POST", "/api/video/streams", Some(body), None)?;
    Ok(json!({"id": reply["id"], "warning": reply["warning"]}))
}

// --------------------------------------------------------- offline maps

fn list_maps(svc: &McpService, _args: &Map) -> ToolResult {
    let sources = svc.api("GET", "/api/tiles/sources", None, None)?;
    let regions = svc.api("GET", "/api/tiles/regions", None, None)?;
    let jobs = svc.api("GET", "/api/tiles/jobs", None, None)?;
    let running: Vec<Value> = rows(
        &jobs["jobs"],
        &["job_id", "source", "state", "done", "total", "failed", "error"],
    )
    .into_iter()
    .filter(|j| !["done", "cancelled"].contains(&j["state"].as_str().unwrap_or("")))
    .collect();
    Ok(json!({
        "areas": rows(&regions["regions"], &["id", "name", "source", "bounds", "minzoom", "maxzoom", "tile_count", "state", "created_at"]),
        "downloads": running,
        "layers": rows(&sources["sources"], &["id", "label", "maxzoom", "cached_count"]),
        "most_tiles_at_once": MAX_TILES_PER_JOB,
    }))
}

struct Area {
    body: Map,
    tiles: i64,
    layer: String,
    at: Place,
    radius: f64,
}

/// The area as it would be downloaded.
fn area(svc: &McpService, args: &Map) -> Result<Area, ToolError> {
    let at = place(&mut Craft::of(svc, args), &get(args, "place"), "place")?;
    let radius = num(args, "radius_m", Some(1_000.0))?;
    if !(50.0..=RADIUS_MAX_M).contains(&radius) {
        return Err(err(format!("radius_m is from 50 to {RADIUS_MAX_M}")));
    }
    let sources = svc.api("GET", "/api/tiles/sources", None, None)?;
    let layer = match args.get("layer").and_then(Value::as_str) {
        Some(l) => l.to_string(),
        None => fmt(config(svc)?.pointer("/map/base_layer")),
    };
    let all = sources["sources"].as_array().cloned().unwrap_or_default();
    let named = all.iter().find(|s| s["id"] == layer.as_str());
    let source = match (named, args.contains_key("layer")) {
        (Some(s), _) => s,
        (None, false) => all.first().ok_or_else(|| err("There is no map layer."))?,
        (None, true) => return Err(err(format!("There is no layer {layer}. list_offline_maps names them."))),
    };
    let cap = source["maxzoom"].as_i64().unwrap_or(ZOOM_MAX);
    let zoom = |key: &str, default: i64| num(args, key, Some(default as f64)).map(|z| z as i64);
    let (lo, hi) = (zoom("min_zoom", ZOOM_MIN)?, zoom("max_zoom", ZOOM_MAX.min(cap))?);
    if !(0..=cap).contains(&lo) || !(lo..=cap).contains(&hi) {
        return Err(err(format!(
            "The zooms of this layer go from 0 to {cap}, the lower one first."
        )));
    }
    let edge = |bearing: f64| geo::project(at, bearing, radius);
    let (n, e, s, w) = (edge(0.0)[0], edge(90.0)[1], edge(180.0)[0], edge(270.0)[1]);
    if w > e {
        return Err(err("An area cannot cross the 180th meridian. Download both sides."));
    }
    let tiles = tile_count((w, s, e, n), lo, hi);
    if tiles > MAX_TILES_PER_JOB {
        return Err(err(format!(
            "That would be {tiles} tiles, and {MAX_TILES_PER_JOB} at once is the most. Take a smaller radius or max_zoom."
        )));
    }
    let body = obj(json!({
        "source": source["id"], "name": args.get("name").and_then(Value::as_str).unwrap_or(""),
        "bounds": {"w": w, "s": s, "e": e, "n": n}, "minzoom": lo, "maxzoom": hi,
        "terrain": get(args, "terrain") != json!(false),
        "buildings": get(args, "buildings") == json!(true),
    }));
    Ok(Area {
        body,
        tiles,
        layer: fmt(source.get("label")),
        at,
        radius,
    })
}

fn download_map(svc: &McpService, args: &Map) -> ToolResult {
    let area = area(svc, args)?;
    let reply = svc.api("POST", "/api/tiles/download", Some(area.body), None)?;
    Ok(json!({"id": reply["job_id"], "tiles": area.tiles,
              "hint": "It runs on by itself. list_offline_maps shows how far it is."}))
}

fn region(svc: &McpService, args: &Map) -> ToolResult {
    let id = req_str(args, "id")?;
    let all = svc.api("GET", "/api/tiles/regions", None, None)?;
    let found = all["regions"]
        .as_array()
        .and_then(|l| l.iter().find(|r| r["id"] == id.as_str()).cloned());
    found.ok_or_else(|| err(format!("There is no area {id}. list_offline_maps names them.")))
}

fn edit_map(svc: &McpService, args: &Map) -> ToolResult {
    let r = region(svc, args)?;
    let mut body = obj(json!({"id": r["id"], "source": r["source"]}));
    let action = req_str(args, "action")?;
    let path = match action.as_str() {
        "cancel" => "/api/tiles/cancel",
        "rename" => {
            body.insert("name".into(), json!(req_str(args, "name")?));
            "/api/tiles/regions/rename"
        }
        "delete" => {
            body.insert("delete_tiles".into(), json!(true));
            "/api/tiles/regions/remove"
        }
        _ => return Err(err("action is cancel, rename or delete")),
    };
    svc.api("POST", path, Some(body), None)?;
    Ok(json!({"id": r["id"], "action": action}))
}

// ------------------------------------------------------------ questions

/// What the operator is asked, where the arguments alone do not say it: what a
/// value was before, which camera an id is, how much a download is. An error
/// here ends the call before anybody is asked.
pub(super) fn question(svc: &McpService, name: &str, args: &Map) -> Option<Result<String, ToolError>> {
    let text = || -> Result<String, ToolError> {
        Ok(match name {
            "change_setting" => {
                let s = setting(args)?;
                let to = s.check(svc, &get(args, "value"))?;
                let from = s.now(&config(svc)?);
                format!(
                    "change \u{201c}{}\u{201d} from {} to {}",
                    s.label,
                    plain(&from),
                    plain(&to)
                )
            }
            "edit_camera" if get(args, "remove") == json!(true) => {
                format!(
                    "remove the camera {}",
                    fmt(camera(svc, &req_str(args, "id")?)?.get("name"))
                )
            }
            "edit_camera" => {
                let (new, old) = camera_wanted(svc, args)?;
                let what = old.map_or("add the camera".to_string(), |o| {
                    format!("change the camera {} to", fmt(o.get("name")))
                });
                format!("{what} {} at {}", fmt(new.get("name")), fmt(new.get("url")))
            }
            "download_offline_map" => {
                let a = area(svc, args)?;
                format!(
                    "download {} map tiles of {}, {} km around {}, {}",
                    a.tiles,
                    a.layer,
                    round(a.radius / 1000.0, 2),
                    round(a.at[0], 5),
                    round(a.at[1], 5)
                )
            }
            "edit_offline_map" => {
                let area = fmt(region(svc, args)?.get("name"));
                match req_str(args, "action")?.as_str() {
                    "delete" => format!("delete the offline map {area} and its tiles"),
                    "cancel" => format!("cancel the download of {area}"),
                    _ => format!("rename the offline map {area} to {}", req_str(args, "name")?),
                }
            }
            _ => return Ok(String::new()),
        })
    };
    match text() {
        Ok(t) if t.is_empty() => None,
        other => Some(other),
    }
}

fn forwarding_text(a: &Map) -> String {
    let mut parts = Vec::new();
    match a.get("enabled") {
        Some(Value::Bool(false)) => parts.push("stop forwarding the telemetry".to_string()),
        Some(Value::Bool(true)) => parts.push("forward the telemetry".to_string()),
        _ => parts.push("change the forwarding of the telemetry".to_string()),
    }
    if a.contains_key("host") || a.contains_key("port") {
        let or = |k: &str, d: &str| a.get(k).map_or_else(|| d.to_string(), |v| fmt(Some(v)));
        parts.push(format!(
            "to {} port {}",
            or("host", "the same computer"),
            or("port", "as before")
        ));
    }
    if let Some(list) = a.get("endpoints").and_then(Value::as_array) {
        let list: Vec<String> = list.iter().map(|e| fmt(Some(e))).collect();
        parts.push(format!("also to {}", list.join(" and ")));
    }
    for (key, what) in [("listen_port", "listen on UDP"), ("tcp_listen_port", "listen on TCP")] {
        if let Some(p) = a.get(key) {
            parts.push(format!("{what} port {}", fmt(Some(p))));
        }
    }
    match a.get("allow_commands") {
        Some(Value::Bool(true)) => parts.push("and let the programs there fly the vehicle".into()),
        Some(Value::Bool(false)) => parts.push("without commands from there".into()),
        _ => {}
    }
    parts.join(", ")
}

fn props(v: Value) -> Map {
    obj(v)
}

pub(super) fn tools() -> Vec<Tool> {
    vec![
        tool("list_settings", "settings_read", "Settings of Corvus",
            "The settings of this Corvus with their values and what each may be. With text only those whose name or description has all its words, for example unit or track. Passwords, keys and what an AI client may do are not among them.",
            props(json!({"text": {"type": "string"}})), &[], Run::Built(list_settings),
            |_| Some("list the settings".into()), false, true),
        tool("change_setting", "settings", "Change a setting",
            "Changes one setting of this Corvus. Take the name and the values it may have from list_settings. The window follows at once.",
            props(json!({"name": {"type": "string", "description": "A name from list_settings, for example ui.units.speed"},
                         "value": {"description": "true or false, a number or a word, as list_settings says"}})), &["name", "value"],
            Run::Built(change_setting),
            |a| Some(format!("change {}", fmt(a.get("name")))), false, false),
        tool("list_connections", "settings_read", "Links and connections",
            "The links to vehicles and the vehicles on them, the serial ports of this computer, where the telemetry is forwarded, the cameras, and the names of the saved SSH connections.",
            Map::new(), &[], Run::Built(list_connections),
            |_| Some("list the connections".into()), false, true),
        tool("connect_vehicle", "connections", "Connect to a vehicle",
            "Opens a link: udp:0.0.0.0:14550 listens, udpout:host:port and tcp:host:port dial, serial:/dev/ttyUSB0:57600 is a port from list_connections with its baud rate. It comes beside the links there are, or with replace in place of the one that is flown.",
            props(json!({"connection": {"type": "string"},
                         "replace": {"type": "boolean", "default": false}})), &["connection"],
            Run::Built(connect),
            |a| Some(format!("{} {}", if a.get("replace") == Some(&json!(true)) { "replace the link that is flown with" } else { "open the link" }, fmt(a.get("connection")))), false, false),
        tool("disconnect_vehicle", "connections", "Close a link",
            "Closes a link by its id from list_connections, or the one that is flown when none is named. A vehicle in the air goes on without this station and does what its failsafe says.",
            props(json!({"link": {"type": "string"}})), &[], Run::Built(disconnect),
            |a| Some(a.get("link").map_or("close the link to the vehicle you fly".into(), |l| format!("close the link {}", fmt(Some(l))))), false, false),
        tool("select_vehicle", "connections", "Choose or name a vehicle",
            "Makes a vehicle from list_connections the one the operator flies. With name or color (#RRGGBB) it gives it those instead, and flies it only when fly is true.",
            props(json!({"id": {"type": "string"}, "name": {"type": "string"}, "color": {"type": "string"},
                         "fly": {"type": "boolean"}})), &["id"], Run::Built(select),
            |a| {
                let id = fmt(a.get("id"));
                let named = a.contains_key("name") || a.contains_key("color");
                let fly = a.get("fly").and_then(Value::as_bool).unwrap_or(!named);
                let mut parts = Vec::new();
                if let Some(n) = a.get("name") {
                    parts.push(format!("call the vehicle {id} {}", fmt(Some(n))));
                }
                if let Some(c) = a.get("color") {
                    parts.push(format!("give the vehicle {id} the colour {}", fmt(Some(c))));
                }
                if fly {
                    parts.push(format!("make {id} the vehicle you fly"));
                }
                Some(parts.join(" and "))
            }, false, false),
        tool("set_forwarding", "connections", "Forward the telemetry",
            "Passes the MAVLink stream on to other programs or stations. host and port are where it goes over UDP, endpoints are more targets as udp:host:port or tcp:host:port, listen_port and tcp_listen_port are where others can ask for it. allow_commands lets the programs there fly the vehicle. What is not named stays as it is.",
            props(json!({"enabled": {"type": "boolean"}, "host": {"type": "string"},
                         "port": {"type": "integer", "minimum": 1, "maximum": 65535},
                         "listen_port": {"type": "integer", "minimum": 0, "maximum": 65535},
                         "tcp_listen_port": {"type": "integer", "minimum": 0, "maximum": 65535},
                         "endpoints": {"type": "array", "items": {"type": "string"}, "maxItems": 8},
                         "allow_commands": {"type": "boolean"}})), &[], Run::Built(forward),
            |a| Some(forwarding_text(a)), false, false),
        tool("edit_camera", "settings", "Add, change or remove a camera",
            "Saves a camera of the video page: a name and an rtsp or webrtc address, without a user name or password in it. With an id from list_connections it changes that camera, with remove it takes it off.",
            props(json!({"id": {"type": "string"}, "name": {"type": "string"}, "url": {"type": "string"},
                         "kind": {"type": "string", "enum": ["rtsp", "webrtc"]},
                         "transport": {"type": "string", "enum": ["tcp", "udp"]},
                         "remove": {"type": "boolean", "default": false}})), &[], Run::Built(edit_camera),
            |a| Some(format!("change the camera {}", fmt(a.get("name")))), false, false),
        tool("list_offline_maps", "settings_read", "Offline maps",
            "The map areas on this computer, the downloads that run or failed, and the layers that can be downloaded.",
            Map::new(), &[], Run::Built(list_maps),
            |_| Some("list the offline maps".into()), false, true),
        tool("download_offline_map", "maps", "Download a map area",
            &format!("Downloads the map around a place so that it works without internet. At most {MAX_TILES_PER_JOB} tiles at once: every zoom more is about four times as many. Without a layer it takes the one that is shown."),
            props(json!({"place": place_schema("The middle"), "radius_m": {"type": "number", "minimum": 50, "maximum": RADIUS_MAX_M, "default": 1000},
                         "name": {"type": "string"}, "layer": {"type": "string", "description": "An id from list_offline_maps"},
                         "min_zoom": {"type": "integer", "minimum": 0, "maximum": 22, "default": ZOOM_MIN},
                         "max_zoom": {"type": "integer", "minimum": 0, "maximum": 22, "default": ZOOM_MAX},
                         "terrain": {"type": "boolean", "default": true, "description": "Also the heights for the 3D map"},
                         "buildings": {"type": "boolean", "default": false, "description": "Also buildings and trees for the 3D map"}})),
            &["place"], Run::Built(download_map),
            |_| Some("download a map area".into()), false, false),
        tool("edit_offline_map", "maps", "Change an offline map",
            "Renames an area from list_offline_maps, cancels its download, or deletes it with its tiles.",
            props(json!({"id": {"type": "string"}, "action": {"type": "string", "enum": ["rename", "cancel", "delete"]},
                         "name": {"type": "string", "description": "The new name"}})), &["id", "action"], Run::Built(edit_map),
            |a| Some(format!("{} an offline map", fmt(a.get("action")))), false, false),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_and_the_names_agree() {
        assert_eq!(tools().iter().map(|t| t.name).collect::<Vec<_>>(), NAMES);
        let mut keys: Vec<&str> = SETTINGS.iter().map(|s| s.key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), SETTINGS.len());
        for word in [
            "password",
            "token",
            "mcp",
            "ssh_connections",
            "_dir",
            "http_port",
            "ffmpeg",
            "tak.",
            "forwarding",
        ] {
            assert!(keys.iter().all(|k| !k.contains(word)), "{word}");
        }
    }

    #[test]
    fn an_address_is_shown_without_its_login() {
        assert_eq!(bare("tcp:10.0.0.2:5760"), "tcp:10.0.0.2:5760");
        assert_eq!(bare("ws://ann:secret@10.0.0.2:80/mav?key=1"), "ws://10.0.0.2:80/mav");
        assert_eq!(bare("ws://10.0.0.2/a@b"), "ws://10.0.0.2/a@b");
    }

    #[test]
    fn the_question_about_forwarding_says_who_may_fly() {
        let text = |v: Value| forwarding_text(&obj(v));
        assert_eq!(
            text(json!({"enabled": true, "host": "10.0.0.9", "port": 14551, "allow_commands": true})),
            "forward the telemetry, to 10.0.0.9 port 14551, and let the programs there fly the vehicle"
        );
        assert_eq!(
            text(json!({"enabled": false, "tcp_listen_port": 5790, "allow_commands": true})),
            "stop forwarding the telemetry, listen on TCP port 5790, and let the programs there fly the vehicle",
            "what is stored for the next time is said too"
        );
        assert_eq!(
            text(json!({"allow_commands": true})),
            "change the forwarding of the telemetry, and let the programs there fly the vehicle"
        );
    }
}
