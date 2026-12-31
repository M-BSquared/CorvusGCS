//! The vehicle area of the core: the main MAVLink link, the vehicle list around
//! it, and the routes that talk to them (`routes/fleet.py`, `routes/geofence.py`
//! and `routes/mission.py`).
//!
//! The module makes the main [`Bridge`] on the core's own state store and the
//! [`Fleet`] around it, and publishes both as [`VehicleService`]. It does not
//! open the link: that is the LINK tab's connect and auto connect, which come
//! with the rest of `routes/vehicle.py`. A request that names `vehicle`
//! (`<link>:<system id>`) acts on that vehicle's bridge and store, as
//! `targets_vehicle` does in Python.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::autoconnect::{AutoConnectWatcher, SessionState, StartupOptions, WatcherConfig};
use crate::bridge::{Bridge, BridgeConfig};
use crate::core::Core;
use crate::dialect::Action;
use crate::fleet::{coerce_config, parse_vehicle_key, Fleet, FleetBridge, FleetStore, MAIN_LINK};
use crate::forwarder::{
    parse_target, Forwarder, ForwarderConfig, TargetTransport, DEFAULT_HOST, DEFAULT_LISTEN_HOST, DEFAULT_LISTEN_PORT,
    DEFAULT_PORT, DEFAULT_TCP_LISTEN_HOST,
};
use crate::geofence;
use crate::hub::StoreHub;
use crate::mission;
use crate::module::{Module, Registry};
use crate::protocol::common::{TAKEOFF_ALTITUDE_MAX_M, TAKEOFF_ALTITUDE_MIN_M, VELOCITY_MAX_MS, YAW_RATE_MAX_DEG_S};
use crate::protocol::missions::FLY_TO_MAX_POINTS;
use crate::request::Request;
use crate::response::Response;
use crate::store::VehicleStateStore;
use crate::Topic;

/// One link's bridge and the store it fills.
#[derive(Clone)]
pub struct Handles {
    pub bridge: Bridge,
    pub store: Arc<VehicleStateStore>,
}

/// The vehicle list and the concrete bridge and store of every link.
pub struct VehicleService {
    pub fleet: Arc<Fleet>,
    /// What auto connect decided and what the operator chose by hand.
    pub session: Arc<SessionState>,
    links: Arc<Mutex<HashMap<String, Handles>>>,
    /// The readers of the shell, moved along when another vehicle is flown.
    shells: ShellWatchers,
    watcher: Mutex<Option<Arc<AutoConnectWatcher>>>,
    /// The second station forwarder of the main link, when the config has one on.
    forwarder: Mutex<Option<Arc<Forwarder>>>,
    /// Stop old, start new: two overlapping changes must not both bind one port.
    forward_lock: Mutex<()>,
}

type ShellWatchers = Arc<Mutex<HashMap<u64, Arc<ShellWatch>>>>;

/// One reader of the shell topic and the bridge it listens to. What it types
/// goes to the vehicle being flown, so what it reads has to come from there.
struct ShellWatch {
    sink: crate::buffer::Sink<Value>,
    bound: Mutex<(Bridge, crate::protocol::shell::SubId)>,
}

impl ShellWatch {
    fn listen(sink: &crate::buffer::Sink<Value>, bridge: &Bridge) -> (crate::protocol::shell::SubId, Value) {
        let out = sink.clone();
        let (id, backlog) = bridge
            .engines()
            .shell
            .add_sub(move |text: &str| out.put_fifo(json!({"text": text})));
        (id, json!({"text": backlog, "replay": true}))
    }

    fn follow(&self, bridge: &Bridge) {
        let mut bound = lock(&self.bound);
        if bound.0.same_as(bridge) {
            return;
        }
        let shell = &bound.0.engines().shell;
        shell.remove_sub(bound.1);
        if shell.active() && !shell.watched() {
            bound.0.shell_stop();
        }
        let (id, replay) = ShellWatch::listen(&self.sink, bridge);
        self.sink.put_fifo(replay);
        *bound = (bridge.clone(), id);
    }
}

impl VehicleService {
    /// Hands every link's bridge the battery estimator settings and the Remote ID
    /// identity of the config, so a change takes effect now and not at the next
    /// launch: an operator who has just corrected a serial number is standing
    /// beside an aircraft that is still broadcasting the old one.
    pub fn apply_station_settings(&self, cfg: &crate::config::CorvusConfig) {
        let battery = cfg.block("battery").map(|b| Value::Object(b.clone()));
        let identity = cfg.block("remote_id").map(|b| Value::Object(b.clone()));
        for h in lock(&self.links).values() {
            h.bridge.set_battery_settings(battery.as_ref());
            h.bridge.set_remote_id(identity.as_ref());
        }
    }

    /// The handles of link `link_id` while the fleet still has it.
    pub fn handles(&self, link_id: &str) -> Option<Handles> {
        self.fleet.link(link_id)?;
        lock(&self.links).get(link_id).cloned()
    }

