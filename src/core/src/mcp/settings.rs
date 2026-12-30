//! The operator's MCP switches (`coerce_settings`, `effective_settings`,
//! `compact_settings`, `level` and `PERMISSIONS` of `mcp.py`).
//!
//! The `mcp` block of the config file keeps only what differs from the
//! defaults; booleans only, so a hand edited `"true"` reads as not set and never
//! as an accidental yes to flying.

use serde_json::{json, Value};

use crate::json::Map;
use crate::plugins::registry::is_valid_id;

/// One switch on the MCP card. `writes` is whether it changes anything: only
/// those have an "ask the operator first" switch and only those are taken
/// away by Stop.
#[derive(Debug, Clone, Copy)]
pub struct Permission {
    pub id: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    pub writes: bool,
    /// It has an "ask me first" switch: all that write, and what changes files here.
    pub asks: bool,
    pub default_on: bool,
    pub default_confirm: bool,
}

/// The longest one direct control call may last, in seconds.
pub const CONTROL_MAX_S: f64 = 5.0;

/// The permissions added after the Python program's catalog was frozen. The
/// fixtures hold the first ten and nothing else, so tests compare those.
pub const EXTENSIONS: [&str; 18] = [
    "tak_read",
    "tak_send",
    "tak_setup",
    "map",
    "pages",
    "planner",
    "geofence",
    "camera",
    "logs",
    "logs_write",
    "logs_download",
    "settings_read",
    "settings",
    "maps",
    "connections",
    "setup",
    "motors",
    "shell",
];

/// The switches that are not a permission, with what they are when the file
/// does not say. `assistant` lets the AI Chat plugin of this Corvus sign in
/// while the server for other programs is off, `assistant_ask` has Corvus ask
/// the operator, every time, for what is switched off below.
const SWITCHES: [(&str, bool); 4] = [
    ("enabled", false),
    ("fleet", false),
    ("assistant", true),
    ("assistant_ask", true),
];

