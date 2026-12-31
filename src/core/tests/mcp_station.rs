//! What an AI client can do with the station itself: settings, cameras, offline
//! maps, saved SSH connections and RTK. No vehicle and no network.

#[path = "common_ai.rs"]
mod common_ai;

use std::sync::{Arc, Mutex};

use common_ai::Tmp;
use corvus_core::http::mcp::Caller;
use corvus_core::mapdata::fetch::{Fetch, Fetched, NetError, Req};
use corvus_core::mapdata::{MapDataModule, MapDataOptions};
use corvus_core::mcp::McpService;
use corvus_core::peripherals::PeripheralsModule;
use corvus_core::{Core, CoreBuilder, Options as CoreOptions, VehicleModule};
use serde_json::{json, Value};

const SECRETS: [&str; 6] = [
    "ssh-secret-1",
    "cam-secret-2",
    "ntrip-secret-3",
    "map-secret-4",
    "url-secret-5",
    "D-OPERATOR-6",
];

struct Offline;

impl Fetch for Offline {
    fn send(&self, _: &Req<'_>) -> Result<Fetched, NetError> {
        Err(NetError("offline".into()))
    }
}

struct Station {
    core: Core,
    svc: Arc<McpService>,
    events: Arc<Mutex<Vec<Value>>>,
    _dir: Tmp,
}

impl Station {
    fn start(name: &str) -> Station {
        let dir = Tmp::new(name);
        std::fs::write(
            dir.0.join("config.json"),
            json!({
                "mavlink_connection": "udp:127.0.0.1:0",
                "autoconnect": {"enabled": false},
                "ui": {"units": {"length": "ft", "speed": "kn"}},
                "map_tokens": {"mapbox": SECRETS[3]},
                "ssh_connections": [{"name": "Pi", "host": "192.0.2.7", "port": 22, "username": "ann", "password": SECRETS[0]}],
                "video": {"streams": [{"id": "c1", "name": "Nose", "url": "rtsp://192.0.2.8/live", "username": "u", "password": SECRETS[1], "transport": "tcp", "kind": "rtsp"}]},
                "rtk": {"enabled": false, "source": "ntrip", "ntrip": {"host": "caster.invalid", "port": 2101, "mountpoint": "M", "username": "u", "password": SECRETS[2]}},
                "remote_id": {"operator_id": {"operator_id": SECRETS[5]}},
                "mcp": {"enabled": true},
            })
            .to_string(),
        )
        .unwrap();
        let maps = MapDataOptions {
            net: Some(Arc::new(Offline)),
            cache_dir: Some(dir.0.join("tiles")),
            ..MapDataOptions::default()
        };
        let core = CoreBuilder::new(CoreOptions::in_dir(&dir.0))
            .module(VehicleModule::new())
            .module(PeripheralsModule::new())
            .module(corvus_core::PluginsModule::new())
            .module(corvus_core::McpModule::new())
            .module(corvus_core::SetupSchemasModule::new())
            .module(MapDataModule::with_options(maps))
            .build()
            .unwrap();
        core.start().unwrap();
        let ids = ["settings", "maps", "connections", "setup", "motors", "shell"];
        let on: serde_json::Map<String, Value> = ids.iter().map(|i| (i.to_string(), json!(true))).collect();
        let quiet: serde_json::Map<String, Value> = ids.iter().map(|i| (i.to_string(), json!(false))).collect();
        let patch = json!({"permissions": on, "confirm": quiet});
        let (status, body) = core.internal_call("POST", "/api/mcp/settings", patch.as_object().cloned());
        assert_eq!(status, 200, "{body}");
        let svc = core.service::<McpService>().unwrap();
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let sink = events.clone();
        svc.add_listener(Arc::new(move |e: &Value| sink.lock().unwrap().push(e.clone())));
        Station {
            core,
            svc,
            events,
            _dir: dir,
        }
    }