    /// The handles of the link being flown.
    pub fn active(&self) -> Handles {
        let id = self.fleet.active_link().id.clone();
        self.handles(&id)
            .or_else(|| lock(&self.links).get(MAIN_LINK).cloned())
            .expect("the main link has handles")
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How the vehicle area starts.
#[derive(Debug, Clone, Default)]
pub struct VehicleOptions {
    /// Open the main link at start (the way `serve.py` does) and run the auto
    /// connect watcher. Off, the link waits for `POST /api/mavlink/connect`.
    pub autostart: bool,
    /// A connection string from the command line, which outranks everything.
    pub connection: Option<String>,
}

pub struct VehicleModule {
    options: VehicleOptions,
}

impl VehicleModule {
    pub fn new() -> VehicleModule {
        VehicleModule {
            options: VehicleOptions::default(),
        }
    }

    pub fn with_options(options: VehicleOptions) -> VehicleModule {
        VehicleModule { options }
    }
}

impl Default for VehicleModule {
    fn default() -> Self {
        VehicleModule::new()
    }
}

impl Module for VehicleModule {
    fn name(&self) -> &'static str {
        "vehicle"
    }

    fn register(&self, reg: &mut Registry) {
        reg.config_block("fleet", |v| coerce_config(v).and_then(|c| c.as_object().cloned()));
        reg.topic(Topic::new("fleet", 1, |core, sink, _job| {
            let Some(svc) = core.service::<VehicleService>() else {
                return crate::Binding::none();
            };
            let id = svc
                .fleet
                .add_listener(Arc::new(move |snapshot: &Value| sink.put_latest(snapshot.clone())));
            let fleet = Arc::clone(&svc.fleet);
            crate::Binding {
                unbind: Box::new(move || fleet.remove_listener(id)),
                initial: Some(svc.fleet.snapshot()),
            }
        }));
        // The MAVLink shell's output as it arrives: first what it printed so
        // far, marked `replay`, so a reader that connects late (or again)
        // draws the session once.
        reg.topic(Topic::new("shell", SHELL_SSE_CAPACITY, |core, sink, _job| {
            let Some(svc) = core.service::<VehicleService>() else {
                return crate::Binding::none();
            };
            let bridge = svc.active().bridge;
            let (sub, initial) = ShellWatch::listen(&sink, &bridge);
            let watch = Arc::new(ShellWatch {
                sink,
                bound: Mutex::new((bridge, sub)),
            });
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let key = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            lock(&svc.shells).insert(key, Arc::clone(&watch));
            // The vehicle may have been changed between the two lines above.
            watch.follow(&svc.active().bridge);
            crate::Binding {
                unbind: Box::new(move || {
                    lock(&svc.shells).remove(&key);
                    let bound = lock(&watch.bound);
                    bound.0.engines().shell.remove_sub(bound.1);
                }),
                initial: Some(initial),
            }
        }));
        reg.config_block("battery", crate::battery::coerce_settings);
        reg.config_block("remote_id", |v| {
            v.as_object()?;
            crate::protocol::remote_id::settings(Some(v))
                .to_json()
                .as_object()
                .cloned()
        });
        reg.on_config(|core, cfg| {
            if let Some(svc) = core.service::<VehicleService>() {
                svc.apply_station_settings(cfg);
                svc.session.apply_config(cfg.block("autoconnect"));
                svc.active().store.update([("link_auto", svc.session.as_value())]);
            }
        });
        reg.get("/api/mavlink/modes", api_mavlink_modes);
        reg.get("/api/mavlink/capabilities", api_mavlink_capabilities);
        reg.get("/api/mavlink/serial-ports", api_mavlink_serial_ports);
        reg.get("/api/mavlink/auto", api_mavlink_auto);
        reg.post("/api/mavlink/connect", api_mavlink_connect);
        reg.post("/api/mavlink/disconnect", api_mavlink_disconnect);
        reg.post("/api/mavlink/arm", api_mavlink_arm);
        reg.post("/api/mavlink/mode", api_mavlink_mode);
        reg.post("/api/mavlink/takeoff", api_mavlink_takeoff);
        reg.post("/api/mavlink/land", api_mavlink_land);
        reg.post("/api/mavlink/rtl", api_mavlink_rtl);
        reg.post("/api/mavlink/reboot", api_mavlink_reboot);
        reg.post("/api/mavlink/shell/send", api_mavlink_shell_send);
        reg.post("/api/mavlink/shell/run", api_mavlink_shell_run);
        reg.post("/api/mavlink/shell/close", api_mavlink_shell_close);
        reg.post("/api/mavlink/manual", api_mavlink_manual);
        reg.post("/api/mavlink/sethome", api_mavlink_sethome);
        reg.post("/api/mavlink/gotopoints", api_mavlink_gotopoints);
        reg.post("/api/mavlink/hold", api_mavlink_hold);
        reg.post("/api/mavlink/command", api_mavlink_command);
        reg.post("/api/mavlink/velocity", api_mavlink_velocity);
        reg.post("/api/motors/test", api_motors_test);
        reg.post("/api/motors/test/stop", api_motors_test_stop);
        reg.post("/api/rangefinder/stream", api_rangefinder_stream);
        reg.post("/api/rc/stream", api_rc_stream);
        reg.get("/api/forwarding", api_forwarding_status);
        reg.post("/api/forwarding", api_forwarding_set);
        reg.get("/api/mission/return", api_mission_return);
        reg.get("/api/mavlink/scope", api_mavlink_scope);
        reg.post("/api/mavlink/scope/clear", api_mavlink_scope_clear);
        reg.get("/api/fleet", api_fleet);
        reg.post("/api/fleet/select", api_fleet_select);
        reg.post("/api/fleet/vehicle", api_fleet_vehicle);
        reg.post("/api/fleet/links/add", api_fleet_link_add);
        reg.post("/api/fleet/links/remove", api_fleet_link_remove);
        reg.post("/api/fleet/vehicle/remove", api_fleet_vehicle_remove);
        reg.get("/api/geofence", api_geofence);
        reg.post("/api/geofence/save", api_geofence_save);
        reg.post("/api/geofence/upload", api_geofence_upload);
        reg.post("/api/geofence/clear", api_geofence_clear);
        reg.post("/api/geofence/read", api_geofence_read);
        reg.post("/api/mission/upload", api_mission_upload);
        reg.post("/api/mission/start", api_mission_start);
        reg.post("/api/mission/clear", api_mission_clear);
        reg.post("/api/mission/download", api_mission_download);
        reg.get("/api/mission/plans", api_mission_plans);
        reg.post("/api/mission/plans/save", api_mission_plans_save);
        reg.post("/api/mission/plans/load", api_mission_plans_load);
        reg.post("/api/mission/plans/remove", api_mission_plans_remove);
    }

    fn start(&self, core: &Core) -> std::io::Result<()> {
        let settings = core.settings();
        let config = settings.get();
        let store = core.store();
        let tlog_dir = config.str_field("tlog_dir").trim();
        let log_dir = if tlog_dir.is_empty() {
            core.paths().join("logs")
        } else {
            crate::paths::expand_home(tlog_dir)
        };
        let main = Bridge::new(
            Arc::clone(&store),
            BridgeConfig::new(config.mavlink_connection(), log_dir.clone()),
        );
        let links: Arc<Mutex<HashMap<String, Handles>>> = Arc::default();
        lock(&links).insert(
            MAIN_LINK.into(),
            Handles {
                bridge: main.clone(),
                store: Arc::clone(&store),
            },
        );

        let pending: Arc<Mutex<Option<Arc<VehicleStateStore>>>> = Arc::default();
        let (factory_links, factory_pending) = (Arc::clone(&links), Arc::clone(&pending));
        let factory_settings = Arc::clone(&settings);
        let bridge_factory: crate::fleet::BridgeFactory = Box::new(move |link_id, _store, connection| {
            let extra = lock(&factory_pending).take().ok_or("no store for the link")?;
            let mut cfg = BridgeConfig::new(connection, log_dir.clone());
            cfg.link_id = link_id.to_string();
            let bridge = Bridge::new(Arc::clone(&extra), cfg);
            let station = factory_settings.get();
            bridge.set_battery_settings(station.block("battery").map(|b| Value::Object(b.clone())).as_ref());
            bridge.set_remote_id(station.block("remote_id").map(|b| Value::Object(b.clone())).as_ref());
            lock(&factory_links).insert(
                link_id.to_string(),
                Handles {
                    bridge: bridge.clone(),
                    store: extra,
                },
            );
            Ok(Arc::new(bridge) as Arc<dyn FleetBridge>)
        });
        let store_factory: crate::fleet::StoreFactory = Box::new(move || {
            let extra = Arc::new(VehicleStateStore::new());
            *lock(&pending) = Some(Arc::clone(&extra));
            extra as Arc<dyn FleetStore>
        });
        let persist_settings = Arc::clone(&settings);
        let persist: crate::fleet::Persist = Box::new(move |block| {
            let _ = persist_settings.update_quiet(|cfg| cfg.set("fleet", block));
        });
        let fleet = Fleet::new(Arc::new(main) as Arc<dyn FleetBridge>, store as Arc<dyn FleetStore>)
            .with_factories(bridge_factory, store_factory)
            .with_persist(persist);

        let shells: ShellWatchers = Arc::default();
        if let Some(hub) = core.service::<StoreHub>() {
            let hook_shells = Arc::clone(&shells);
            let hook_links = Arc::clone(&links);
            let hook_hub = Arc::clone(&hub);
            fleet.set_switch_hook(Box::new(move |link| {
                let Some(handles) = lock(&hook_links).get(&link.id).cloned() else {
                    return;
                };
                hook_hub.set_current(Arc::clone(&handles.store));
                let watching: Vec<Arc<ShellWatch>> = lock(&hook_shells).values().cloned().collect();
                for watch in watching {
                    watch.follow(&handles.bridge);
                }
            }));
        }
        fleet.load(&config.block("fleet").map_or(Value::Null, |b| Value::Object(b.clone())));
        let fleet = Arc::new(fleet);
        let session = Arc::new(SessionState::new());
        session.apply_config(config.block("autoconnect"));
        let service = Arc::new(VehicleService {
            fleet: Arc::clone(&fleet),
            session: Arc::clone(&session),
            links,
            shells,
            watcher: Mutex::new(None),
            forwarder: Mutex::new(None),
            forward_lock: Mutex::new(()),
        });
        service.apply_station_settings(&config);
        if let Some(main) = service.handles(MAIN_LINK) {
            *lock(&service.forwarder) = build_forwarder(&main.bridge, config.block("forwarding"));
        }
        if let Some(hub) = core.service::<StoreHub>() {
            let svc = Arc::clone(&service);
            hub.set_resolver(Arc::new(move |_core, key| vehicle_target(&svc, key).map(|h| h.store)));
        }
        core.insert_service(Arc::clone(&service));
        fleet.start();
        if self.options.autostart {
            let main = service.handles(MAIN_LINK).expect("the main link has handles");
            let validator = |c: &str| crate::bridge::validate_connection(c);
            let configured = config.mavlink_connection();
            let explicit = (configured != crate::config::DEFAULT_MAVLINK_CONNECTION).then_some(configured);
            let mut should_start = true;
            if let Some(cli) = self.options.connection.as_deref() {
                let decision = crate::autoconnect::resolve_startup_connection(
                    Some(cli),
                    explicit,
                    &[],
                    &StartupOptions {
                        validator: Some(&validator),
                        ..StartupOptions::default()
                    },
                );
                let _ = main.bridge.set_connection(&decision.connection_string);
                session.note_decision(decision.reason, &decision.connection_string);
            } else if !session.enabled() {
                if let Some(conn) = explicit.filter(|c| validator(c).is_ok()) {
                    let _ = main.bridge.set_connection(conn);
                    session.note_decision(crate::autoconnect::REASON_CONFIGURED, conn);
                } else {
                    session.note_decision(crate::autoconnect::REASON_NO_CANDIDATE, "");
                    should_start = false;
                }
            } else {
                let ports = crate::autoconnect::classify_ports(&crate::serial_ports::list_serial_ports());
                let udp_fallback = config
                    .block("autoconnect")
                    .and_then(|b| b.get("udp_fallback"))
                    .is_none_or(|v| v.as_bool().unwrap_or(true));
                let decision = crate::autoconnect::resolve_startup_connection(
                    None,
                    explicit,
                    &ports,
                    &StartupOptions {
                        usb_enabled: session.usb(),
                        sik_enabled: session.sik(),
                        udp_fallback_enabled: udp_fallback,
                        validator: Some(&validator),
                        ..StartupOptions::default()
                    },
                );
                if explicit.is_none() && !udp_fallback && decision.reason == crate::autoconnect::REASON_DEFAULT_FALLBACK
                {
                    session.note_decision(crate::autoconnect::REASON_NO_CANDIDATE, "");
                    should_start = false;
                } else {
                    let _ = main.bridge.set_connection(&decision.connection_string);
                    session.note_decision(decision.reason, &decision.connection_string);
                }
            }
            main.store.update([("link_auto", session.as_value())]);
            if should_start {
                main.bridge.start();
            }
            let busy_fleet = Arc::clone(&fleet);
            let watcher = Arc::new(AutoConnectWatcher::new(
                Arc::new(main.bridge.clone()),
                Arc::clone(&main.store) as Arc<dyn crate::autoconnect::AutoStore>,
                Arc::clone(&session),
                Arc::new(crate::serial_ports::list_serial_ports),
                Arc::new(move || busy_fleet.extra_serial_devices()),
                WatcherConfig::default(),
            ));
            watcher.start();
            *lock(&service.watcher) = Some(watcher);
        }
        Ok(())
    }

    fn stop(&self, core: &Core) {
        if let Some(svc) = core.service::<VehicleService>() {
            if let Some(watcher) = lock(&svc.watcher).take() {
                watcher.stop();
            }
            svc.fleet.stop();
            if let Some(main) = svc.handles(MAIN_LINK) {
                if let Some(fwd) = lock(&svc.forwarder).take() {
                    Forwarder::detach(&main.bridge);
                    fwd.stop();
                }
                main.bridge.stop();
            }
        }
    }
}

// ---------------------------------------------------------------- helpers

/// Shell output chunks buffered for a slow reader of the `shell` topic.
const SHELL_SSE_CAPACITY: usize = 512;

fn service(core: &Core) -> Option<Arc<VehicleService>> {
    core.service::<VehicleService>()
}

fn unavailable(what: &str) -> Response {
    Response::not_ok(503, what)
}

/// The bridge and store that fly vehicle `key`, or the refusal: 400 for an id
/// that is not one, 409 for a vehicle whose link is closed or flies another
/// system, 503 while its link has lost it.
fn vehicle_target(svc: &VehicleService, key: &str) -> Result<Handles, Response> {
    let Some((link_id, system_id)) = parse_vehicle_key(key) else {
        return Err(Response::not_ok(400, "unknown vehicle"));
    };
    let Some(handles) = svc.handles(&link_id) else {
        return Err(Response::not_ok(409, "that vehicle's link is not open"));
    };
    match FleetBridge::controlled_system(&handles.bridge) {
        Some(c) if c != system_id => Err(Response::not_ok(409, &format!("this link flies system {c}"))),
        Some(_) => Ok(handles),
        None => Err(Response::not_ok(503, "that vehicle is not connected")),
    }
}

/// The vehicle a request acts on: the one it names (`vehicle` in the body or
/// the query), else the one being flown.
pub(crate) fn target_of(svc: &VehicleService, req: &Request) -> Result<Handles, Response> {
    let named = req
        .payload()
        .get("vehicle")
        .cloned()
        .or_else(|| req.query.get("vehicle").map(|s| json!(s)));
    match named {
        None | Some(Value::Null) => Ok(svc.active()),
        Some(Value::String(s)) if s.is_empty() => Ok(svc.active()),
        Some(Value::String(s)) => vehicle_target(svc, &s),
        Some(_) => Err(Response::not_ok(400, "unknown vehicle")),
    }
}

fn str_of<'a>(payload: &'a Map<String, Value>, key: &str) -> &'a str {
    payload.get(key).and_then(Value::as_str).unwrap_or("\u{0}not a string")
}