pub const PERMISSIONS: [Permission; 28] = [
    Permission {
        id: "telemetry",
        label: "Read telemetry and status",
        hint: "Position, attitude, battery, flight mode, warnings, the vehicle list and the mission on board.",
        writes: false,
        asks: false,
        default_on: true,
        default_confirm: false,
    },
    Permission {
        id: "params_read",
        label: "Read parameters",
        hint: "The parameter list the vehicle reported, and a fresh download of it.",
        writes: false,
        asks: false,
        default_on: true,
        default_confirm: false,
    },
    Permission {
        id: "params_write",
        label: "Change parameters",
        hint: "Write one parameter at a time. Only names the connected firmware reported are accepted.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "mission",
        label: "Missions",
        hint: "Upload, start and clear a mission. Starting a mission arms the vehicle.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "arm",
        label: "Arm and disarm",
        hint: "Disarming in the air stops the motors.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "flight",
        label: "Takeoff, land, return, hold and flight mode",
        hint: "Also moves the home position.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "goto",
        label: "Fly to a point",
        hint: "Fly to one point or through several, at a height above home. From the ground or with several points this replaces the mission on board, arms the vehicle and takes off.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: false,
    },
    Permission {
        id: "control",
        label: "Direct control",
        hint: "Stick inputs and velocity setpoints. Each lasts at most 5 s; without a new one the vehicle holds.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "command",
        label: "Other MAVLink commands",
        hint: "One command from the list the capabilities name. Arming, takeoff, mode changes, calibration and flight termination are never on it.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "plugins",
        label: "Plugin tools",
        hint: "Tools the installed plugins add, for the plugins switched on below. Each plugin has its own switches too.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: false,
    },
    Permission {
        id: "tak_read",
        label: "Read TAK contacts and chat",
        hint: "The people, vehicles, markers, routes and drawings heard on the TAK network (ATAK, CivTAK, WinTAK), their chat, and the state of the connections. Other people's positions: off until you allow it.",
        writes: false,
        asks: false,
        default_on: false,
        default_confirm: false,
    },
    Permission {
        id: "tak_send",
        label: "Send to TAK",
        hint: "Put markers, routes, circles, drawings and chat lines on the TAK network and delete a contact for everybody on it. Whoever is on a switched on connection sees it.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "tak_setup",
        label: "Set up TAK",
        hint: "Add, switch on and remove connections to TAK networks and servers, and decide whether the aircraft's position is shared on them.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "map",
        label: "Draw on the map",
        hint: "Lines, arrows, areas, circles, markers and text on the Home map, moving the map there, a message to you, and the place search, which sends the searched name to OpenStreetMap. Nothing of it reaches the vehicle.",
        writes: false,
        asks: false,
        default_on: true,
        default_confirm: false,
    },
    Permission {
        id: "pages",
        label: "Open pages",
        hint: "Bring a page of this window to the front, such as a tab of the settings. It only opens it: nothing on the page is pressed or changed.",
        writes: false,
        asks: false,
        default_on: true,
        default_confirm: false,
    },
    Permission {
        id: "planner",
        label: "Plan in the mission planner",
        hint: "Read the plan in the mission planner, replace it and change its points. Nothing of it reaches the vehicle, and a plan of yours that was replaced can be taken back there.",
        writes: false,
        asks: false,
        default_on: true,
        default_confirm: false,
    },
    Permission {
        id: "geofence",
        label: "Change the geofence",
        hint: "Replace the area of the geofence here and on the vehicle, or take it off the vehicle.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "camera",
        label: "Camera and gimbal",
        hint: "Look at a point, aim the gimbal, take photos. A multicopter without a gimbal may turn to look at a point.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "logs",
        label: "Read and show flight logs",
        hint: "The logs and recordings on this computer: list them, read parts of them, compare them, look for a crash and open them on the Analysis page. The position of the flights is in them.",
        writes: false,
        asks: false,
        default_on: true,
        default_confirm: false,
    },
    Permission {
        id: "logs_write",
        label: "Log templates and notes",
        hint: "Save and delete the templates of the Plot and Compare views and the notes on a log. The logs themselves are never changed.",
        writes: false,
        asks: true,
        default_on: true,
        default_confirm: true,
    },
    Permission {
        id: "logs_download",
        label: "Download logs from the vehicle",
        hint: "List the logs on the vehicle and download them to this computer. It cannot erase them.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "settings_read",
        label: "Read settings and connections",
        hint: "The settings of Corvus, the links, forwarding, cameras, offline maps and the names of the saved SSH connections. Passwords, keys and these permissions are never shown.",
        writes: false,
        asks: false,
        default_on: true,
        default_confirm: false,
    },
    Permission {
        id: "settings",
        label: "Change settings and cameras",
        hint: "Change the settings of Corvus one at a time, and add, change or remove cameras. Passwords, keys, folders and these permissions stay out of reach.",
        writes: false,
        asks: true,
        default_on: true,
        default_confirm: true,
    },
    Permission {
        id: "maps",
        label: "Offline maps",
        hint: "Download map areas to this computer, rename them, cancel a download and delete areas.",
        writes: false,
        asks: true,
        default_on: true,
        default_confirm: true,
    },
    Permission {
        id: "connections",
        label: "Links and forwarding",
        hint: "Open and close links, choose the vehicle you fly, and pass the telemetry on to other programs. With commands allowed there, those programs can fly the vehicle.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "setup",
        label: "Set up the vehicle",
        hint: "Calibrate sensors, start the autotune, assign motors to outputs, restart the autopilot, and change RTK, Remote ID and telemetry radios.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "motors",
        label: "Motor test",
        hint: "Spin one motor at a time while the vehicle is disarmed. Take the propellers off first.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
    Permission {
        id: "shell",
        label: "SSH and PX4 shell",
        hint: "Run commands on a companion computer over a saved SSH connection, restart it or shut it down, and run commands in the PX4 shell while disarmed. A command can do anything there, past every other permission.",
        writes: true,
        asks: true,
        default_on: false,
        default_confirm: true,
    },
];

pub fn permission(id: &str) -> Option<&'static Permission> {
    PERMISSIONS.iter().find(|p| p.id == id)
}

/// The programs that can hold something allowed for good, and how much each.
const MAX_PROGRAMS: usize = 32;
const MAX_GRANTS: usize = 64;
/// This Corvus' own AI Chat among the programs of `always`.
pub const ASSISTANT: &str = "assistant";
/// What a grant for one tool of a plugin starts with: `plugins:<plugin>/<tool>`.
/// Any other grant is a permission.
pub const PLUGIN_GRANT: &str = "plugins:";