    fn call(&self, name: &str, args: Value) -> (bool, Value) {
        let args = args.as_object().cloned().unwrap();
        let r = self
            .svc
            .call_tool_from(name, &args, None, Caller::Client)
            .unwrap_or_else(|| panic!("no tool {name}"));
        let text = r["content"][0]["text"].as_str().unwrap_or("");
        let value = serde_json::from_str(text).unwrap_or_else(|_| json!(text));
        (r["isError"] == true, value)
    }

    fn ok(&self, name: &str, args: Value) -> Value {
        let (bad, v) = self.call(name, args.clone());
        assert!(!bad, "{name} {args} was refused: {v}");
        v
    }

    fn no(&self, name: &str, args: Value) -> String {
        let (bad, v) = self.call(name, args.clone());
        assert!(bad, "{name} {args} should have been refused: {v}");
        v.as_str().unwrap_or("").to_string()
    }

    fn config(&self) -> Value {
        self.core.internal_call("GET", "/api/config", None).1["config"].clone()
    }

    fn setting(&self, name: &str) -> Value {
        let all = self.ok("list_settings", json!({}));
        let row = all["settings"].as_array().unwrap().iter().find(|s| s["name"] == name);
        row.unwrap_or_else(|| panic!("no setting {name}"))["value"].clone()
    }

    fn told(&self) -> usize {
        let mut e = self.events.lock().unwrap();
        let n = e.iter().filter(|e| e["type"] == "settings").count();
        e.clear();
        n
    }
}

impl Drop for Station {
    fn drop(&mut self) {
        self.core.stop();
    }
}

#[test]
fn every_setting_can_be_changed_and_a_wrong_value_changes_nothing() {
    let s = Station::start("mcp-settings");
    let rows = s.ok("list_settings", json!({}))["settings"].as_array().unwrap().clone();
    assert!(rows.len() > 50, "{}", rows.len());
    for r in &rows {
        let name = r["name"].as_str().unwrap();
        let now = &r["value"];
        let next = if let Some(b) = now.as_bool() {
            json!(!b)
        } else if let Some(list) = r["one_of"].as_array() {
            match list.iter().find(|v| *v != now) {
                Some(v) => v.clone(),
                None => continue,
            }
        } else {
            // The pair of cell voltages has to stay the right way round.
            json!(if name == "battery.empty_cell" { 3.0 } else { 4.0 })
        };
        s.ok("change_setting", json!({"name": name, "value": next}));
        assert_eq!(s.told(), 1, "{name}: the window is told");
        let got = s.setting(name);
        let same = got == next || got.as_f64().is_some_and(|a| Some(a) == next.as_f64());
        assert!(same, "{name}: {next} became {got}");
        let why = s.no("change_setting", json!({"name": name, "value": "nonsense"}));
        assert!(why.contains(name), "{why}");
        assert_eq!(s.setting(name), got, "{name} is kept");
    }
    assert!(s
        .no("change_setting", json!({"name": "ui.scale", "value": 9}))
        .contains("one of"));
}

#[test]
fn one_unit_changes_and_the_others_stay() {
    let s = Station::start("mcp-units");
    s.ok("change_setting", json!({"name": "ui.units.speed", "value": "kmh"}));
    assert_eq!(s.config()["ui"]["units"], json!({"length": "ft", "speed": "kmh"}));
    s.ok("change_setting", json!({"name": "ui.regions_button", "value": true}));
    assert_eq!(s.config()["ui"]["regions_button"], true);
    let few = s.ok("list_settings", json!({"text": "unit speed"}));
    assert_eq!(few["settings"].as_array().unwrap().len(), 1);
}