fn is_text(payload: &Map<String, Value>, key: &str) -> bool {
    payload.get(key).is_some_and(Value::is_string)
}

// ------------------------------------------------------------- the fleet

fn api_fleet(core: &Core, _req: &Request) -> Response {
    match service(core) {
        Some(svc) => Response::json(svc.fleet.snapshot()),
        None => {
            Response::json(json!({"active": "", "active_link": "main", "links": [], "vehicles": [], "palette": []}))
        }
    }
}

fn fleet_of(core: &Core, what: &str) -> Result<Arc<VehicleService>, Response> {
    service(core).ok_or_else(|| unavailable(what))
}

fn api_fleet_select(core: &Core, req: &Request) -> Response {
    let svc = match fleet_of(core, "only one vehicle is supported here") {
        Ok(s) => s,
        Err(r) => return r,
    };
    let id = if is_text(req.payload(), "id") {
        str_of(req.payload(), "id")
    } else {
        "\u{0}"
    };
    let error = svc.fleet.select(id);
    if !error.is_empty() {
        return Response::not_ok(400, &error);
    }
    Response::json(json!({"ok": true, "fleet": svc.fleet.snapshot()}))
}

fn api_fleet_vehicle(core: &Core, req: &Request) -> Response {
    let svc = match fleet_of(core, "only one vehicle is supported here") {
        Ok(s) => s,
        Err(r) => return r,
    };
    let payload = req.payload();
    let (name, color) = (payload.get("name"), payload.get("color"));
    if name.is_some_and(|v| !v.is_null() && !v.is_string()) {
        return Response::not_ok(400, "name must be text");
    }
    if color.is_some_and(|v| !v.is_null() && !v.is_string()) {
        return Response::not_ok(400, "colour must be #RRGGBB");
    }
    let id = if is_text(payload, "id") {
        str_of(payload, "id")
    } else {
        "\u{0}"
    };
    let error = svc.fleet.set_meta(id, name, color);
    if !error.is_empty() {
        return Response::not_ok(400, &error);
    }
    Response::json(json!({"ok": true, "fleet": svc.fleet.snapshot()}))
}

fn api_fleet_link_add(core: &Core, req: &Request) -> Response {
    let svc = match fleet_of(core, "only one link is supported here") {
        Ok(s) => s,
        Err(r) => return r,
    };
    let connection = req.payload().get("connection").and_then(Value::as_str);
    let (id, error) = match connection {
        Some(c) => svc.fleet.add_link(c),
        None => (None, "connection must be a non-empty string".to_string()),
    };
    match id {
        Some(id) => Response::json(json!({"ok": true, "id": id, "fleet": svc.fleet.snapshot()})),
        None => Response::not_ok(400, &error),
    }
}

fn api_fleet_link_remove(core: &Core, req: &Request) -> Response {
    let svc = match fleet_of(core, "only one link is supported here") {
        Ok(s) => s,
        Err(r) => return r,
    };
    let id = if is_text(req.payload(), "id") {
        str_of(req.payload(), "id")
    } else {
        "\u{0}"
    };
    let error = svc.fleet.remove_link(id);
    if !error.is_empty() {
        return Response::not_ok(400, &error);
    }
    Response::json(json!({"ok": true, "fleet": svc.fleet.snapshot()}))
}

fn api_fleet_vehicle_remove(core: &Core, req: &Request) -> Response {
    let svc = match fleet_of(core, "only one vehicle is supported here") {
        Ok(s) => s,
        Err(r) => return r,
    };
    let payload = req.payload();
    let confirm = match payload.get("confirm_armed") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Response::not_ok(400, "confirm_armed must be true or false"),
    };
    let key = if is_text(payload, "id") {
        str_of(payload, "id")
    } else {
        "\u{0}"
    };
    let main = key.starts_with("main:");
    let _dial = main.then(|| svc.session.hold_dial());
    let before = main.then(|| svc.session.mark_manual(true));
    let (error, status) = svc.fleet.remove_vehicle(key, confirm);
    if !error.is_empty() {
        if let Some(before) = before {
            svc.session.mark_manual(before);
        }
        return Response::not_ok(status, &error);
    }
    if main {
        note_manual_link(&svc, "");
    }
    Response::json(json!({"ok": true, "fleet": svc.fleet.snapshot()}))
}

// ------------------------------------------------------------- geofence

fn geofence_file(core: &Core) -> std::path::PathBuf {
    let config = core.settings().path().to_path_buf();
    let directory = std::fs::canonicalize(config.parent().unwrap_or(std::path::Path::new(".")))
        .unwrap_or_else(|_| config.parent().map(std::path::Path::to_path_buf).unwrap_or_default());
    directory.join(geofence::FILE_NAME)
}

/// The link a geofence request acts on: the vehicle it names, else the one
/// being flown. None without a vehicle service; the refusal for a bad name.
fn fence_target(core: &Core, req: &Request) -> Result<Option<Handles>, Response> {
    match service(core) {
        Some(svc) => target_of(&svc, req).map(Some),
        None => Ok(None),
    }
}

/// A corner as the vehicle stores it: degrees in steps of 1e-7.
fn on_the_wire(polygon: &[(f64, f64)]) -> Vec<(i64, i64)> {
    polygon
        .iter()
        .map(|(lon, lat)| ((lon * 1e7).round() as i64, (lat * 1e7).round() as i64))
        .collect()
}

fn stored_polygon(stored: &Value) -> Vec<(f64, f64)> {
    stored["polygon"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| (p[0].as_f64().unwrap_or(0.0), p[1].as_f64().unwrap_or(0.0)))
                .collect()
        })
        .unwrap_or_default()
}

fn geofence_payload(target: Option<&Handles>, stored: &Value) -> Value {
    let on_vehicle = target.and_then(|t| t.bridge.vehicle_fence());
    let foreign = target.is_some_and(|t| t.bridge.vehicle_fence_foreign());
    let same = |p: &Vec<(f64, f64)>| !foreign && on_the_wire(p) == on_the_wire(&stored_polygon(stored));
    json!({
        "ok": true,
        "polygon": stored["polygon"],
        "show_on_map": stored["show_on_map"],
        "on_vehicle": on_vehicle.as_ref().map_or(Value::Null, |p| json!(same(p))),
        "vehicle_has_fence": on_vehicle.as_ref().map_or(Value::Null, |p| json!(!p.is_empty())),
        "max_vertices": geofence::MAX_VERTICES,
    })
}