/// Whether `id` names something that can be allowed for good.
fn is_grant(id: &str) -> bool {
    match id.strip_prefix(PLUGIN_GRANT) {
        Some(tool) => {
            let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
            tool.len() <= 128
                && tool
                    .split_once('/')
                    .is_some_and(|(p, t)| is_valid_id(p) && !t.is_empty() && t.chars().all(plain))
        }
        None => id != "plugins" && permission(id).is_some_and(|p| p.asks),
    }
}

/// What the operator allowed each program for good: `{program: [grant, ...]}`.
fn coerce_always(raw: &Value) -> Map {
    let known = |name: &str| {
        let client = name.strip_prefix("client:");
        name == ASSISTANT || client.is_some_and(|c| !c.is_empty() && c.len() <= 400 && !c.contains(char::is_control))
    };
    let mut out = Map::new();
    for (program, grants) in raw.as_object().into_iter().flatten() {
        let mut kept: Vec<&str> = Vec::new();
        for id in grants.as_array().into_iter().flatten().filter_map(Value::as_str) {
            if is_grant(id) && !kept.contains(&id) && kept.len() < MAX_GRANTS {
                kept.push(id);
            }
        }
        if known(program) && !kept.is_empty() && out.len() < MAX_PROGRAMS {
            out.insert(program.clone(), json!(kept));
        }
    }
    out
}

/// Whether `program` was allowed `grant` for good.
pub fn always(settings: &Map, program: &str, grant: &str) -> bool {
    let of = settings
        .get("always")
        .and_then(|a| a.get(program))
        .and_then(Value::as_array);
    of.is_some_and(|g| g.iter().any(|x| x == grant))
}

/// Allows `program` `grant` for good; false when there is no room for it.
pub fn allow_always(settings: &mut Map, program: &str, grant: &str) -> bool {
    let mut all = settings
        .get("always")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let of = all.entry(program).or_insert_with(|| json!([]));
    if let Some(list) = of.as_array_mut() {
        list.push(grant.into());
    }
    settings.insert("always".into(), Value::Object(coerce_always(&Value::Object(all))));
    always(settings, program, grant)
}

/// Takes back every grant for good that `gone(program, grant)` names.
pub fn forget_always(settings: &mut Map, gone: impl Fn(&str, &str) -> bool) {
    let Some(Value::Object(all)) = settings.remove("always") else {
        return;
    };
    let mut kept = Map::new();
    for (program, grants) in &all {
        let left: Vec<&Value> = grants
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| !gone(program, g.as_str().unwrap_or("")))
            .collect();
        if !left.is_empty() {
            kept.insert(program.clone(), json!(left));
        }
    }
    if !kept.is_empty() {
        settings.insert("always".into(), Value::Object(kept));
    }
}

/// The `mcp` block, keeping only what is well formed; `None` when nothing is.
pub fn coerce_settings(raw: &Value) -> Option<Map> {
    let raw = raw.as_object()?;
    let mut out = Map::new();
    for (key, _) in SWITCHES {
        if let Some(Value::Bool(b)) = raw.get(key) {
            out.insert(key.into(), (*b).into());
        }
    }
    for key in ["permissions", "confirm"] {
        if let Some(Value::Object(block)) = raw.get(key) {
            let kept: Map = block
                .iter()
                .filter(|(k, v)| permission(k).is_some() && v.is_boolean())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if !kept.is_empty() {
                out.insert(key.into(), Value::Object(kept));
            }
        }
    }
    if let Some(Value::Object(plugins)) = raw.get("plugins") {
        let kept: Map = plugins
            .iter()
            .filter(|(k, v)| is_valid_id(k) && v.is_boolean())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !kept.is_empty() {
            out.insert("plugins".into(), Value::Object(kept));
        }
    }
    let always = raw.get("always").map(coerce_always).unwrap_or_default();
    if !always.is_empty() {
        out.insert("always".into(), Value::Object(always));
    }
    (!out.is_empty()).then_some(out)
}