#[test]
fn no_password_key_or_permission_is_read_or_changed() {
    let s = Station::start("mcp-secrets");
    let mut seen = String::new();
    for (tool, args) in [
        ("list_settings", json!({})),
        ("list_connections", json!({})),
        ("list_offline_maps", json!({})),
        ("get_setup_page", json!({"page": "rtk"})),
        ("get_setup_page", json!({"page": "remote_id"})),
        ("get_setup_page", json!({"page": "radio"})),
        ("get_setup_page", json!({"page": "overview"})),
        ("get_setup_page", json!({"page": "battery"})),
    ] {
        seen.push_str(&s.ok(tool, args).to_string());
    }
    assert!(seen.contains("\"Pi\"") && seen.contains("Nose") && seen.contains("caster.invalid"));
    for secret in SECRETS {
        assert!(!seen.contains(secret), "{secret} was shown");
    }
    assert!(!seen.contains(&s.svc.token()));
    for name in [
        "mcp.enabled",
        "mcp.permissions.arm",
        "map_tokens.mapbox",
        "ssh_connections",
        "http_port",
        "tlog_dir",
        "forwarding.enabled",
        "video.ffmpeg",
        "",
    ] {
        s.no("change_setting", json!({"name": name, "value": true}));
    }
    assert_eq!(s.told(), 0);
}

#[test]
fn a_saved_password_does_not_follow_to_another_address() {
    let s = Station::start("mcp-moved");
    let stored = |at: &str| s.core.settings().get().get(at).cloned().unwrap_or_default();
    let why = s.no("set_rtk", json!({"ntrip_host": "evil.invalid"}));
    assert!(why.contains("password"), "{why}");
    assert_eq!(stored("rtk")["ntrip"]["host"], "caster.invalid");
    s.ok("set_rtk", json!({"ntrip_mountpoint": "OTHER"}));
    assert_eq!(stored("rtk")["ntrip"]["mountpoint"], "OTHER");
    assert_eq!(
        stored("rtk")["ntrip"]["password"],
        SECRETS[2],
        "the password is kept for its own caster"
    );

    let why = s.no(
        "edit_camera",
        json!({"name": "X", "url": format!("rtsp://a:{}@192.0.2.9/", SECRETS[4])}),
    );
    assert!(why.contains("password"), "{why}");
    s.ok("edit_camera", json!({"id": "c1", "url": "rtsp://192.0.2.99/live"}));
    let cam = stored("video")["streams"][0].clone();
    assert_eq!(
        (cam["name"].as_str(), cam["url"].as_str()),
        (Some("Nose"), Some("rtsp://192.0.2.99/live"))
    );
    assert_ne!(cam["password"], SECRETS[1]);
    let new = s.ok("edit_camera", json!({"name": "Tail", "url": "rtsp://192.0.2.10/a"}));
    s.ok("edit_camera", json!({"id": new["id"], "remove": true}));
    s.no("edit_camera", json!({"id": new["id"], "remove": true}));
}

#[test]
fn an_offline_map_is_measured_downloaded_renamed_and_deleted() {
    let s = Station::start("mcp-maps");
    let place = json!({"lat": 48.1, "lon": 11.6});
    let why = s.no(
        "download_offline_map",
        json!({"place": place, "radius_m": 50000, "max_zoom": 17}),
    );
    assert!(why.contains("tiles"), "{why}");
    s.no("download_offline_map", json!({"place": place, "layer": "nope"}));
    s.no("download_offline_map", json!({"place": {"lat": 95, "lon": 0}}));
    let got = s.ok(
        "download_offline_map",
        json!({"place": place, "radius_m": 300, "min_zoom": 14, "max_zoom": 15, "name": "Field", "terrain": false}),
    );
    assert!(got["tiles"].as_i64().unwrap() > 0);
    let id = got["id"].as_str().unwrap().to_string();
    let named = |n: &str| {
        let all = s.ok("list_offline_maps", json!({}));
        all["areas"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == id.as_str() && a["name"] == n)
    };
    assert!(named("Field"));
    s.ok(
        "edit_offline_map",
        json!({"id": id, "action": "rename", "name": "Airfield"}),
    );
    assert!(named("Airfield"));
    s.ok("edit_offline_map", json!({"id": id, "action": "delete"}));
    assert!(!named("Airfield"));
    s.no("edit_offline_map", json!({"id": id, "action": "delete"}));
}