fn api_geofence(core: &Core, req: &Request) -> Response {
    let target = match fence_target(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let stored = geofence::load(&geofence_file(core));
    Response::json(geofence_payload(target.as_ref(), &stored))
}

fn api_geofence_save(core: &Core, req: &Request) -> Response {
    let target = match fence_target(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let payload = req.payload();
    let path = geofence_file(core);
    let mut stored = geofence::load(&path);
    if let Some(raw) = payload.get("polygon") {
        match geofence::validate_polygon(raw) {
            Ok(polygon) => {
                stored["polygon"] = Value::Array(polygon.iter().map(|(lon, lat)| json!([lon, lat])).collect());
            }
            Err(why) => return Response::not_ok(400, &why),
        }
    }
    if let Some(show) = payload.get("show_on_map") {
        let Some(show) = show.as_bool() else {
            return Response::not_ok(400, "show_on_map must be true or false");
        };
        stored["show_on_map"] = json!(show);
    }
    if let Err(e) = geofence::save(&stored, &path) {
        return Response::not_ok(500, &format!("could not save: {e}"));
    }
    Response::json(geofence_payload(target.as_ref(), &stored))
}

/// Why the bridge refused, with the status that says whose fault: 503 for a
/// link that is not there, 409 for a vehicle that answered and said no.
fn mission_failure(bridge: &Bridge, fallback: &str) -> Response {
    let error = bridge.last_error();
    let error = if error.is_empty() { fallback.to_string() } else { error };
    let status = if error.contains("DISCONNECTED") { 503 } else { 409 };
    Response::not_ok(status, &error)
}

fn api_geofence_upload(core: &Core, req: &Request) -> Response {
    let stored = geofence::load(&geofence_file(core));
    let polygon = stored_polygon(&stored);
    if polygon.is_empty() {
        return Response::not_ok(400, "no area has been drawn");
    }
    let target = match fence_target(core, req) {
        Ok(Some(t)) => t,
        Ok(None) => return unavailable("not connected"),
        Err(r) => return r,
    };
    if !target.bridge.upload_fence(&polygon) {
        return mission_failure(&target.bridge, "geofence upload failed");
    }
    Response::json(geofence_payload(Some(&target), &stored))
}

fn api_geofence_clear(core: &Core, req: &Request) -> Response {
    let target = match fence_target(core, req) {
        Ok(Some(t)) => t,
        Ok(None) => return unavailable("not connected"),
        Err(r) => return r,
    };
    if !target.bridge.clear_fence() {
        return mission_failure(&target.bridge, "geofence clear failed");
    }
    Response::json(geofence_payload(Some(&target), &geofence::load(&geofence_file(core))))
}

/// Asks the vehicle which fence it holds: after a reconnect, or when another
/// station put one there, this station does not know.
fn api_geofence_read(core: &Core, req: &Request) -> Response {
    let target = match fence_target(core, req) {
        Ok(Some(t)) => t,
        Ok(None) => return unavailable("not connected"),
        Err(r) => return r,
    };
    let Some(corners) = target.bridge.download_fence() else {
        return mission_failure(&target.bridge, "geofence download failed");
    };
    let mut out = geofence_payload(Some(&target), &geofence::load(&geofence_file(core)));
    out["vehicle_polygon"] = if target.bridge.vehicle_fence_foreign() {
        Value::Null
    } else {
        Value::Array(corners.iter().map(|(lon, lat)| json!([lon, lat])).collect())
    };
    Response::json(out)
}

// -------------------------------------------------------------- missions

fn missions_dir(core: &Core) -> std::path::PathBuf {
    let config = core.settings().get();
    let configured = config.str_field("missions_dir").trim().to_string();
    let expanded = crate::paths::expand_home(&configured).to_string_lossy().into_owned();
    mission::missions_dir(&expanded, core.paths())
}

fn api_mission_upload(core: &Core, req: &Request) -> Response {
    let (_svc, handles) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let payload = req.payload();
    let plan = match mission::validate_plan(payload.get("plan").unwrap_or(&Value::Null)) {
        Ok(plan) => plan,
        Err(why) => return Response::not_ok(400, &why),
    };
    if plan["items"].as_array().is_none_or(Vec::is_empty) {
        return Response::not_ok(400, "the mission is empty");
    }
    let start = match payload.get("start") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Response::not_ok(400, "start must be true or false"),
    };
    let bridge = &handles.bridge;
    // Before the upload, so a refusal never leaves half of the request done.
    if let Some(why) = start.then(|| bridge.refusal(Action::MissionStart)).flatten() {
        return Response::not_ok(409, why);
    }
    if plan.get("aircraft").and_then(Value::as_str) == Some(mission::GROUND_AIRCRAFT)
        && !crate::dialect::is_ground_vehicle(bridge.vehicle_type_id())
    {
        return Response::not_ok(
            409,
            "This plan is drawn for a rover or a boat. Its points are at ground level, so an aircraft would fly into the ground. Pick the aircraft in the planner and set the heights first.",
        );
    }
    let items = bridge.lower_mission_plan(&mission::plan_to_items(&plan));
    let mark = bridge.abort_mark();
    if !bridge.upload_mission_plan(&items) {
        return mission_failure(bridge, "mission upload failed");
    }
    let revision = handles.store.get("mission_revision").unwrap_or(Value::Null);
    if !start {
        return Response::json(json!({"ok": true, "items": items.len(), "started": false, "revision": revision}));
    }
    if !bridge.start_mission_since(items.len() as i64, mark) {
        return mission_failure(bridge, "mission start failed");
    }
    Response::json(json!({"ok": true, "items": items.len(), "started": true, "revision": revision}))
}

fn api_mission_start(core: &Core, req: &Request) -> Response {
    let (_svc, handles) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let count = match req.payload().get("items") {
        Some(Value::Number(n)) if n.as_i64().is_some_and(|c| c > 0) => n.as_i64().unwrap_or(0),
        _ => return Response::not_ok(400, "items must be a positive integer"),
    };
    if count > FLY_TO_MAX_POINTS as i64 {
        return Response::not_ok(400, &format!("items must be at most {FLY_TO_MAX_POINTS}"));
    }
    if !handles.bridge.start_mission(count) {
        return mission_failure(&handles.bridge, "mission start failed");
    }
    Response::json(json!({"ok": true}))
}

fn api_mission_clear(core: &Core, req: &Request) -> Response {
    let (_svc, handles) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    if !handles.bridge.clear_mission() {
        return mission_failure(&handles.bridge, "mission clear failed");
    }
    Response::json(json!({"ok": true}))
}

fn api_mission_download(core: &Core, req: &Request) -> Response {
    let Some(svc) = service(core) else {
        return unavailable("not connected");
    };
    let bridge = match target_of(&svc, req) {
        Ok(t) => t.bridge,
        Err(r) => return r,
    };
    let Some(result) = bridge.download_mission() else {
        return mission_failure(&bridge, "mission download failed");
    };
    let mut out = result.as_object().cloned().unwrap_or_default();
    out.insert("ok".into(), json!(true));
    Response::json(Value::Object(out))
}

fn api_mission_plans(core: &Core, _req: &Request) -> Response {
    let directory = missions_dir(core);
    Response::json(json!({"dir": directory.to_string_lossy(), "plans": mission::list_plans(&directory)}))
}

fn api_mission_plans_save(core: &Core, req: &Request) -> Response {
    let payload = req.payload();
    let plan = match mission::validate_plan(payload.get("plan").unwrap_or(&Value::Null)) {
        Ok(plan) => plan,
        Err(why) => return Response::not_ok(400, &why),
    };
    let mut name = mission::safe_plan_name(payload.get("name").unwrap_or(&Value::Null));
    if name.is_empty() {
        name = plan["name"].as_str().unwrap_or("").to_string();
    }
    if name.is_empty() {
        return Response::not_ok(400, "a mission needs a name");
    }
    let directory = missions_dir(core);
    match mission::write_plan(&directory, &name, &plan) {
        Ok(stored) => Response::json(json!({"ok": true, "name": stored, "dir": directory.to_string_lossy()})),
        Err(e) => Response::not_ok(500, &format!("could not save: {e}")),
    }
}

fn api_mission_plans_load(core: &Core, req: &Request) -> Response {
    let name = mission::safe_plan_name(req.payload().get("name").unwrap_or(&Value::Null));
    if name.is_empty() {
        return Response::not_ok(400, "name must be a mission name");
    }
    match mission::read_plan(&missions_dir(core), &name) {
        Some(plan) => Response::json(json!({"ok": true, "name": name, "plan": plan})),
        None => Response::not_ok(
            404,
            &format!("no saved mission named {}", mission::py_repr(&json!(name))),
        ),
    }
}

fn api_mission_plans_remove(core: &Core, req: &Request) -> Response {
    let name = mission::safe_plan_name(req.payload().get("name").unwrap_or(&Value::Null));
    if name.is_empty() {
        return Response::not_ok(400, "name must be a mission name");
    }
    if !mission::remove_plan(&missions_dir(core), &name) {
        return Response::not_ok(500, "could not delete the mission");
    }
    Response::json(json!({"ok": true}))
}

// ------------------------------------------------- the link and its commands

/// Python's `float(value)` for the JSON values a body can hold.
fn py_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let t = s.trim().replace('_', "");
            match t.to_lowercase().trim_start_matches(['+', '-']) {
                "nan" | "nan " => Some(f64::NAN),
                "inf" | "infinity" => Some(if t.starts_with('-') {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                }),
                _ => t.parse::<f64>().ok(),
            }
        }
        _ => None,
    }
}