/// The settings in force: what the file says, the defaults for the rest.
pub fn effective_settings(raw: Option<&Value>) -> Map {
    let saved = raw.and_then(coerce_settings).unwrap_or_default();
    let block = |key: &str| saved.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
    let (perms, confirm) = (block("permissions"), block("confirm"));
    let mut permissions = Map::new();
    let mut confirms = Map::new();
    for p in &PERMISSIONS {
        permissions.insert(
            p.id.into(),
            perms.get(p.id).and_then(Value::as_bool).unwrap_or(p.default_on).into(),
        );
        let c = if p.asks {
            confirm.get(p.id).and_then(Value::as_bool).unwrap_or(p.default_confirm)
        } else {
            false
        };
        confirms.insert(p.id.into(), c.into());
    }
    let mut out = Map::new();
    for (key, default) in SWITCHES {
        out.insert(key.into(), saved.get(key).cloned().unwrap_or(json!(default)));
    }
    out.insert("permissions".into(), Value::Object(permissions));
    out.insert("confirm".into(), Value::Object(confirms));
    out.insert("plugins".into(), Value::Object(block("plugins")));
    if let Some(always) = saved.get("always") {
        out.insert("always".into(), always.clone());
    }
    out
}

/// `settings` without what equals the defaults, for a lean config file.
pub fn compact_settings(settings: &Map) -> Option<Map> {
    let defaults = effective_settings(None);
    let mut out = Map::new();
    for (key, _) in SWITCHES {
        if settings.get(key) != defaults.get(key) {
            out.insert(key.into(), settings.get(key).cloned().unwrap_or(Value::Null));
        }
    }
    for key in ["permissions", "confirm"] {
        let default = defaults[key].as_object().cloned().unwrap_or_default();
        let changed: Map = settings
            .get(key)
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter(|(k, v)| default.get(*k) != Some(*v))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if !changed.is_empty() {
            out.insert(key.into(), Value::Object(changed));
        }
    }
    if let Some(Value::Object(p)) = settings.get("plugins") {
        if !p.is_empty() {
            out.insert("plugins".into(), Value::Object(p.clone()));
        }
    }
    if let Some(always) = settings.get("always") {
        out.insert("always".into(), always.clone());
    }
    coerce_settings(&Value::Object(out))
}

/// `"off"`, `"confirm"` or `"allow"` for one permission.
pub fn level(settings: &Map, permission: &str) -> &'static str {
    let on = |key: &str| {
        settings
            .get(key)
            .and_then(|b| b.get(permission))
            .and_then(Value::as_bool)
            == Some(true)
    };
    if !on("permissions") {
        "off"
    } else if on("confirm") {
        "confirm"
    } else {
        "allow"
    }
}

/// Whether a switch that is not a permission is on.
pub fn switched(settings: &Map, key: &str) -> bool {
    settings.get(key) == Some(&Value::Bool(true))
}

/// The names of those switches, for a patch of the settings.
pub fn switches() -> impl Iterator<Item = &'static str> {
    SWITCHES.iter().map(|(k, _)| *k)
}

/// [`level`] for the AI Chat plugin: the operator is at the window it runs in,
/// so what is off is asked for instead of refused, as long as they allow that.
pub fn assistant_level(settings: &Map, permission: &str) -> &'static str {
    match level(settings, permission) {
        "off" if switched(settings, "assistant_ask") => "confirm",
        other => other,
    }
}

/// Whether a plugin's tools are offered: the plugin switch, default on.
pub fn plugin_allowed(settings: &Map, plugin_id: &str) -> bool {
    settings.get("plugins").and_then(|p| p.get(plugin_id)) != Some(&Value::Bool(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_allowed_for_good_belongs_to_one_program() {
        let mut s = effective_settings(None);
        assert!(allow_always(&mut s, ASSISTANT, "arm") && allow_always(&mut s, "client:Zed", "plugins:sky/scan"));
        assert!(always(&s, ASSISTANT, "arm") && !always(&s, "client:Zed", "arm"));
        // neither reading nor every plugin at once is something to allow for good
        for wrong in ["telemetry", "plugins", "nothing", "plugins:sky", "plugins:../x"] {
            assert!(!allow_always(&mut s, ASSISTANT, wrong), "{wrong}");
        }
        assert!(!allow_always(&mut s, "somebody", "arm"));
        let saved = compact_settings(&s).unwrap();
        let back = effective_settings(Some(&Value::Object(saved)));
        assert_eq!(
            back["always"],
            json!({"assistant": ["arm"], "client:Zed": ["plugins:sky/scan"]})
        );
        let mut s = back;
        forget_always(&mut s, |_, g| g == "arm");
        assert_eq!(s["always"], json!({"client:Zed": ["plugins:sky/scan"]}));
        forget_always(&mut s, |p, _| p.starts_with("client:"));
        assert!(!s.contains_key("always"));
    }
}