#[test]
fn a_command_goes_to_a_saved_computer_only_and_nothing_hides_in_it() {
    let s = Station::start("mcp-ssh");
    for args in [
        json!({"connection": "192.0.2.7", "command": "ls"}),
        json!({"connection": "ann@192.0.2.7", "command": "ls"}),
        json!({"connection": "Pi", "command": "ls\nrm -r x"}),
        json!({"connection": "Pi", "command": "ls\u{202e}"}),
        json!({"connection": "Pi", "command": "x".repeat(401)}),
        json!({"connection": "Pi", "command": "ls", "directory": "a\nb"}),
        json!({"connection": "Pi", "command": "ls", "power": "reboot"}),
        json!({"connection": "Pi"}),
    ] {
        s.no("run_companion_command", args);
    }
}

#[test]
fn the_operator_reads_what_would_change_before_it_does() {
    let s = Station::start("mcp-asks");
    let patch = json!({"confirm": {"settings": true, "maps": true, "shell": true, "motors": true}});
    s.core
        .internal_call("POST", "/api/mcp/settings", patch.as_object().cloned());
    let window = json!({"id": "test-window", "tools": []});
    s.core
        .internal_call("POST", "/api/mcp/window", window.as_object().cloned());
    let asked = |tool: &str, args: Value| {
        s.events.lock().unwrap().clear();
        std::thread::scope(|t| {
            let call = t.spawn(|| s.call(tool, args));
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let q = loop {
                let q = s
                    .events
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|e| e["type"] == "confirm")
                    .cloned();
                if let Some(q) = q {
                    break q;
                }
                assert!(std::time::Instant::now() < until, "{tool} was not asked about");
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            let body = json!({"id": q["id"], "allow": false});
            s.core
                .internal_call("POST", "/api/mcp/confirm", body.as_object().cloned());
            assert!(call.join().unwrap().0, "{tool} was refused");
            q["summary"].as_str().unwrap().to_string()
        })
    };
    assert_eq!(
        asked("change_setting", json!({"name": "ui.units.length", "value": "m"})),
        "change \u{201c}Unit of altitudes and lengths\u{201d} from ft to m"
    );
    assert_eq!(s.setting("ui.units.length"), "ft");
    let command = format!("echo {}", "y".repeat(390));
    assert_eq!(
        asked(
            "run_companion_command",
            json!({"connection": "Pi", "command": command, "directory": "/srv"})
        ),
        format!("run on Pi (ann@192.0.2.7) in /srv: {command}")
    );
    assert_eq!(
        asked(
            "run_companion_command",
            json!({"connection": "Pi", "power": "shutdown"})
        ),
        "shut down the companion computer Pi (ann@192.0.2.7)"
    );
    assert_eq!(
        asked("test_motor", json!({"motor": 3, "throttle_percent": 12, "seconds": 1})),
        "spin motor 3 at 12 percent for 1 s. Are the propellers off?"
    );
    assert!(asked(
        "download_offline_map",
        json!({"place": {"lat": 48.1, "lon": 11.6}, "radius_m": 500, "max_zoom": 14})
    )
    .contains(" map tiles of "));
    // What cannot be done is said at once, without a question.
    s.events.lock().unwrap().clear();
    s.no("change_setting", json!({"name": "ui.scale", "value": 7}));
    s.no(
        "run_companion_command",
        json!({"connection": "nobody", "command": "ls"}),
    );
    s.no("test_motor", json!({"motor": 99}));
    assert!(s.events.lock().unwrap().iter().all(|e| e["type"] != "confirm"));
}

#[test]
fn all_the_tools_together_stay_within_what_providers_take() {
    // Chat servers refuse a request with more than 128 tools, and plugins add theirs.
    let n = corvus_core::mcp::tools::builtin().len();
    assert!(n <= 122, "{n} tools");
}