/// A JSON number that is not a bool and is finite.
fn finite_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        _ => None,
    }
}

fn target_service(core: &Core, req: &Request) -> Result<(Arc<VehicleService>, Handles), Response> {
    let Some(svc) = service(core) else {
        return Err(Response::not_ok(400, "not connected"));
    };
    let handles = target_of(&svc, req)?;
    Ok((svc, handles))
}

/// ok, or the bridge's reason: 503 when the link is down, 409 when the vehicle
/// or the station refused.
fn command_reply(bridge: &Bridge, ok: bool, fallback: &str, extra: Vec<(&str, Value)>) -> Response {
    if ok {
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        for (k, v) in extra {
            out.insert(k.into(), v);
        }
        return Response::json(Value::Object(out));
    }
    mission_failure(bridge, fallback)
}

fn api_mavlink_modes(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    Response::json(json!({"modes": h.bridge.available_modes(), "labels": h.bridge.mode_labels()}))
}

fn api_mavlink_capabilities(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    Response::json(h.bridge.capabilities())
}

fn api_mavlink_serial_ports(_core: &Core, _req: &Request) -> Response {
    let ports: Vec<Value> = crate::serial_ports::list_serial_ports()
        .into_iter()
        .map(|p| json!({"device": p.device, "description": p.description, "hwid": p.hwid}))
        .collect();
    Response::json(json!({"ports": ports}))
}

fn api_mavlink_auto(core: &Core, _req: &Request) -> Response {
    let Some(svc) = service(core) else {
        return Response::json(json!({"auto": {}, "suggestion": null}));
    };
    let snapshot = svc.active().store.snapshot();
    Response::json(json!({
        "auto": svc.session.as_value(),
        "suggestion": snapshot.get("link_suggestion").cloned().unwrap_or(Value::Null),
    }))
}

/// Records that the operator chose the link by hand, and clears the offer.
fn note_manual_link(svc: &VehicleService, connection: &str) {
    svc.session.note_manual_connect();
    if !connection.is_empty() {
        svc.session.note_decision("manual", connection);
    }
    if let Some(main) = svc.handles(MAIN_LINK) {
        main.store
            .update([("link_suggestion", Value::Null), ("link_auto", svc.session.as_value())]);
    }
}

fn api_mavlink_connect(core: &Core, req: &Request) -> Response {
    let conn = match req.payload().get("connection") {
        None => "udp:127.0.0.1:14550".to_string(),
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(_) => return Response::not_ok(400, "connection must be a non-empty string"),
    };
    let Some(svc) = service(core) else {
        return Response::not_ok(503, "mavlink not ready");
    };
    if let Err(why) = crate::bridge::validate_connection(&conn) {
        return Response::not_ok(400, &why);
    }
    let extra_link = !svc.fleet.active_is_main();
    let flashing = core
        .service::<crate::firmware::Firmware>()
        .and_then(|f| f.flash())
        .is_some_and(|f| f.is_busy());
    if flashing && !extra_link {
        return Response::not_ok(409, "Firmware is being installed. Wait until it is done.");
    }
    let active_id = svc.fleet.active_link().id.clone();
    let in_use = svc.fleet.connection_in_use(&conn, &active_id);
    if !in_use.is_empty() {
        return Response::not_ok(409, &format!("{conn} is already open as {in_use}"));
    }
    // Marked before the link is touched, so the watcher does not dial over it.
    let _dial = (!extra_link).then(|| svc.session.hold_dial());
    let before = (!extra_link).then(|| svc.session.mark_manual(true));
    if let Err(why) = svc.active().bridge.switch_connection(&conn) {
        if let Some(before) = before {
            svc.session.mark_manual(before);
        }
        return Response::not_ok(400, &why);
    }
    if extra_link {
        svc.fleet.link_changed();
    } else {
        note_manual_link(&svc, &conn);
    }
    Response::json(json!({"ok": true, "connection": conn}))
}

fn api_mavlink_disconnect(core: &Core, _req: &Request) -> Response {
    let Some(svc) = service(core) else {
        return Response::not_ok(503, "mavlink not ready");
    };
    let main = svc.fleet.active_is_main();
    let _dial = main.then(|| svc.session.hold_dial());
    if main {
        svc.session.mark_manual(true);
    }
    svc.active().bridge.stop();
    if main {
        note_manual_link(&svc, "");
    }
    Response::json(json!({"ok": true}))
}

fn api_mavlink_arm(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let arm = match req.payload().get("arm") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Response::not_ok(400, "arm must be boolean"),
    };
    command_reply(&h.bridge, h.bridge.arm(arm), "arm command failed", vec![])
}

fn api_mavlink_mode(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    match req.payload().get("mode") {
        Some(Value::String(mode)) if !mode.is_empty() => command_reply(
            &h.bridge,
            h.bridge.set_mode(&mode.to_uppercase()),
            "mode change failed",
            vec![],
        ),
        _ => Response::json_status(json!({"error": "not connected or no mode"}), 400),
    }
}

fn parse_takeoff_altitude(value: Option<&Value>) -> Result<f64, String> {
    let value = value.unwrap_or(&Value::Null);
    if value.is_boolean() {
        return Err("takeoff altitude must be a number".into());
    }
    let Some(altitude) = py_float(value).filter(|_| !value.is_null()) else {
        return Err("takeoff altitude must be a number".into());
    };
    if !altitude.is_finite() {
        return Err("takeoff altitude must be finite".into());
    }
    if !(TAKEOFF_ALTITUDE_MIN_M..=TAKEOFF_ALTITUDE_MAX_M).contains(&altitude) {
        return Err(format!(
            "takeoff altitude must be between {} and {} m AGL",
            crate::protocol::common::fixed(TAKEOFF_ALTITUDE_MIN_M, 0),
            crate::protocol::common::fixed(TAKEOFF_ALTITUDE_MAX_M, 0)
        ));
    }
    Ok(altitude)
}

fn api_mavlink_takeoff(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let altitude = match parse_takeoff_altitude(Some(req.payload().get("altitude").unwrap_or(&json!(10.0)))) {
        Ok(a) => a,
        Err(why) => return Response::not_ok(400, &why),
    };
    command_reply(
        &h.bridge,
        h.bridge.takeoff(altitude),
        "takeoff command failed",
        vec![("altitude_agl", json!(altitude))],
    )
}

fn api_mavlink_land(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    command_reply(&h.bridge, h.bridge.land(), "land command failed", vec![])
}

fn api_mavlink_rtl(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    command_reply(&h.bridge, h.bridge.rtl(), "RTL command failed", vec![])
}

fn api_mavlink_reboot(core: &Core, req: &Request) -> Response {
    let Some(svc) = service(core) else {
        return unavailable("not connected");
    };
    let bridge = match target_of(&svc, req) {
        Ok(h) => h.bridge,
        Err(r) => return r,
    };
    if bridge.reboot_autopilot() {
        return Response::json(json!({"ok": true}));
    }
    let error = bridge.last_error();
    let error = if error.is_empty() {
        "reboot failed".to_string()
    } else {
        error
    };
    let status = if error.contains("not connected") || error.contains("DISCONNECTED") {
        503
    } else {
        409
    };
    Response::not_ok(status, &error)
}

fn api_mavlink_shell_send(core: &Core, req: &Request) -> Response {
    let data = match req.payload().get("data") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => return Response::not_ok(400, "data must be non-empty text"),
    };
    let Some(svc) = service(core) else {
        return unavailable("not connected");
    };
    let bridge = svc.active().bridge;
    if bridge.shell_write(&data) {
        return Response::json(json!({"ok": true}));
    }
    let error = bridge.last_error();
    let error = if error.is_empty() {
        "shell write failed".to_string()
    } else {
        error
    };
    Response::not_ok(if error.contains("not connected") { 503 } else { 409 }, &error)
}

/// The longest line [`api_mavlink_shell_run`] takes: it has to stand whole in a question.
pub const SHELL_LINE_MAX: usize = 200;
const SHELL_RUN_LIMIT: Duration = Duration::from_secs(15);

/// Runs one line and answers with what it printed. Refused unless the vehicle is
/// known to be disarmed, since a shell gets past every other check.
fn api_mavlink_shell_run(core: &Core, req: &Request) -> Response {
    let line = req
        .payload()
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if line.is_empty() || line.len() > SHELL_LINE_MAX || !line.chars().all(|c| (' '..='~').contains(&c)) {
        return Response::not_ok(
            400,
            &format!("command must be one line of at most {SHELL_LINE_MAX} plain ASCII characters"),
        );
    }
    let Some(svc) = service(core) else {
        return unavailable("not connected");
    };
    let h = svc.active();
    if h.store.get("connected") != Some(json!(true)) {
        return unavailable("not connected");
    }
    if h.store.get("armed") != Some(json!(false)) {
        return Response::not_ok(409, "The shell is closed to commands while the vehicle is armed.");
    }
    match h.bridge.shell_run(line, SHELL_RUN_LIMIT, &|| core.is_stopping()) {
        Ok(out) => Response::json(json!({
            "ok": true, "output": out.output(), "complete": out.complete(), "cut": out.cut(),
        })),
        Err(why) => Response::not_ok(409, &why),
    }
}

fn api_mavlink_shell_close(core: &Core, _req: &Request) -> Response {
    if let Some(svc) = service(core) {
        svc.active().bridge.shell_stop();
    }
    Response::json(json!({"ok": true}))
}

fn api_mavlink_manual(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let payload = req.payload();
    let mut axes = [0.0f64; 4];
    for (i, (name, low, high)) in [("x", -1.0, 1.0), ("y", -1.0, 1.0), ("z", 0.0, 1.0), ("r", -1.0, 1.0)]
        .into_iter()
        .enumerate()
    {
        let default = if name == "z" { 0.5 } else { 0.0 };
        let raw = payload.get(name).cloned().unwrap_or(json!(default));
        let Some(value) = finite_number(Some(&raw)) else {
            return Response::not_ok(400, &format!("{name} must be a finite number"));
        };
        if !(low..=high).contains(&value) {
            return Response::not_ok(
                400,
                &format!(
                    "{name} must be between {} and {}",
                    crate::protocol::common::py_g(low),
                    crate::protocol::common::py_g(high)
                ),
            );
        }
        axes[i] = value;
    }
    let buttons = match payload.get("buttons") {
        None => 0,
        Some(Value::Number(n)) if n.as_i64().is_some_and(|b| (0..=0xFFFF).contains(&b)) => n.as_i64().unwrap_or(0),
        Some(_) => return Response::not_ok(400, "buttons must be an integer between 0 and 65535"),
    };
    command_reply(
        &h.bridge,
        h.bridge.manual_control(axes[0], axes[1], axes[2], axes[3], buttons),
        "manual control send failed",
        vec![],
    )
}

fn api_mavlink_sethome(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let payload = req.payload();
    let mut got = [0.0f64; 2];
    for (i, (name, limit)) in [("lat", 90.0), ("lon", 180.0)].into_iter().enumerate() {
        let Some(value) = finite_number(payload.get(name)) else {
            return Response::not_ok(400, &format!("{name} must be a finite number"));
        };
        if !(-limit..=limit).contains(&value) {
            return Response::not_ok(
                400,
                &format!(
                    "{name} must be between {} and {}",
                    crate::protocol::common::py_g(-limit),
                    crate::protocol::common::py_g(limit)
                ),
            );
        }
        got[i] = value;
    }
    command_reply(&h.bridge, h.bridge.set_home(got[0], got[1]), "set home failed", vec![])
}

fn api_mavlink_gotopoints(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let Some(points) = req
        .payload()
        .get("points")
        .and_then(Value::as_array)
        .filter(|p| !p.is_empty())
    else {
        return Response::not_ok(400, "points must be a non-empty list");
    };
    if points.len() > FLY_TO_MAX_POINTS {
        return Response::not_ok(
            400,
            &format!("too many points ({}); the maximum is {FLY_TO_MAX_POINTS}", points.len()),
        );
    }
    let ground = crate::dialect::is_ground_vehicle(h.bridge.vehicle_type_id());
    let mut cleaned = Vec::new();
    for (index, item) in points.iter().enumerate() {
        let Some(item) = item.as_object() else {
            return Response::not_ok(400, &format!("point {index} must be an object"));
        };
        let alt_raw = match item.get("alt_agl") {
            None | Some(Value::Null) if ground => Some(json!(0.0)),
            other => other.cloned(),
        };
        let (lat, lon, alt) = (
            finite_number(item.get("lat")),
            finite_number(item.get("lon")),
            finite_number(alt_raw.as_ref()),
        );
        let Some(lat) = lat else {
            return Response::not_ok(400, &format!("point {index} lat must be a finite number"));
        };
        let Some(lon) = lon else {
            return Response::not_ok(400, &format!("point {index} lon must be a finite number"));
        };
        let Some(alt) = alt else {
            return Response::not_ok(400, &format!("point {index} alt_agl must be a finite number"));
        };
        if !(-90.0..=90.0).contains(&lat) {
            return Response::not_ok(400, &format!("point {index} lat must be between -90 and 90"));
        }
        if !(-180.0..=180.0).contains(&lon) {
            return Response::not_ok(400, &format!("point {index} lon must be between -180 and 180"));
        }
        if !ground && !(TAKEOFF_ALTITUDE_MIN_M..=TAKEOFF_ALTITUDE_MAX_M).contains(&alt) {
            return Response::not_ok(
                400,
                &format!(
                    "point {index} alt_agl must be between {} and {} m AGL",
                    crate::protocol::common::fixed(TAKEOFF_ALTITUDE_MIN_M, 0),
                    crate::protocol::common::fixed(TAKEOFF_ALTITUDE_MAX_M, 0)
                ),
            );
        }
        cleaned.push(json!({"lat": lat, "lon": lon, "alt_agl": alt}));
    }
    command_reply(
        &h.bridge,
        h.bridge.fly_to_points(&Value::Array(cleaned)),
        "fly to points failed",
        vec![],
    )
}

fn api_mavlink_hold(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    command_reply(&h.bridge, h.bridge.hold(), "hold failed", vec![])
}

fn api_mavlink_command(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let payload = req.payload();
    let command: i64 = match payload.get("command") {
        Some(Value::String(raw)) if !raw.trim().is_empty() => {
            let name = raw.trim().to_uppercase();
            let name = name.strip_prefix("MAV_CMD_").unwrap_or(&name).to_string();
            match corvus_link::plain::defs::constant(&format!("MAV_CMD_{name}")) {
                Some(c) => c,
                None => return Response::not_ok(400, &format!("unknown command {raw}")),
            }
        }
        Some(Value::Number(n)) if n.as_i64().is_some_and(|c| (0..=0xFFFF).contains(&c)) => n.as_i64().unwrap_or(0),
        _ => return Response::not_ok(400, "command must be a MAV_CMD name or number"),
    };
    let positional = crate::dialect::plugin_position_commands().contains(&command);
    let limit = if positional { 4 } else { 7 };
    let raw_params = match payload.get("params") {
        None => Vec::new(),
        Some(Value::Array(a)) if a.len() <= limit => a.clone(),
        Some(_) => return Response::not_ok(400, &format!("params must be a list of at most {limit} numbers")),
    };
    let mut params = Vec::new();
    for (index, value) in raw_params.iter().enumerate() {
        if value.is_null() {
            params.push(f64::NAN);
            continue;
        }
        match finite_number(Some(value)) {
            Some(v) => params.push(v),
            None => return Response::not_ok(400, &format!("param {} must be a finite number or null", index + 1)),
        }
    }
    let mut position = None;
    let has_place = payload.contains_key("lat") || payload.contains_key("lon");
    if positional || has_place {
        if !positional {
            return Response::not_ok(400, "this command takes no position");
        }
        let mut values = [0.0f64; 3];
        for (i, (name, limit_deg)) in [("lat", Some(90.0)), ("lon", Some(180.0)), ("alt", None)]
            .into_iter()
            .enumerate()
        {
            let raw = payload
                .get(name)
                .cloned()
                .or_else(|| (name == "alt").then(|| json!(0.0)));
            let Some(value) = finite_number(raw.as_ref()) else {
                return Response::not_ok(400, &format!("{name} must be a finite number"));
            };
            if let Some(l) = limit_deg {
                if !(-l..=l).contains(&value) {
                    return Response::not_ok(
                        400,
                        &format!(
                            "{name} must be between {} and {}",
                            crate::protocol::common::py_g(-l),
                            crate::protocol::common::py_g(l)
                        ),
                    );
                }
            }
            values[i] = value;
        }
        let frame = match payload.get("frame") {
            None => "relative",
            Some(Value::String(f)) if f == "relative" || f == "amsl" => f.as_str(),
            Some(_) => return Response::not_ok(400, "frame must be \"relative\" or \"amsl\""),
        };
        position = Some((values[0], values[1], values[2], frame));
    }
    let ok = h.bridge.plugin_command(command, &params, position);
    command_reply(&h.bridge, ok, "command failed", vec![("command", json!(command))])
}

fn api_mavlink_velocity(core: &Core, req: &Request) -> Response {
    let (_, h) = match target_service(core, req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let payload = req.payload();
    let mut v = [0.0f64; 3];
    for (i, name) in ["vx", "vy", "vz"].into_iter().enumerate() {
        let raw = payload.get(name).cloned().unwrap_or(json!(0.0));
        let Some(value) = finite_number(Some(&raw)) else {
            return Response::not_ok(400, &format!("{name} must be a finite number"));
        };
        if value.abs() > VELOCITY_MAX_MS {
            return Response::not_ok(
                400,
                &format!(
                    "{name} must be between {} and {} m/s",
                    crate::protocol::common::py_g(-VELOCITY_MAX_MS),
                    crate::protocol::common::py_g(VELOCITY_MAX_MS)
                ),
            );
        }
        v[i] = value;
    }
    let yaw_rate = match payload.get("yaw_rate") {
        None | Some(Value::Null) => None,
        Some(raw) => {
            let Some(value) = finite_number(Some(raw)) else {
                return Response::not_ok(400, "yaw_rate must be a finite number");
            };
            if value.abs() > YAW_RATE_MAX_DEG_S {
                return Response::not_ok(
                    400,
                    &format!(
                        "yaw_rate must be between {} and {} degrees per second",
                        crate::protocol::common::py_g(-YAW_RATE_MAX_DEG_S),
                        crate::protocol::common::py_g(YAW_RATE_MAX_DEG_S)
                    ),
                );
            }
            Some(value)
        }
    };
    let body = match payload.get("frame") {
        None => false,
        Some(Value::String(f)) if f == "local" => false,
        Some(Value::String(f)) if f == "body" => true,
        Some(_) => return Response::not_ok(400, "frame must be \"local\" or \"body\""),
    };
    command_reply(
        &h.bridge,
        h.bridge.velocity_setpoint(v[0], v[1], v[2], yaw_rate, body),
        "velocity setpoint failed",
        vec![],
    )
}

// -------------------------------------------- actuators and streams (control)

fn api_motors_test(core: &Core, req: &Request) -> Response {
    let payload = req.payload();
    let Some(motor) = payload
        .get("motor")
        .and_then(|m| m.as_i64().filter(|_| !m.is_boolean()))
    else {
        return Response::not_ok(400, "motor must be an integer");
    };
    let number = |key: &str, default: f64, what: &str| -> Result<f64, Response> {
        match payload.get(key) {
            None => Ok(default),
            Some(Value::Number(n)) => Ok(n.as_f64().unwrap_or(default)),
            Some(_) => Err(Response::not_ok(400, what)),
        }
    };
    let throttle = match number("throttle", 15.0, "throttle must be a number") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let duration = match number("duration", 2.0, "duration must be a number") {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !(0.0..=100.0).contains(&throttle) {
        return Response::not_ok(400, "throttle must be between 0 and 100 percent");
    }
    let Some(svc) = service(core) else {
        return unavailable("not connected");
    };
    let bridge = match target_of(&svc, req) {
        Ok(h) => h.bridge,
        Err(r) => return r,
    };
    if bridge.motor_test(motor, throttle, duration) {
        let mut out = json!({"ok": true, "motor": motor, "throttle": throttle});
        if !bridge.motor_order_known(motor) {
            out["note"] = json!(crate::bridge::MOTOR_ORDER_UNKNOWN);
        }
        return Response::json(out);
    }
    let error = bridge.last_error();
    let error = if error.is_empty() {
        "motor test failed".to_string()
    } else {
        error
    };
    Response::not_ok(if error.contains("not connected") { 503 } else { 409 }, &error)
}

fn api_motors_test_stop(core: &Core, req: &Request) -> Response {
    let Some(svc) = service(core) else {
        return unavailable("not connected");
    };
    let bridge = match target_of(&svc, req) {
        Ok(h) => h.bridge,
        Err(r) => return r,
    };
    if bridge.stop_motor_test() {
        return Response::json(json!({"ok": true}));
    }
    let error = bridge.last_error();
    Response::not_ok(503, if error.is_empty() { "motor stop failed" } else { &error })
}

fn api_rangefinder_stream(core: &Core, req: &Request) -> Response {
    let Some(enabled) = req.payload().get("enabled").and_then(Value::as_bool) else {
        return Response::not_ok(400, "enabled must be boolean");
    };
    let Some(svc) = service(core) else {
        return unavailable("not connected");
    };
    let bridge = svc.active().bridge;
    if bridge.set_rangefinder_stream(enabled) {
        return Response::json(json!({"ok": true, "enabled": enabled}));
    }
    let error = bridge.last_error();
    let error = if error.is_empty() {
        "distance sensor request failed".to_string()
    } else {
        error
    };
    Response::not_ok(if error.contains("not connected") { 503 } else { 409 }, &error)
}

fn api_rc_stream(core: &Core, req: &Request) -> Response {
    let payload = req.payload();
    let Some(enabled) = payload.get("enabled").and_then(Value::as_bool) else {
        return Response::not_ok(400, "enabled must be boolean");
    };
    let raw = match payload.get("rate_hz") {
        None => 20.0,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(_) => return Response::not_ok(400, "rate_hz must be a number"),
    };
    let rate = raw.trunc();
    if raw != rate || !(1.0..=50.0).contains(&rate) {
        return Response::not_ok(400, "rate_hz must be between 1 and 50 Hz");
    }
    let rate_hz = rate as i64;
    let Some(svc) = service(core) else {
        return unavailable("not connected");
    };
    let bridge = match target_of(&svc, req) {
        Ok(h) => h.bridge,
        Err(r) => return r,
    };
    if bridge.set_rc_stream(enabled, rate_hz) {
        return Response::json(json!({"ok": true, "enabled": enabled, "rate_hz": rate_hz}));
    }
    let error = bridge.last_error();
    let error = if error.is_empty() {
        "RC stream request failed".to_string()
    } else {
        error
    };
    Response::not_ok(if error.contains("not connected") { 503 } else { 409 }, &error)
}

// ------------------------------------------------- the second station forwarder

fn py_int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    }
}

fn wants_tcp_dial(cfg: &Map<String, Value>) -> bool {
    cfg.get("endpoints").and_then(Value::as_array).is_some_and(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .any(|raw| matches!(parse_target(raw, DEFAULT_PORT), Some((TargetTransport::Tcp, ..))))
    })
}

fn wants_forwarder(cfg: &Map<String, Value>) -> bool {
    cfg.get("enabled").is_some_and(crate::protocol::common::py_truthy)
        || py_int(cfg.get("tcp_listen_port")).is_some_and(|p| p > 0 && p < 65536)
        || wants_tcp_dial(cfg)
}

fn forwarder_config(cfg: &Map<String, Value>) -> ForwarderConfig {
    let text = |k: &str, default: &str| match cfg.get(k) {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => default.to_string(),
    };
    let endpoints = cfg
        .get("endpoints")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|e| e.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    ForwarderConfig {
        host: text("host", DEFAULT_HOST),
        port: py_int(cfg.get("port"))
            .filter(|p| *p != 0)
            .map_or(DEFAULT_PORT, |p| p as u16),
        listen_host: text("listen_host", DEFAULT_LISTEN_HOST),
        listen_port: py_int(cfg.get("listen_port")).map_or(DEFAULT_LISTEN_PORT, |p| p as u16),
        tcp_listen_host: text("tcp_listen_host", DEFAULT_TCP_LISTEN_HOST),
        tcp_listen_port: py_int(cfg.get("tcp_listen_port")).map_or(0, |p| p as u16),
        endpoints,
        allow_commands: cfg
            .get("allow_commands")
            .is_some_and(crate::protocol::common::py_truthy),
        udp_enabled: cfg.get("enabled").is_some_and(crate::protocol::common::py_truthy),
        ..ForwarderConfig::default()
    }
}

/// `_build_forwarder`: the forwarder the config asks for, started and attached
/// to `main`, or None when neither UDP nor TCP forwarding is enabled. One that
/// could not bind is returned anyway, stopped, so the settings can say why
/// instead of showing a switch that silently does nothing.
fn build_forwarder(main: &Bridge, cfg: Option<&Map<String, Value>>) -> Option<Arc<Forwarder>> {
    let cfg = cfg?;
    if !wants_forwarder(cfg) {
        return None;
    }
    let forwarder = Forwarder::for_bridge(
        forwarder_config(cfg),
        main,
        Arc::new(|level, text| eprintln!("corvus: {level}: {text}")),
    );
    if forwarder.start() {
        forwarder.attach(main);
    }
    Some(forwarder)
}

/// The status of a forwarder that is not running: the keys `status()` and
/// `routing()` answer, read from the settings block, zeros where nothing ran.
fn forwarding_fallback(cfg: &Map<String, Value>) -> Value {
    let listen_port = py_int(cfg.get("listen_port")).unwrap_or(i64::from(DEFAULT_LISTEN_PORT));
    let tcp_listen_port = py_int(cfg.get("tcp_listen_port")).unwrap_or(0);
    let or_default = |k: &str, default: Value| match cfg.get(k) {
        Some(v) if crate::protocol::common::py_truthy(v) => v.clone(),
        _ => default,
    };
    json!({
        "running": false,
        "host": or_default("host", json!(DEFAULT_HOST)),
        "port": or_default("port", json!(DEFAULT_PORT)),
        "listen_host": or_default("listen_host", json!(DEFAULT_LISTEN_HOST)),
        "listen_port": listen_port,
        "listen_port_requested": listen_port,
        "allow_commands": cfg.get("allow_commands").is_some_and(crate::protocol::common::py_truthy),
        "endpoints": or_default("endpoints", json!([])),
        "peers": [], "targets": [], "frames_sent": 0, "datagrams_received": 0,
        "frames_injected": 0, "dropped": 0, "sysid_conflict": false, "error": "",
        "commands_refused": 0, "commands_refused_from": [], "loop_blocked": "", "notice": "",
        "tcp_running": false,
        "tcp_listen_host": or_default("tcp_listen_host", json!(DEFAULT_TCP_LISTEN_HOST)),
        "tcp_listen_port": tcp_listen_port,
        "tcp_listen_port_requested": tcp_listen_port,
        "tcp_peers": [],
        "tcp_frames_sent": 0, "tcp_frames_received": 0, "tcp_commands_refused": 0,
        "own_frames_mirrored": 0, "tcp_notice": "", "tcp_error": "",
    })
}

/// One status answer for both surfaces: the frozen `status()` object with the
/// router's `routing()` keys merged at the top level. The names do not
/// collide; a frozen key is never overridden.
fn merged_status(f: &Forwarder) -> Value {
    let mut status = f.status();
    let routing = f.routing();
    if let (Some(status), Some(routing)) = (status.as_object_mut(), routing.as_object()) {
        for (key, value) in routing {
            status.entry(key.clone()).or_insert(value.clone());
        }
    }
    status
}

fn api_forwarding_status(core: &Core, _req: &Request) -> Response {
    let Some(svc) = service(core) else {
        return unavailable("not connected");
    };
    if let Some(fwd) = lock(&svc.forwarder).as_ref() {
        return Response::json(merged_status(fwd));
    }
    let settings = core.settings().get();
    let empty = Map::new();
    let cfg = settings.block("forwarding").unwrap_or(&empty);
    Response::json(forwarding_fallback(cfg))
}

fn api_forwarding_set(core: &Core, req: &Request) -> Response {
    let payload = req.payload();
    let refuse = |status: u16, error: &str| Response::json_status(json!({"ok": false, "error": error}), status);
    for key in ["enabled", "allow_commands"] {
        if payload.get(key).is_some_and(|v| !v.is_boolean()) {
            return refuse(400, &format!("{key} must be true or false"));
        }
    }
    let int_in = |key: &str, lo: i64, hi: i64| -> Result<Option<i64>, ()> {
        match payload.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(n)) => n.as_i64().filter(|p| (lo..hi).contains(p)).map(Some).ok_or(()),
            Some(_) => Err(()),
        }
    };
    let Ok(port) = int_in("port", 1, 65536) else {
        return refuse(400, "port must be 1-65535");
    };
    let Ok(listen_port) = int_in("listen_port", 0, 65536) else {
        return refuse(400, "listen_port must be 0-65535");
    };
    let Ok(tcp_listen_port) = int_in("tcp_listen_port", 0, 65536) else {
        return refuse(400, "tcp_listen_port must be 0-65535");
    };
    let endpoints: Option<Vec<String>> = match payload.get("endpoints") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) if a.iter().all(Value::is_string) => Some(
            a.iter()
                .filter_map(|e| e.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect(),
        ),
        Some(_) => return refuse(400, "endpoints must be strings"),
    };
    let Some(svc) = service(core) else {
        return refuse(503, "no config available");
    };
    let Some(main) = svc.handles(MAIN_LINK) else {
        return refuse(503, "no config available");
    };
    let _one = lock_unit(&svc.forward_lock);
    let mut current = core.settings().get().block("forwarding").cloned().unwrap_or_default();
    for key in ["enabled", "allow_commands"] {
        if let Some(v) = payload.get(key) {
            current.insert(key.into(), v.clone());
        }
    }
    if let Some(p) = port {
        current.insert("port".into(), json!(p));
    }
    if let Some(p) = listen_port {
        current.insert("listen_port".into(), json!(p));
    }
    if let Some(p) = tcp_listen_port {
        current.insert("tcp_listen_port".into(), json!(p));
    }
    for key in ["host", "listen_host", "tcp_listen_host"] {
        if let Some(Value::String(s)) = payload.get(key) {
            if !s.trim().is_empty() {
                current.insert(key.into(), json!(s.trim()));
            }
        }
    }
    if let Some(list) = endpoints {
        current.insert("endpoints".into(), json!(list));
    }
    let saved = core
        .settings()
        .update(core, |cfg| cfg.set("forwarding", Some(Value::Object(current.clone()))));
    let existing = lock(&svc.forwarder).clone();
    let forwarder = if !wants_forwarder(&current) {
        if let Some(old) = lock(&svc.forwarder).take() {
            Forwarder::detach(&main.bridge);
            old.stop();
        }
        None
    } else if let Some(existing) = existing {
        if existing.reconfigure(forwarder_config(&current)) {
            existing.attach(&main.bridge);
        }
        Some(existing)
    } else {
        let built = build_forwarder(&main.bridge, Some(&current));
        *lock(&svc.forwarder) = built.clone();
        built
    };
    if saved.is_err() {
        let status = forwarder
            .as_ref()
            .map_or_else(|| forwarding_fallback(&current), |f| merged_status(f));
        return Response::json(json!({"ok": true, "status": status, "warning": "set for this session but not saved"}));
    }
    let status = forwarder
        .as_ref()
        .map_or_else(|| forwarding_fallback(&current), |f| merged_status(f));
    if let Some(f) = forwarder.as_ref() {
        // Only every configured transport down is a refusal: a UDP bind that
        // failed with the TCP router up still forwards, and the status carries
        // the failing half's reason in `error` and `tcp_error`.
        if !status["running"].as_bool().unwrap_or(false)
            && !status["tcp_running"].as_bool().unwrap_or(false)
            && !wants_tcp_dial(&current)
        {
            let mut error = f.error();
            if error.is_empty() {
                error = status["tcp_error"].as_str().unwrap_or("").to_string();
            }
            let error = if error.is_empty() {
                "could not start".to_string()
            } else {
                error
            };
            return Response::json_status(json!({"ok": false, "error": error, "status": status}), 409);
        }
    }
    Response::json(json!({"ok": true, "status": status}))
}

fn lock_unit(m: &Mutex<()>) -> MutexGuard<'_, ()> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------- return, scope

fn api_mission_return(core: &Core, req: &Request) -> Response {
    use crate::setup_schemas::{ardupilot_safety, safety};
    let Some(svc) = service(core) else {
        return Response::json(json!({"connected": false}));
    };
    let h = svc.active();
    let ardupilot = h.store.snapshot().get("autopilot_stack").and_then(Value::as_str) == Some("ardupilot");
    let class = crate::dialect::vehicle_class(h.bridge.vehicle_type_id());
    let fresh = matches!(req.query.get("fresh"), Some("1" | "true"));
    let names = if ardupilot {
        ardupilot_safety::return_param_names(class.as_str())
    } else {
        safety::return_param_names()
    };
    let values: crate::setup_schemas::fields::Values = h.bridge.fetch_params(&names, 4.0, fresh).into_iter().collect();
    let mut payload = if ardupilot {
        ardupilot_safety::return_profile(&values, class.as_str())
    } else {
        safety::return_profile(&values)
    };
    payload["connected"] = json!(!values.is_empty());
    Response::json(payload)
}

fn api_mavlink_scope(core: &Core, req: &Request) -> Response {
    let Some(svc) = service(core) else {
        return Response::json(json!({"rows": [], "total": 0, "dropped": 0, "since": 0,
                                     "selected": "", "fields": null, "connected": false}));
    };
    let select: String = req.query.get("select").unwrap_or("").chars().take(128).collect();
    let mut data = svc.active().bridge.engines().scope.snapshot(&select);
    data["connected"] = json!(true);
    Response::json(data)
}

fn api_mavlink_scope_clear(core: &Core, _req: &Request) -> Response {
    if let Some(svc) = service(core) {
        svc.active().bridge.engines().scope.clear();
    }
    Response::json(json!({"ok": true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_reader_moves_to_the_vehicle_that_is_flown() {
        let dir = std::env::temp_dir().join(format!("corvus-shell-watch-{}", std::process::id()));
        let bridge = |port: u16| {
            Bridge::new(
                Arc::new(VehicleStateStore::new()),
                BridgeConfig::new(&format!("udp:127.0.0.1:{port}"), dir.clone()),
            )
        };
        let (a, b) = (bridge(1), bridge(2));
        let buffer = crate::buffer::Mux::new();
        let sink = buffer.topic("shell", 16);
        let (sub, _) = ShellWatch::listen(&sink, &a);
        let watch = ShellWatch {
            sink,
            bound: Mutex::new((a.clone(), sub)),
        };
        watch.follow(&a);
        assert!(buffer.drain_now().is_empty(), "the same vehicle");
        watch.follow(&b);
        assert!(!a.engines().shell.watched() && b.engines().shell.watched());
        let sent = buffer.drain_now();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1["replay"], json!(true), "the screen starts over");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
