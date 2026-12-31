//! The bridge: one MAVLink link to one vehicle, its connect and reconnect
//! cycle, the receive loop, and the engines of the protocols wired to it.
//!
//! `Shared` is the bridge's state and the host every engine asks: it
//! implements `ReceiveHost`, `StatusHost`, `RequestsHost`, `TelemetryHost`,
//! `RtcmHost`, `TlogHost` and `FlightHost`, the way the Python bridge was the
//! one object all of its mixins ran on. The threads are the receive cycle, the
//! GCS heartbeat and the two deferred one shot workers, and `stop` joins every
//! one of them, so a rebooted field laptop never meets a zombie.
//!
//! Wired: the receive path and command transaction, status text and the kill
//! switch, the bridge's own requests and signing, telemetry, the RTCM
//! injection, the tlog, the flight commands, parameters, missions and the
//! geofence, FTP, logs, shell, setup and Remote ID. Not wired yet: the vehicle
//! list, the forwarder, auto connect and the planner behind `mission.py`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use corvus_link::plain::connection::{open, Connection, Options};
use corvus_link::plain::defs::constant_or;
use corvus_link::plain::frame::{Proto, Signing};
use corvus_link::plain::{Message, Value as Wv};
use serde_json::{json, Map, Value};

use crate::clock;
use crate::dialect::{dialect_for_id_hinted, dialect_for_stack, Action, Dialect, ModeCommand, Stack};
use crate::fleet::FleetTracker;
use crate::priority_lock::PriorityLock;
use crate::protocol::flight::{FlightEngine, FlightHost, FlightSnapshot};
use crate::protocol::missions::{
    build_mission_item_spec, mission_ack_to_result, takeoff_item_position, validate_fly_to_points,
    with_mission_home_slot, MissionItem,
};
use crate::protocol::receive::{is_vehicle_heartbeat, Frame, Payload, ReceiveHost, ReceivePath, StoreFlags};
use crate::protocol::requests::{LinkBudget, RequestsEngine, RequestsHost};
use crate::protocol::rtcm::{RtcmHost, RtcmInjector};
use crate::protocol::status::{StatusEngine, StatusHost, StatusText};
use crate::protocol::targeted;
use crate::protocol::telemetry::{TelemetryEngine, TelemetryHost};

use crate::store::VehicleStateStore;
use crate::tlog::{TlogHost, TlogSession};

pub const GCS_SYSTEM_ID: u8 = 254;
pub const GCS_COMPONENT_ID: u8 = 190;
/// What the operator can do about a serial port that would not open: a bare
/// "would not open" is true of every failure and helps with none of them.
fn serial_open_message(device: &str, e: &corvus_link::plain::connection::ConnectError) -> String {
    use corvus_link::plain::connection::ConnectError;
    let (errno, text) = match e {
        ConnectError::Serial { errno, message } => (*errno, message.clone()),
        other => (None, other.to_string()),
    };
    if text.contains("is in use by another program") {
        return text;
    }
    let windows = crate::serial_ports::is_windows_com_port(device);
    let denied = errno == Some(13) || text.contains("PermissionError") || text.contains("Access is denied");
    if denied && windows {
        return format!("{device} is in use by another program. Close the other ground station and reconnect");
    }
    if denied {
        return format!(
            "No permission to open {device}. On Linux, add your user to the dialout group (sudo usermod -aG dialout $USER), then log out and back in"
        );
    }
    if errno == Some(16) {
        return format!(
            "{device} is busy: another program has it open (on Linux often ModemManager probing a new device)"
        );
    }
    format!("{device} would not open: {text}")
}

pub const HEARTBEAT_WAIT_S: f64 = 10.0;
pub const RECONNECT_BASE_S: f64 = 0.5;
pub const RECONNECT_CAP_S: f64 = 8.0;
pub const RECONNECT_JITTER: f64 = 0.25;
pub const RECONNECT_MIN_S: f64 = 0.1;
/// How often a running command-style autotune is polled: PX4 answers
/// `DO_AUTOTUNE_ENABLE` only when spoken to, so the tune's progress needs
/// the command re-sent at a regular interval (the PX4 user guide's own
/// polling cadence).
pub const AUTOTUNE_POLL_S: f64 = 0.5;

/// How old the last sign of a running tune may be for the poll to go on. PX4
/// shows the end of a tune for 2 s; after that the same command, which is
/// also the start command, would start a new one in flight.
const AUTOTUNE_PROOF_S: f64 = 1.4;

/// A second sender on a UDP port that has been silent this long (an old
/// address of the vehicle) is no longer sent to. The only one always is.
const UDP_CLIENT_TIMEOUT_S: f64 = 10.0;

/// How long a reconnect waits for the aircraft it flew once another one on
/// the same link has been heard.
const FLOWN_VEHICLE_WAIT_S: f64 = 4.0;
const HEARTBEAT_WARN_TIMEOUT_SERIAL: f64 = 6.0;
const HEARTBEAT_WARN_TIMEOUT_UDP: f64 = 3.0;
const HEARTBEAT_DROP_TIMEOUT_SERIAL: f64 = 15.0;
const HEARTBEAT_DROP_TIMEOUT_UDP: f64 = 8.0;
const HEARTBEAT_TIMEOUT_UDP: f64 = 5.0;
const DEFAULT_SERIAL_BAUD: u32 = 57_600;
const MAX_WARNINGS: usize = 20;
const MSG_ID_AUTOPILOT_VERSION: i64 = 148;

/// Where the bridge connects and where it keeps its tlogs.
#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub connection: String,
    pub log_dir: std::path::PathBuf,
    /// Names this link in the vehicle id (`link:system`).
    pub link_id: String,
}

impl BridgeConfig {
    pub fn new(connection: &str, log_dir: impl Into<std::path::PathBuf>) -> BridgeConfig {
        BridgeConfig {
            connection: connection.to_string(),
            log_dir: log_dir.into(),
            link_id: "main".into(),
        }
    }
}

/// `serial:<device>[:<baud>]` as `(device, baud)`. The baud is the last field
/// only when it is all digits, so a device name with a colon in it keeps it.
pub fn split_serial_connection(conn: &str) -> (String, u32) {
    let conn = crate::serial_ports::connection_base(conn);
    let rest = conn.strip_prefix("serial:").unwrap_or(conn);
    if let Some((device, baud)) = rest.rsplit_once(':') {
        if !baud.is_empty() && baud.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(baud) = baud.parse() {
                return (device.to_string(), baud);
            }
        }
    }
    (rest.to_string(), DEFAULT_SERIAL_BAUD)
}

const VALID_PREFIXES: [&str; 7] = ["udp:", "udpin:", "udpout:", "udpbcast:", "tcp:", "tcpin:", "serial:"];

/// Why `connection` is not a usable connection string, or Ok. Checked before a
/// working link is torn down for it.
/// How much telemetry the link behind `connection` carries. A serial link is a
/// radio; an ExpressLRS one is narrower unless its `tlm` option says its
/// packet rate is a fast one (`high`) or a long range one (`low`).
pub fn link_budget_of(connection: &str) -> LinkBudget {
    let options = crate::serial_ports::parse_serial_options(connection);
    if options.link == "elrs" {
        return match options.telemetry.as_str() {
            "low" => LinkBudget::Thin,
            "high" => LinkBudget::Radio,
            _ => LinkBudget::Narrow,
        };
    }
    if !connection.starts_with("serial:") {
        return LinkBudget::Wide;
    }
    LinkBudget::Radio
}

fn detect_serial_is_usb(connection: &str) -> bool {
    if !connection.starts_with("serial:") {
        return false;
    }
    if crate::serial_ports::parse_serial_options(connection).link == "elrs" {
        return false;
    }
    let (device, _) = split_serial_connection(connection);
    let (hwid, description) = crate::serial_ports::list_serial_ports()
        .into_iter()
        .find(|row| crate::serial_ports::same_port(&row.device, &device))
        .map(|row| (row.hwid, row.description))
        .unwrap_or_default();
    crate::serial_ports::classify_serial_device(&device, &hwid, &description) == "usb"
}

pub fn validate_connection(connection: &str) -> Result<(), String> {
    if connection.is_empty() {
        return Err("connection must be a non-empty string".into());
    }
    if !VALID_PREFIXES.iter().any(|p| connection.starts_with(p)) {
        return Err(format!(
            "connection must start with one of: {}",
            VALID_PREFIXES.join(", ")
        ));
    }
    if connection.starts_with("serial:") {
        let (device, baud) = split_serial_connection(connection);
        if device.is_empty() {
            return Err("serial connection requires a device path".into());
        }
        if baud == 0 {
            return Err("serial connection requires a numeric baud rate".into());
        }
    }
    crate::serial_ports::validate_serial_options(connection)?;
    Ok(())
}

impl crate::fleet::FleetBridge for Bridge {
    fn fleet_tracker(&self) -> &FleetTracker {
        Bridge::fleet_tracker(self)
    }

    fn connection_string(&self) -> String {
        Bridge::connection_string(self).to_string()
    }

    fn controlled_system(&self) -> Option<i64> {
        Bridge::controlled_system(self)
    }

    fn validate_connection(&self, connection: &str) -> Result<(), String> {
        validate_connection(connection)
    }

    fn serial_device(&self) -> String {
        Bridge::serial_device(self)
    }

    fn start(&self) -> Result<(), String> {
        Bridge::start(self);
        Ok(())
    }

    fn stop(&self) {
        Bridge::stop(self);
    }

    fn is_connected(&self) -> bool {
        Bridge::is_connected(self)
    }

    fn inject_rtcm(&self, frame: &[u8]) -> bool {
        Bridge::inject_rtcm(self, frame)
    }
}

/// Exponential backoff with jitter between reconnect cycles: base times
/// 2^(n-1), capped, plus or minus a quarter. `unit` is a random number in
/// [-1, 1]; a linear backoff hammered a 57 kbps radio while it recovered.
pub fn reconnect_delay(attempt: i64, unit: f64) -> f64 {
    let raw = (RECONNECT_BASE_S * 2f64.powi((attempt - 1).max(0) as i32)).min(RECONNECT_CAP_S);
    (raw * (1.0 + unit.clamp(-1.0, 1.0) * RECONNECT_JITTER)).max(RECONNECT_MIN_S)
}

pub(crate) fn jitter_unit() -> f64 {
    let mut b = [0u8; 4];
    if getrandom::fill(&mut b).is_err() {
        return 0.0;
    }
    f64::from(u32::from_le_bytes(b)) / f64::from(u32::MAX) * 2.0 - 1.0
}

#[derive(Default)]
struct Threads {
    cycle: Option<JoinHandle<()>>,
    heartbeat: Option<JoinHandle<()>>,
    version_retry: Option<JoinHandle<()>>,
    intervals: Option<JoinHandle<()>>,
}

struct State {
    target: (u8, u8),
    dialect: Dialect,
    mav_type: i64,
    firmware: Option<(i64, i64, i64)>,
    degraded_warned: bool,
    rangefinder_seen: Option<f64>,
    last_boot_ms: Option<i64>,
    kill_evidence_at: f64,
    position_home_alt: Option<f64>,
    home_alt: Option<f64>,
    board: (i64, i64),
    param_encoding_declared: String,
    request_sent: bool,
    mode_values: Vec<(String, ModeCommand)>,
    last_error: String,
    reconnect_attempt: i64,
    autotune_poll_at: f64,
    /// When the vehicle last said that the tune runs.
    autotune_heard_at: f64,
    /// The connection and the system it last flew, so a reconnect looks for
    /// the same aircraft before it takes another one on the same link.
    flown: Option<(String, u8)>,
}

/// The bridge's state and the host its engines ask.
pub struct Shared {
    me: std::sync::Weak<Shared>,
    config: BridgeConfig,
    connection: RwLock<String>,
    serial_is_usb: AtomicBool,
    switch_lock: Mutex<()>,
    store: Arc<VehicleStateStore>,
    conn: RwLock<Option<Arc<Connection>>>,
    generation: AtomicU64,
    running: AtomicBool,
    stop_event: AtomicBool,
    run_generation: AtomicU64,
    send_lock: Mutex<()>,
    /// A copy of `state.dialect` for `do_send`, which may run while a caller
    /// still holds `state`. Held to copy it in or out and nothing else.
    wire_dialect: Mutex<Dialect>,
    op_lock: PriorityLock,
    state: Mutex<State>,
    threads: Mutex<Threads>,
    lifecycle: Mutex<()>,
    subs: Mutex<Vec<(u64, crate::protocol::missions::ConsoleSub)>>,
    next_sub: AtomicU64,
    receive: ReceivePath,
    status: StatusEngine,
    requests: RequestsEngine,
    telemetry: TelemetryEngine,
    rtcm: RtcmInjector,
    tlog: TlogSession,
    flight: FlightEngine,
    engines: Engines,
    fleet_tracker: FleetTracker,
    inject_refused_warned: AtomicBool,
    /// The transmit mirror (the forwarder): every frame the bridge itself
    /// sends is copied to it, re-armed on every connection the cycle opens.
    tx_sink: Mutex<Option<crate::tlog::FrameSink>>,
}

/// One link to one vehicle.
#[derive(Clone)]
pub struct Bridge {
    shared: Arc<Shared>,
}

/// Said when a motor test may spin another motor than the one named.
pub const MOTOR_ORDER_UNKNOWN: &str =
    "The test order of this frame is not known to Corvus: another motor than the one named may spin";

impl Bridge {
    /// Are both handles on the same link?
    pub fn same_as(&self, other: &Bridge) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    pub fn new(store: Arc<VehicleStateStore>, config: BridgeConfig) -> Bridge {
        let initial_usb = detect_serial_is_usb(&config.connection);
        Bridge {
            shared: Arc::new_cyclic(|me| Shared {
                me: me.clone(),
                connection: RwLock::new(config.connection.clone()),
                serial_is_usb: AtomicBool::new(initial_usb),
                switch_lock: Mutex::new(()),
                config,
                store,
                conn: RwLock::new(None),
                generation: AtomicU64::new(0),
                running: AtomicBool::new(false),
                stop_event: AtomicBool::new(false),
                run_generation: AtomicU64::new(0),
                send_lock: Mutex::new(()),
                wire_dialect: Mutex::new(dialect_for_stack(Stack::Px4)),
                op_lock: PriorityLock::new(),
                state: Mutex::new(State {
                    target: (1, 1),
                    dialect: dialect_for_stack(Stack::Px4),
                    mav_type: 0,
                    firmware: None,
                    degraded_warned: false,
                    rangefinder_seen: None,
                    last_boot_ms: None,
                    kill_evidence_at: 0.0,
                    position_home_alt: None,
                    home_alt: None,
                    board: (0, 0),
                    param_encoding_declared: String::new(),
                    request_sent: false,
                    mode_values: Vec::new(),
                    last_error: String::new(),
                    reconnect_attempt: 1,
                    autotune_poll_at: 0.0,
                    autotune_heard_at: 0.0,
                    flown: None,
                }),
                threads: Mutex::new(Threads::default()),
                lifecycle: Mutex::new(()),
                subs: Mutex::new(Vec::new()),
                next_sub: AtomicU64::new(1),
                receive: ReceivePath::new(),
                status: StatusEngine::new(),
                requests: RequestsEngine::new(),
                telemetry: TelemetryEngine::new(),
                rtcm: RtcmInjector::new(),
                tlog: TlogSession::new(),
                flight: FlightEngine::new(),
                engines: Engines::new(),
                fleet_tracker: FleetTracker::new(),
                inject_refused_warned: AtomicBool::new(false),
                tx_sink: Mutex::new(None),
            }),
        }
    }

    pub fn store(&self) -> &Arc<VehicleStateStore> {
        &self.shared.store
    }

    /// Starts the connect and receive thread unless a healthy one runs.
    pub fn start(&self) {
        let sh = &self.shared;
        let _life = sh.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        let old = {
            let mut threads = sh.threads.lock().unwrap_or_else(|e| e.into_inner());
            if threads.cycle.as_ref().is_some_and(|t| !t.is_finished()) && sh.running.load(Ordering::SeqCst) {
                // A healthy thread is already running; do not spawn a second.
                return;
            }
            threads.cycle.take()
        };
        // stop() was just called but the old thread has not died yet. Joined
        // without the lock, which that thread may be waiting for.
        join_bounded(old, Duration::from_secs(1));
        // Counted up before the flags allow work again, so a cycle that was
        // given up never takes itself for the new one.
        let generation = sh.run_generation.fetch_add(1, Ordering::SeqCst) + 1;
        sh.stop_event.store(false, Ordering::SeqCst);
        sh.running.store(true, Ordering::SeqCst);
        let me = Arc::clone(sh);
        let cycle = std::thread::Builder::new()
            .name("mavlink".into())
            .spawn(move || me.run(generation))
            .ok();
        sh.threads.lock().unwrap_or_else(|e| e.into_inner()).cycle = cycle;
    }

    /// Stops everything and joins every thread, bounded. Idempotent.
    pub fn stop(&self) {
        let sh = &self.shared;
        let _life = sh.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        sh.running.store(false, Ordering::SeqCst);
        sh.stop_event.store(true, Ordering::SeqCst);
        sh.tlog.stop_tlog(sh.as_ref());
        sh.store.update([("link_status", json!("disconnected"))]);
        sh.engines.shell.stop(sh.as_ref());
        // Mark the vehicle disconnected so every in-flight command bails.
        sh.store.set_disconnected();
        ReceiveHost::cancel_mission_upload(sh.as_ref());
        sh.receive.cancel_pending_commands(sh.as_ref());
        // Taken in a statement of its own: closing may wait for the device, and
        // nobody who asks for the connection must wait with it.
        let conn = sh.conn.write().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(conn) = conn {
            conn.close();
            sh.generation.fetch_add(1, Ordering::SeqCst);
        }
        self.join_workers();
        // Joined without the lock: the cycle needs it on its way out.
        let threads = std::mem::take(&mut *sh.threads.lock().unwrap_or_else(|e| e.into_inner()));
        join_bounded(threads.version_retry, Duration::from_secs(2));
        join_bounded(threads.intervals, Duration::from_secs(2));
        join_bounded(threads.cycle, Duration::from_secs(3));
        join_bounded(threads.heartbeat, Duration::from_secs(2));
        // Again: the cycle may have heard its vehicle between the first time and its end.
        sh.store.set_disconnected();
    }

    pub fn is_connected(&self) -> bool {
        self.shared.link_ready()
    }

    pub fn connection_string(&self) -> String {
        self.shared.connection()
    }

    /// Is the connect and receive cycle live (`start` without `stop`)? A link
    /// that is reconnecting is running and not connected.
    pub fn is_running(&self) -> bool {
        self.shared.running.load(Ordering::SeqCst)
    }

    /// Why `connection` is not a usable connection string, before anything is
    /// torn down for it.
    pub fn validate_connection(&self, connection: &str) -> Result<(), String> {
        validate_connection(connection)
    }

    /// Points the link at `connection`. Another link carries another vehicle,
    /// so the vehicle list forgets the one it knew. Takes effect on the next
    /// `start`.
    pub fn set_connection(&self, connection: &str) -> Result<(), String> {
        validate_connection(connection)?;
        if self.shared.connection() != connection {
            self.shared.fleet_tracker.forget();
            // Another connection may lead to another aircraft with the same
            // system id: its place, version and warnings are not this one's.
            self.shared.store.forget_vehicle();
        }
        let is_usb = detect_serial_is_usb(connection);
        self.shared.serial_is_usb.store(is_usb, Ordering::Relaxed);
        *self.shared.connection.write().unwrap_or_else(|e| e.into_inner()) = connection.to_string();
        Ok(())
    }

    /// Closes the link and opens it again on `connection` as one step. An
    /// unusable spec is refused before anything is torn down.
    pub fn switch_connection(&self, connection: &str) -> Result<(), String> {
        validate_connection(connection)?;
        let _one = self.shared.switch_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.stop();
        self.set_connection(connection)?;
        self.start();
        Ok(())
    }

    /// What the vehicle on this link last said about itself, for the list.
    pub fn fleet_tracker(&self) -> &FleetTracker {
        &self.shared.fleet_tracker
    }

    /// The system this link flies, or None while it flies none.
    pub fn controlled_system(&self) -> Option<i64> {
        self.shared.link_ready().then(|| i64::from(self.shared.st().target.0))
    }

    /// The serial device the link holds, "" for a network link.
    pub fn serial_device(&self) -> String {
        let conn = &self.shared.connection();
        if conn.starts_with("serial:") {
            split_serial_connection(conn).0
        } else {
            String::new()
        }
    }

    pub fn last_error(&self) -> String {
        self.shared.st().last_error.clone()
    }

    /// The target the link flies, as `(system, component)`.
    pub fn target(&self) -> (u8, u8) {
        self.shared.st().target
    }

    pub fn arm(&self, arm: bool) -> bool {
        self.shared.flight.arm(self.shared.as_ref(), arm)
    }

    pub fn set_mode(&self, mode: &str) -> bool {
        self.shared.flight.set_mode(self.shared.as_ref(), mode)
    }

    pub fn takeoff(&self, altitude_agl: f64) -> bool {
        if self.refused(Action::Takeoff) {
            return false;
        }
        self.shared.flight.takeoff(self.shared.as_ref(), altitude_agl)
    }

    pub fn land(&self) -> bool {
        self.shared.flight.land(self.shared.as_ref())
    }

    pub fn rtl(&self) -> bool {
        self.shared.flight.rtl(self.shared.as_ref())
    }

    pub fn hold(&self) -> bool {
        self.shared.flight.hold(self.shared.as_ref())
    }

    /// Where a UDP link that listens is bound, else None. The forwarder asks,
    /// so it never mirrors into this socket.
    pub fn local_udp_address(&self) -> Option<(String, u16)> {
        let connection = &self.shared.connection();
        if !(connection.starts_with("udp:") || connection.starts_with("udpin:")) {
            return None;
        }
        let addr = self.shared.conn()?.local_addr()?;
        Some((addr.ip().to_string(), addr.port()))
    }

    /// Writes one already framed MAVLink message straight to the aircraft: the
    /// entry point of a second ground station. The bytes go through untouched
    /// so its own sequence numbers, system id and signature reach the vehicle.
    /// A frame under Corvus' own id or the vehicle's is refused (what a
    /// forwarding loop hands back).
    pub fn inject_raw(&self, frame: &[u8]) -> bool {
        let sh = &self.shared;
        let Some(conn) = sh.conn() else { return false };
        if frame.is_empty() {
            return false;
        }
        let source = crate::forwarder::frame_source_system(frame);
        let vehicle = sh.st().target.0;
        if source == GCS_SYSTEM_ID || source == vehicle {
            if !sh.inject_refused_warned.swap(true, Ordering::SeqCst) {
                let whose = if source == GCS_SYSTEM_ID {
                    "Corvus' own id"
                } else {
                    "the vehicle's id"
                };
                sh.log_line(
                    "warning",
                    &format!("not forwarding frames from system {source} to the vehicle: that is {whose}"),
                );
            }
            return false;
        }
        let _guard = sh.send_lock.lock().unwrap_or_else(|e| e.into_inner());
        conn.write_raw(frame).is_ok()
    }

    pub fn inject_rtcm(&self, frame: &[u8]) -> bool {
        self.shared.rtcm.inject_rtcm(self.shared.as_ref(), frame)
    }

    pub fn rtcm_stats(&self) -> Value {
        self.shared.rtcm.rtcm_stats(self.shared.as_ref())
    }

    pub fn forget_rtcm_session(&self) {
        self.shared.rtcm.forget_rtcm_session();
    }

    /// Sets a stream rate through the interval command (see `RequestsEngine`).
    pub fn set_message_interval(&self, msg_id: i64, interval_us: i64) -> bool {
        self.shared
            .requests
            .set_message_interval(self.shared.as_ref(), msg_id, interval_us, false)
            .0
    }

    /// Where the tlog being written is, if one is.
    pub fn tlog_path(&self) -> Option<std::path::PathBuf> {
        self.shared.tlog.current_path()
    }

    pub fn set_frame_sink(&self, sink: Option<crate::tlog::FrameSink>) {
        self.shared.tlog.set_frame_sink(sink);
    }

    /// Mirrors everything Corvus itself transmits on the link to `sink`, byte
    /// for byte with the wire: a second station sees Corvus' heartbeats,
    /// parameter requests and mission uploads and does not repeat them. Armed
    /// on the current connection and re-armed on every one the connect cycle
    /// opens, so a reconnect does not silently stop the mirror. Frames
    /// injected on behalf of another station go through `write_raw` and are
    /// not mirrored: the router has already delivered them.
    pub fn set_tx_sink(&self, sink: Option<crate::tlog::FrameSink>) {
        let mut held = self.shared.tx_sink.lock().unwrap_or_else(|e| e.into_inner());
        *held = sink.clone();
        drop(held);
        if let Some(conn) = self.shared.conn() {
            conn.set_tx_observer(sink);
        }
    }

    pub fn add_console_listener(&self, f: impl Fn(&str, &str, &str) + Send + Sync + 'static) -> u64 {
        ReceiveHostConsole::add(
            self.shared.as_ref(),
            Arc::new(move |e: &crate::protocol::missions::ConsoleEntry| f(&e.name, &e.text, &e.level)),
        )
    }
}

struct ReceiveHostConsole;

impl ReceiveHostConsole {
    fn add(sh: &Shared, f: crate::protocol::missions::ConsoleSub) -> u64 {
        let id = sh.next_sub.fetch_add(1, Ordering::SeqCst);
        sh.subs.lock().unwrap_or_else(|e| e.into_inner()).push((id, f));
        id
    }
}

fn join_bounded(handle: Option<JoinHandle<()>>, limit: Duration) {
    let Some(handle) = handle else { return };
    let deadline = std::time::Instant::now() + limit;
    while !handle.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    if handle.is_finished() {
        let _ = handle.join();
    }
}

fn int(v: i64) -> Wv {
    Wv::Int(i128::from(v))
}

impl Shared {
    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn conn(&self) -> Option<Arc<Connection>> {
        self.conn.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn is_serial(&self) -> bool {
        self.connection().starts_with("serial:")
    }

    fn is_radio_link(&self) -> bool {
        self.is_serial() || crate::serial_ports::parse_serial_options(&self.connection()).link == "elrs"
    }

    fn warn_timeout(&self) -> f64 {
        if self.is_radio_link() {
            HEARTBEAT_WARN_TIMEOUT_SERIAL
        } else {
            HEARTBEAT_WARN_TIMEOUT_UDP
        }
    }

    fn drop_timeout(&self) -> f64 {
        if self.is_radio_link() {
            HEARTBEAT_DROP_TIMEOUT_SERIAL
        } else {
            HEARTBEAT_DROP_TIMEOUT_UDP
        }
    }

    /// Stale threshold for the command gate: a briefly degraded link still
    /// refuses new operator commands.
    fn heartbeat_timeout(&self) -> f64 {
        if self.is_radio_link() {
            10.0
        } else {
            HEARTBEAT_TIMEOUT_UDP
        }
    }

    fn connection(&self) -> String {
        self.connection.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn link_ready(&self) -> bool {
        self.conn().is_some()
            && self.store.get("connected").is_some_and(|v| v.as_bool() == Some(true))
            && !self.store.is_stale(self.heartbeat_timeout())
    }

    fn stopping(&self) -> bool {
        self.stop_event.load(Ordering::SeqCst)
    }

    fn superseded(&self, generation: u64) -> bool {
        generation != self.run_generation.load(Ordering::SeqCst)
    }

    /// Whether `stop` has begun. Asked with a worker's slot locked, so `stop`
    /// joins every worker that is started.
    fn ending(&self) -> bool {
        self.stopping() || !self.running.load(Ordering::SeqCst)
    }

    /// Whether the cycle `generation` has to end. The generation is read last:
    /// `start` counts it up before it sets `running`.
    fn is_over(&self, generation: u64) -> bool {
        self.ending() || self.superseded(generation)
    }

    /// Makes `opened` the link's connection, or closes it when the cycle that
    /// opened it is over. Decided under the lock `stop` takes the connection
    /// with, so it either finds this one or was seen here.
    fn adopt(&self, opened: Connection, generation: u64) -> Result<Arc<Connection>, String> {
        let mut conn = self.conn.write().unwrap_or_else(|e| e.into_inner());
        if self.is_over(generation) {
            drop(conn);
            opened.close();
            return Err("superseded by a restart".into());
        }
        let opened = Arc::new(opened);
        *conn = Some(Arc::clone(&opened));
        Ok(opened)
    }

    /// Sleep that returns early when the stop event is set.
    fn interruptible_sleep(&self, seconds: f64) {
        let mut slept = 0.0;
        while slept < seconds {
            if self.stopping() {
                return;
            }
            let chunk = (seconds - slept).min(0.1);
            std::thread::sleep(Duration::from_secs_f64(chunk));
            slept += chunk;
        }
    }

    fn do_send(&self, msg: Message) -> Result<bool, String> {
        // Never `state` here: see `wire_dialect`.
        let dialect = *self.wire_dialect.lock().unwrap_or_else(|e| e.into_inner());
        let field = |name: &str, unset: i64| msg.get(name).and_then(Wv::as_i64).unwrap_or(unset);
        if let Some(why) = dialect.wire_refusal(
            msg.name(),
            field("command", -1),
            field("frame", -1),
            field("mission_type", 0),
        ) {
            return Err(why);
        }
        let _guard = self.send_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(conn) = self.conn() else { return Ok(false) };
        conn.send(&msg).map(|()| true).map_err(|e| e.to_string())
    }

    fn console_publish(&self, name: &str, text: &str, level: &str) {
        self.engines.setup.heard(name, text);
        let entry = crate::protocol::missions::ConsoleEntry {
            name: name.into(),
            text: text.into(),
            level: level.into(),
        };
        let subs: Vec<_> = self
            .subs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, f)| Arc::clone(f))
            .collect();
        for sub in subs {
            sub(&entry);
        }
    }

    fn log_line(&self, level: &str, text: &str) {
        eprintln!("corvus.mavlink {level}: {text}");
    }

    fn set_last_error(&self, text: &str) {
        self.st().last_error = text.to_string();
    }

    /// The mode names this link can command, latched from the dialect.
    fn rebuild_mode_mapping(&self) {
        let mut st = self.st();
        let table = st.dialect.mode_table(
            st.mav_type,
            st.firmware.as_ref().map(|f| [f.0, f.1, f.2]).as_ref().map(|a| &a[..]),
        );
        st.mode_values = table;
    }

    // ------------------------------------------------------------- cycle

    fn run(self: &Arc<Self>, generation: u64) {
        while self.running.load(Ordering::SeqCst) && !self.superseded(generation) {
            let result = self.connect(generation).and_then(|()| {
                self.st().reconnect_attempt = 1;
                self.schedule_message_intervals();
                self.receive_loop(generation)
            });
            let failure = result.err();
            if let Some(e) = &failure {
                if self.running.load(Ordering::SeqCst) && !self.superseded(generation) {
                    self.log_line("error", &format!("MAVLink error: {e}"));
                }
            }
            if self.superseded(generation) {
                self.log_line(
                    "info",
                    "MAVLink cycle superseded by a restart; leaving it to the new one",
                );
                return;
            }
            ReceiveHost::cancel_mission_upload(self.as_ref());
            self.receive.cancel_pending_commands(self.as_ref());
            // Close this cycle's tlog so a reconnect opens a fresh file.
            self.tlog.stop_tlog(self.as_ref());
            let conn = self.conn.write().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(conn) = conn {
                conn.close();
                self.generation.fetch_add(1, Ordering::SeqCst);
            }
            self.store.set_disconnected();
            if self.running.load(Ordering::SeqCst) {
                let attempt = self.st().reconnect_attempt;
                let delay = reconnect_delay(attempt, jitter_unit());
                self.log_line("info", &format!("Reconnecting in {delay:.1}s (attempt {attempt}) …"));
                let mut update = vec![("link_status", json!("reconnecting"))];
                if let Some(e) = &failure {
                    update.push(("link_error", json!(e)));
                }
                self.store.update(update);
                // Interruptible: the backoff reaches 8 s and stop() joins this
                // thread for 3.
                self.interruptible_sleep(delay);
                self.st().reconnect_attempt += 1;
            }
        }
    }

    /// Opens the link and finds the vehicle. `Err` ends the cycle with the
    /// reason the operator sees.
    fn connect(self: &Arc<Self>, generation: u64) -> Result<(), String> {
        let conn_str = self.connection();
        let is_usb = detect_serial_is_usb(&conn_str);
        self.serial_is_usb.store(is_usb, Ordering::Relaxed);
        self.log_line("info", &format!("Connecting to {conn_str} …"));
        {
            let mut st = self.st();
            st.request_sent = false;
            st.param_encoding_declared.clear();
            st.firmware = None;
            st.last_boot_ms = None;
            st.kill_evidence_at = 0.0;
            st.home_alt = None;
            st.position_home_alt = None;
        }
        self.status.forget_link();
        self.engines.params.reset();
        self.engines.shell.reset();
        self.engines.setup.forget_link();
        self.engines.remote_id.forget_session();
        self.engines.missions.forget_link();
        self.engines.missions.forget_vehicle_mission(self.as_ref(), "");
        self.store.update([("prearm_reasons", json!([]))]);
        // Forget the displayed home with the altitude reference: a home marker
        // has to be something the aircraft said in this session or nothing.
        self.store.update([("home", json!([0.0, 0.0]))]);
        self.telemetry.forget_link();
        self.st().degraded_warned = false;
        // A new link may be a new aircraft with a different pack.
        self.telemetry.forget_battery_cells();
        self.telemetry.forget_gnss_integrity(self.as_ref());
        self.store.update([
            ("mission_state", json!("")),
            ("mission_seq", json!(-1)),
            ("mission_reached", json!(-1)),
            ("mission_total", json!(-1)),
        ]);
        self.store.update([
            ("link_status", json!("connecting")),
            ("link_connection", json!(conn_str)),
            ("link_error", json!("")),
        ]);
        let mut opts = Options {
            source_system: GCS_SYSTEM_ID,
            source_component: GCS_COMPONENT_ID,
            udp_timeout: UDP_CLIENT_TIMEOUT_S,
            ..Options::default()
        };
        let device = if self.is_serial() {
            let (device, baud) = split_serial_connection(&conn_str);
            opts.baud = baud;
            let held = crate::serial_ports::parse_serial_options(&conn_str);
            opts.dtr = held.dtr;
            opts.rts = held.rts;
            opts.exclusive = true;
            device
        } else {
            crate::serial_ports::connection_base(&conn_str).to_string()
        };
        // The tries of a TCP link are made here, where the wait between them ends on stop.
        let mut tries = if device.starts_with("tcp:") {
            std::mem::replace(&mut opts.retries, 1)
        } else {
            1
        };
        let opened = loop {
            tries -= 1;
            match open(&device, &opts) {
                Err(corvus_link::plain::connection::ConnectError::Io(_)) if tries > 0 => {
                    self.interruptible_sleep(opts.reconnect_delay);
                    if self.is_over(generation) {
                        return Err("superseded by a restart".into());
                    }
                }
                other => break other,
            }
        };
        let opened = match opened {
            Ok(c) => c,
            Err(e) => {
                let message = if self.is_serial() {
                    serial_open_message(&device, &e)
                } else if matches!(&e, corvus_link::plain::connection::ConnectError::Io(io) if io.kind() == std::io::ErrorKind::AddrInUse)
                {
                    format!(
                        "{conn_str}: port already in use by another program (QGroundControl, MAVROS/MAVSDK or a second Corvus). Close it or connect on a different port"
                    )
                } else {
                    e.to_string()
                };
                self.store.update([("link_error", json!(message))]);
                return Err(message);
            }
        };
        // Opening can block long enough for stop() to give up on this thread
        // and a new start() to begin. Then this connection is nobody's.
        let opened = self.adopt(opened, generation)?;
        self.generation.fetch_add(1, Ordering::SeqCst);
        // The transmit mirror is armed per connection: a reconnect must not
        // silently stop it. Before the first heartbeat, so that one is
        // mirrored too.
        if let Some(sink) = self.tx_sink.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            opened.set_tx_observer(Some(sink));
        }
        self.requests.apply_signing(self.as_ref())?;
        // Speak first, then listen: a far end that waits to hear from a station
        // and a station that waits for the vehicle would each wait for the
        // other until the heartbeat wait gave up, on every reconnect.
        self.send_gcs_heartbeat();
        self.start_gcs_heartbeat();
        self.log_line("info", "Waiting for heartbeat …");
        let flown = self
            .st()
            .flown
            .clone()
            .filter(|(on, _)| *on == conn_str)
            .map(|(_, system)| system);
        let Some((system, component, hb)) = self.wait_vehicle_heartbeat(&opened, HEARTBEAT_WAIT_S, generation, flown)
        else {
            return Err("No heartbeat received".into());
        };
        self.st().flown = Some((conn_str.clone(), system));
        {
            let mut st = self.st();
            st.target = (
                if system == 0 { 1 } else { system },
                if component == 0 { 1 } else { component },
            );
        }
        self.receive.reset_ignored_systems();
        let target = self.st().target;
        // The vehicle list is this one vehicle from now on; whatever the link
        // carried before (another aircraft on the same radio) is gone.
        self.fleet_tracker
            .set_firmware_hint(&crate::serial_ports::parse_serial_options(&conn_str).firmware);
        self.fleet_tracker.bind(i64::from(target.0), i64::from(target.1));
        self.fleet_tracker.observe(
            &Frame {
                payload: Payload::Message(&hb),
                system: i64::from(system),
                component: i64::from(component),
                raw: None,
            },
            true,
            None,
        );
        let autopilot = hb.get("autopilot").and_then(Wv::as_i64).unwrap_or(0);
        let mav_type = hb.get("type").and_then(Wv::as_i64).unwrap_or(0);
        ReceiveHost::latch_dialect(self.as_ref(), autopilot, mav_type);
        let base_mode = hb.get("base_mode").and_then(Wv::as_i64).unwrap_or(0);
        let custom_mode = hb.get("custom_mode").and_then(Wv::as_i64).unwrap_or(0);
        let armed = base_mode & constant_or("MAV_MODE_FLAG_SAFETY_ARMED", 128) != 0;
        let dialect = self.st().dialect;
        let mode = dialect.decode_mode(custom_mode, base_mode, mav_type);
        let vehicle_id = format!("{}:{}", self.config.link_id, target.0);
        let previous = self
            .store
            .get("vehicle_id")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if !previous.is_empty() && previous != vehicle_id {
            // Another aircraft than the one this store described.
            self.store.forget_vehicle();
            if let Some(before) = flown.filter(|before| *before != system) {
                let text = format!(
                    "This link lost vehicle {before} and now flies vehicle {system}. Every command goes to vehicle {system}"
                );
                self.console_publish("LINK", &text, "warning");
                self.store.merge_warning(&text, "critical", None, MAX_WARNINGS, None);
            }
        }
        self.log_line(
            "info",
            &format!(
                "Heartbeat: sys={} comp={} {} mode={mode}",
                target.0,
                target.1,
                dialect.label()
            ),
        );
        // A cycle stop() gave up on says nothing about the link any more.
        if self.is_over(generation) {
            return Err("superseded by a restart".into());
        }
        self.store.update([
            ("connected", json!(true)),
            ("vehicle_type", json!(crate::protocol::receive::mav_type_name(mav_type))),
            (
                "autopilot",
                json!(dialect.autopilot_name(crate::protocol::receive::mav_autopilot_name(autopilot))),
            ),
            ("armed", json!(armed)),
            ("mode", json!(mode)),
            ("mode_label", json!(dialect.mode_label(&mode))),
            ("link_status", json!("connected")),
            ("link_error", json!("")),
            ("autopilot_stack", json!(dialect.stack().as_str())),
            ("vehicle_id", json!(vehicle_id)),
        ]);
        self.store.heartbeat();
        self.rebuild_mode_mapping();
        // A serial link asks up front for the legacy stream set: it is point to
        // point, and a 57 kbps radio must not hold the HUD empty for a command
        // round trip. On UDP it waits until the interval requests prove it is
        // needed. Per message intervals are deferred until the receive loop
        // drains the socket, or every COMMAND_ACK would time out.
        if RequestsHost::is_slow_link(self.as_ref()) {
            self.requests.request_streams(self.as_ref());
        }
        self.requests.request_version(self.as_ref());
        self.requests.request_home(self.as_ref());
        // A fresh tlog for this flight session.
        self.tlog.start_tlog(&(Arc::clone(self) as Arc<dyn TlogHost>));
        Ok(())
    }

    /// The first HEARTBEAT from an actual autopilot, within `timeout`. A wait
    /// that matches on type alone hands back whichever heartbeat lands first,
    /// and behind mavlink-router that is QGroundControl's: every command would
    /// then be addressed to a ground station while the dot stays green.
    fn wait_vehicle_heartbeat(
        &self,
        conn: &Arc<Connection>,
        timeout: f64,
        generation: u64,
        flown: Option<u8>,
    ) -> Option<(u8, u8, Message)> {
        let deadline = clock::monotonic() + timeout;
        // Another aircraft than the one flown, and when it was first heard.
        let mut other: Option<(f64, (u8, u8, Message))> = None;
        loop {
            if let Some((_, found)) = other
                .take_if(|(at, _)| clock::monotonic() - *at > FLOWN_VEHICLE_WAIT_S || clock::monotonic() >= deadline)
            {
                return Some(found);
            }
            if self.stopping() || self.superseded(generation) {
                return None;
            }
            let remaining = deadline - clock::monotonic();
            if remaining <= 0.0 {
                return None;
            }
            let wait_for = remaining.min(1.0);
            let from = clock::monotonic();
            let got = match conn.recv(Duration::from_secs_f64(wait_for)) {
                Ok(frames) => frames,
                Err(_) => return None,
            };
            // Empty does not mean silent: a read may end inside a frame, or
            // hold only a message this build does not know.
            if got.is_empty() && clock::monotonic() - from < 0.005 {
                std::thread::sleep(Duration::from_millis(5));
            }
            for r in got {
                let Ok(msg) = r.message else { continue };
                if msg.name() != "HEARTBEAT" {
                    continue;
                }
                let frame = Frame {
                    payload: Payload::Message(&msg),
                    system: i64::from(r.frame.sysid),
                    component: i64::from(r.frame.compid),
                    raw: None,
                };
                if is_vehicle_heartbeat(&frame) {
                    let found = (r.frame.sysid, r.frame.compid, msg);
                    if flown.is_none_or(|system| system == found.0) {
                        return Some(found);
                    }
                    if other.is_none() {
                        other = Some((clock::monotonic(), found));
                    }
                    continue;
                }
                self.log_line(
                    "info",
                    &format!(
                        "ignoring heartbeat from sys={} comp={}: not an autopilot",
                        r.frame.sysid, r.frame.compid
                    ),
                );
            }
        }
    }

    fn receive_loop(self: &Arc<Self>, generation: u64) -> Result<(), String> {
        let mut consecutive_errors = 0;
        while self.running.load(Ordering::SeqCst) && !self.superseded(generation) {
            let Some(conn) = self.conn() else { return Ok(()) };
            if self.store.is_stale(self.warn_timeout()) {
                if self.store.is_stale(self.drop_timeout()) {
                    return Err("heartbeat timeout".into());
                }
                self.receive.mark_degraded_once(self.as_ref());
            }
            match conn.recv(Duration::from_secs(1)) {
                Ok(frames) => {
                    consecutive_errors = 0;
                    self.status.cleanup_statustext_chunks(clock::monotonic());
                    for r in frames {
                        // Connection swapped under us during recv: drop it.
                        if !self.conn().is_some_and(|c| Arc::ptr_eq(&c, &conn)) {
                            break;
                        }
                        let Ok(msg) = r.message else { continue };
                        let frame = Frame {
                            payload: Payload::Message(&msg),
                            system: i64::from(r.frame.sysid),
                            component: i64::from(r.frame.compid),
                            raw: Some(&r.frame.raw),
                        };
                        *self.engines.rx_source.lock().unwrap_or_else(|e| e.into_inner()) =
                            (frame.system, frame.component);
                        self.receive.process_frame(self.as_ref(), &frame);
                    }
                }
                Err(e) => {
                    if conn.is_closed() || !self.running.load(Ordering::SeqCst) {
                        return Err(e.to_string());
                    }
                    consecutive_errors += 1;
                    self.log_line("debug", &format!("recv error ({consecutive_errors} in a row): {e}"));
                    // Unplug the USB cable and the read fails the instant it is
                    // made: count the failures, back off, and end the cycle so
                    // the reconnect path takes over instead of spinning a core.
                    if consecutive_errors >= crate::protocol::receive::RECV_ERROR_LIMIT {
                        return Err(format!("link read failed: {e}"));
                    }
                    self.interruptible_sleep(crate::protocol::receive::RECV_ERROR_BACKOFF_S);
                }
            }
            if self.store.is_stale(self.warn_timeout()) {
                if self.store.is_stale(self.drop_timeout()) {
                    return Err("heartbeat timeout".into());
                }
                self.receive.mark_degraded_once(self.as_ref());
            }
        }
        Ok(())
    }

    fn send_gcs_heartbeat(&self) -> bool {
        let msg = Message::named("HEARTBEAT", corvus_link::plain::defs::Wire::V2)
            .expect("the all dialect has HEARTBEAT")
            .with("type", int(constant_or("MAV_TYPE_GCS", 6)))
            .with("autopilot", int(constant_or("MAV_AUTOPILOT_INVALID", 8)))
            .with("base_mode", int(0))
            .with("custom_mode", int(0))
            .with("system_status", int(0))
            .with("mavlink_version", int(3));
        matches!(self.do_send(msg), Ok(true))
    }

    fn start_gcs_heartbeat(self: &Arc<Self>) {
        let mut threads = self.threads.lock().unwrap_or_else(|e| e.into_inner());
        if self.ending() || threads.heartbeat.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let me = Arc::clone(self);
        threads.heartbeat = std::thread::Builder::new()
            .name("gcs-hb".into())
            .spawn(move || me.gcs_hb_loop())
            .ok();
    }

    /// Runs while the bridge runs, whatever the link status: a degraded link
    /// must not stop the GCS heartbeat, or the autopilot drops us while we wait
    /// for its heartbeat to return.
    fn gcs_hb_loop(&self) {
        while self.running.load(Ordering::SeqCst) && !self.stopping() {
            if self.conn().is_none() {
                self.interruptible_sleep(1.0);
                continue;
            }
            self.send_gcs_heartbeat();
            // Remote ID rides the heartbeat: both stacks want the identity at
            // about 1 Hz and fail the pre-arm check when it stops, which is this
            // loop's cadence and lifetime, and a second worker would be a
            // second thing to join. The vehicle must be known: the identity is
            // addressed to it.
            if self.store.get("connected").is_some_and(|v| v.as_bool() == Some(true)) {
                self.engines.remote_id.send_remote_id(self);
            }
            // The autotune poll rides the heartbeat for the same reason: it is
            // the bridge's own steady cadence and lifetime, and the tune is
            // silent unless the command keeps arriving.
            let next = clock::monotonic() + 1.0;
            loop {
                self.autotune_poll_tick();
                let left = next - clock::monotonic();
                if left <= 0.0 || self.stopping() || !self.running.load(Ordering::SeqCst) {
                    break;
                }
                self.interruptible_sleep(left.min(AUTOTUNE_POLL_S));
            }
        }
    }

    /// Polls a running command-style autotune: PX4 answers
    /// `DO_AUTOTUNE_ENABLE` only when spoken to, with the tune's progress in
    /// the ack, so the bridge re-sends the command while the store says the
    /// tune runs. Fire and forget, so the poll takes no command lock and
    /// never queues in front of an operator command; the ack flows back
    /// through the receive path. The state leaving "running" (or the link
    /// dropping, which the store marks) ends the polling by itself.
    fn autotune_poll_tick(&self) {
        if self.stopping() {
            return;
        }
        let (dialect, mav_type) = {
            let st = self.st();
            (st.dialect, st.mav_type)
        };
        if dialect.autotune_style() != "command" {
            return;
        }
        let running = self
            .store
            .get("autotune_state")
            .is_some_and(|v| v.as_str() == Some("running"));
        let silent = {
            let mut st = self.st();
            let now = clock::monotonic();
            // A little under the period, or a late wake would skip every other poll.
            if !running || now - st.autotune_poll_at < AUTOTUNE_POLL_S * 0.8 {
                return;
            }
            st.autotune_poll_at = now;
            now - st.autotune_heard_at > AUTOTUNE_PROOF_S
        };
        if silent {
            self.engines.setup.lose_autotune(self);
            return;
        }
        let plan = dialect.autotune_plan(mav_type, true);
        if !plan.ok() {
            return;
        }
        let mut params = plan.params.clone();
        params.resize(7, f64::NAN);
        let mut msg = targeted("COMMAND_LONG", self.st().target)
            .with("command", int(plan.command))
            .with("confirmation", int(0));
        for (i, value) in params.iter().take(7).enumerate() {
            msg = msg.with(&format!("param{}", i + 1), Wv::Float(*value));
        }
        if let Err(e) = self.do_send(msg) {
            self.log_line("warning", &format!("autotune poll failed: {e}"));
        }
    }

    /// Defers the ACK confirmed interval requests until the receive loop is
    /// running: sent from connect, every COMMAND_ACK timed out.
    fn schedule_message_intervals(self: &Arc<Self>) {
        let mut threads = self.threads.lock().unwrap_or_else(|e| e.into_inner());
        if self.ending() || threads.intervals.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let me = Arc::clone(self);
        threads.intervals = std::thread::Builder::new()
            .name("mavlink-intervals".into())
            .spawn(move || {
                // Let the receive loop start draining the socket first.
                me.interruptible_sleep(0.05);
                if !me.running.load(Ordering::SeqCst) || me.conn().is_none() || me.stopping() {
                    return;
                }
                me.requests.request_message_intervals(me.as_ref());
                me.requests.check_gcs_authority(me.as_ref());
            })
            .ok();
    }

    /// One delayed AUTOPILOT_VERSION retry if the first got no reply: PX4
    /// v1.18 SITL answers the capabilities command with UNSUPPORTED.
    fn schedule_version_retry_thread(self: &Arc<Self>) {
        let mut threads = self.threads.lock().unwrap_or_else(|e| e.into_inner());
        if self.ending() || threads.version_retry.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let me = Arc::clone(self);
        threads.version_retry = std::thread::Builder::new()
            .name("px4-ver-retry".into())
            .spawn(move || {
                me.interruptible_sleep(4.0);
                if !me.running.load(Ordering::SeqCst) || me.conn().is_none() {
                    return;
                }
                // This connection's own answer: the store may still show the
                // version from before the link dropped.
                if me.st().firmware.is_some() {
                    return;
                }
                let nan = f64::NAN;
                let mut msg = targeted("COMMAND_LONG", me.st().target)
                    .with("command", int(constant_or("MAV_CMD_REQUEST_MESSAGE", 512)))
                    .with("confirmation", int(0));
                let params = [MSG_ID_AUTOPILOT_VERSION as f64, nan, nan, nan, nan, nan, nan];
                for (i, p) in params.iter().enumerate() {
                    msg = msg.with(&format!("param{}", i + 1), Wv::Float(*p));
                }
                let _ = me.do_send(msg);
                let target = me.st().target;
                let _ = me.do_send(targeted("AUTOPILOT_VERSION_REQUEST", target));
            })
            .ok();
    }
}

// ------------------------------------------------------------------ hosts

fn signing_key_from_file() -> Result<Option<Vec<u8>>, String> {
    let path = std::env::var("CORVUS_MAVLINK_SIGNING_KEY_FILE").unwrap_or_default();
    let path = path.trim();
    if path.is_empty() {
        return Ok(None);
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("MAVLink signing key path is not a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 {
            return Err("MAVLink signing key file must have mode 0600".into());
        }
        // SAFETY: getuid takes nothing and cannot fail.
        if meta.uid() != unsafe { libc::getuid() } {
            return Err("MAVLink signing key file must be owned by this user".into());
        }
    }
    let mut data = std::fs::read(path).map_err(|e| e.to_string())?;
    data.truncate(129);
    let trimmed: Vec<u8> = data.trim_ascii().to_vec();
    let key = if data.len() == 32 {
        data
    } else if trimmed.len() == 64 && trimmed.is_ascii() {
        let text = std::str::from_utf8(&trimmed)
            .map_err(|_| "MAVLink signing key must be 32 raw bytes or 64 hex characters")?;
        (0..32)
            .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16))
            .collect::<Result<Vec<u8>, _>>()
            .map_err(|_| "MAVLink signing key must be 32 raw bytes or 64 hex characters".to_string())?
    } else {
        return Err("MAVLink signing key must be 32 raw bytes or 64 hex characters".into());
    };
    if key.iter().all(|b| *b == 0) {
        return Err("MAVLink signing key must not be all zero".into());
    }
    Ok(Some(key))
}

impl TlogHost for Shared {
    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
    fn conn_string(&self) -> String {
        self.connection()
    }
    fn log_dir(&self) -> std::path::PathBuf {
        self.config.log_dir.clone()
    }
    fn log(&self, level: &str, text: &str) {
        self.log_line(level, text);
    }
    fn request_version(&self) {
        self.requests.request_version(self);
    }
}

impl RtcmHost for Shared {
    fn connection_ready(&self) -> bool {
        self.link_ready()
    }
    fn send(&self, msg: Message) -> Result<bool, String> {
        self.do_send(msg)
    }
    fn now(&self) -> f64 {
        clock::monotonic()
    }
    fn log(&self, level: &str, text: &str) {
        self.log_line(level, text);
    }
}

impl TelemetryHost for Shared {
    fn store_update(&self, fields: Map<String, Value>) {
        self.store.update(fields);
    }
    fn rc_channels(&self) -> Vec<i64> {
        self.store
            .get("rc_channels")
            .and_then(|v| v.as_array().map(|a| a.iter().filter_map(Value::as_i64).collect()))
            .unwrap_or_default()
    }
    fn target_system(&self) -> i64 {
        i64::from(self.st().target.0)
    }
    fn lock(&self) -> &PriorityLock {
        &self.op_lock
    }
    fn set_error(&self, text: &str) {
        self.set_last_error(text);
    }
    fn connection_ready(&self) -> bool {
        self.link_ready()
    }
    fn set_message_interval(&self, msg_id: i64, interval_us: i64) -> bool {
        self.requests.set_message_interval(self, msg_id, interval_us, false).0
    }
    fn message_interval(&self, msg_id: i64) -> i64 {
        crate::protocol::requests::message_intervals_for(RequestsHost::link_budget(self))
            .into_iter()
            .find(|(id, _)| *id == msg_id)
            .map_or(0, |(_, us)| us)
    }
    fn is_slow_link(&self) -> bool {
        RequestsHost::is_slow_link(self)
    }
    fn forget_rangefinder(&self) {
        self.st().rangefinder_seen = None;
    }
}

impl StatusHost for Shared {
    fn now(&self) -> f64 {
        clock::monotonic()
    }
    fn console(&self, source: &str, text: &str, level: &str) {
        self.console_publish(source, text, level);
    }
    fn log(&self, level: &str, text: &str) {
        self.log_line(level, text);
    }
    fn dialect(&self) -> Dialect {
        self.st().dialect
    }
    fn store_update(&self, fields: Map<String, Value>) {
        self.store.update(fields);
    }
    fn armed(&self) -> bool {
        self.store.get("armed").is_some_and(|v| v.as_bool() == Some(true))
    }
    fn kill_switch(&self) -> bool {
        self.store.get("kill_switch").is_some_and(|v| v.as_bool() == Some(true))
    }
    fn autotune_running(&self) -> bool {
        self.store
            .get("autotune_state")
            .is_some_and(|v| v.as_str() == Some("running"))
    }
    fn resolve_warnings(&self, kinds: &[&str]) {
        self.store.resolve_warnings(kinds);
    }
    fn merge_warning(&self, text: &str, level: &str, event: Option<&str>) {
        self.store.merge_warning(text, level, None, MAX_WARNINGS, event);
    }
    fn kill_evidence_at(&self) -> f64 {
        self.st().kill_evidence_at
    }
    fn set_kill_evidence_at(&self, at: f64) {
        self.st().kill_evidence_at = at;
    }
    fn target(&self) -> (u8, u8) {
        self.st().target
    }
    fn has_connection(&self) -> bool {
        self.conn().is_some()
    }
    fn send(&self, msg: Message) -> Result<bool, String> {
        self.do_send(msg)
    }
}

impl RequestsHost for Shared {
    fn is_slow_link(&self) -> bool {
        // Direct USB flight controllers get full stream and parameter budgets;
        // radios (including ExpressLRS over TX Backpack UDP) and unidentified
        // serial ports are throttled.
        self.link_budget() != LinkBudget::Wide
    }
    fn link_budget(&self) -> LinkBudget {
        let conn = self.connection();
        let budget = link_budget_of(&conn);
        if budget == LinkBudget::Radio
            && self.serial_is_usb.load(Ordering::Relaxed)
            && crate::serial_ports::parse_serial_options(&conn).link != "elrs"
        {
            return LinkBudget::Wide;
        }
        budget
    }
    fn has_connection(&self) -> bool {
        self.conn().is_some()
    }
    fn send(&self, msg: Message) -> Result<bool, String> {
        self.do_send(msg)
    }
    fn target(&self) -> (u8, u8) {
        self.st().target
    }
    fn request_sent(&self) -> bool {
        self.st().request_sent
    }
    fn set_request_sent(&self, sent: bool) {
        self.st().request_sent = sent;
    }
    fn dialect(&self) -> Dialect {
        self.st().dialect
    }
    fn connection_ready(&self) -> bool {
        self.link_ready()
    }
    fn lock(&self) -> &PriorityLock {
        &self.op_lock
    }
    fn set_error(&self, text: &str) {
        self.set_last_error(text);
    }
    fn console(&self, source: &str, text: &str, level: &str) {
        self.console_publish(source, text, level);
    }
    fn log(&self, level: &str, text: &str) {
        self.log_line(level, text);
    }
    fn store_warning(&self, text: &str, level: &str) {
        self.store.merge_warning(text, level, None, MAX_WARNINGS, None);
    }
    fn command_failure(&self, action: &str, result: i64) -> bool {
        FlightHost::command_failure(self, action, result)
    }
    fn send_command(&self, command: i64, params: &[f64], timeout: f64, retries: i64) -> i64 {
        self.receive
            .send_command_and_wait(self, command, params, timeout, retries, false, &[])
    }
    fn fetch_params(&self, names: &[&str], timeout: f64) -> Vec<(String, f64)> {
        let wanted: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
        self.engines
            .params
            .fetch_params(self, &wanted, timeout, false)
            .into_iter()
            .collect()
    }
    fn schedule_version_retry(&self) {
        if let Some(me) = self.me.upgrade() {
            me.schedule_version_retry_thread();
        }
    }
    fn store_update(&self, fields: Map<String, Value>) {
        self.store.update(fields);
    }
    fn load_signing_key(&self) -> Result<Option<Vec<u8>>, String> {
        signing_key_from_file()
    }
    fn wire_is_mavlink2(&self) -> bool {
        self.conn().is_none_or(|c| c.proto() == Proto::V2)
    }
    fn switch_to_mavlink2(&self) -> Result<(), String> {
        if let Some(c) = self.conn() {
            c.set_proto(Proto::V2);
        }
        Ok(())
    }
    fn setup_signing(&self, key: &[u8]) -> Result<(), String> {
        let key: [u8; 32] = key.try_into().map_err(|_| "a signing key is 32 bytes".to_string())?;
        // 10 microsecond units since 2015-01-01.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs_f64();
        let stamp = ((now - 1_420_070_400.0) * 100_000.0) as u64;
        if let Some(c) = self.conn() {
            c.set_signing(Some(Signing::new(key, 0, stamp)));
        }
        Ok(())
    }
    fn conn_string(&self) -> String {
        self.connection()
    }
}

impl FlightHost for Shared {
    fn connection_ready(&self) -> bool {
        self.link_ready()
    }
    fn set_error(&self, text: &str) {
        self.set_last_error(text);
    }
    fn last_error(&self) -> String {
        self.st().last_error.clone()
    }
    fn console(&self, source: &str, text: &str, level: &str) {
        self.console_publish(source, text, level);
    }
    fn log(&self, level: &str, text: &str) {
        self.log_line(level, text);
    }
    fn store_warning(&self, text: &str, level: &str) {
        self.store.merge_warning(text, level, None, MAX_WARNINGS, None);
    }
    fn command_failure(&self, action: &str, result: i64) -> bool {
        let mut text = format!("{action} failed: {}", crate::protocol::common::result_text(result));
        let hint = self.st().dialect.no_answer_hint();
        if result == -1 && !hint.is_empty() {
            text.push_str(&format!(". {hint}"));
        }
        self.set_last_error(&text);
        self.console_publish(&action.to_uppercase(), &text, "error");
        let level = if matches!(result, -3 | -2 | -1 | 1) {
            "warning"
        } else {
            "critical"
        };
        self.store.merge_warning(&text, level, None, MAX_WARNINGS, None);
        false
    }
    fn send_command(&self, command: i64, params: &[f64], timeout: f64, retries: i64, accept_in_progress: bool) -> i64 {
        self.receive
            .send_command_and_wait(self, command, params, timeout, retries, accept_in_progress, &[])
    }
    fn send_command_int(
        &self,
        command: i64,
        frame: i64,
        params: &[f64],
        x: i64,
        y: i64,
        z: f64,
        timeout: f64,
        retries: i64,
    ) -> i64 {
        self.receive
            .send_command_int_and_wait(self, command, frame, params, x, y, z, timeout, retries)
    }
    fn send(&self, msg: Message) -> Result<bool, String> {
        self.do_send(msg)
    }
    fn target(&self) -> (u8, u8) {
        self.st().target
    }
    fn lock(&self) -> &PriorityLock {
        &self.op_lock
    }
    fn now(&self) -> f64 {
        clock::monotonic()
    }
    fn sleep(&self, seconds: f64) {
        std::thread::sleep(Duration::from_secs_f64(seconds.max(0.0)));
    }
    fn stopping(&self) -> bool {
        self.stopping()
    }
    fn snapshot(&self) -> FlightSnapshot {
        let get = |k: &str| self.store.get(k);
        FlightSnapshot {
            connected: get("connected").is_some_and(|v| v.as_bool() == Some(true)),
            armed: get("armed").is_some_and(|v| v.as_bool() == Some(true)),
            mode: get("mode")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
            landed_state: get("landed_state").and_then(|v| v.as_i64()),
            altitude_agl: get("altitude_agl").and_then(|v| v.as_f64()).unwrap_or(0.0),
        }
    }
    fn is_stale(&self, timeout: f64) -> bool {
        self.store.is_stale(timeout)
    }
    fn dialect(&self) -> Dialect {
        self.st().dialect
    }
    fn mav_type(&self) -> i64 {
        self.st().mav_type
    }
    fn mode_command(&self, mode: &str) -> Option<ModeCommand> {
        self.st().mode_values.iter().find(|(n, _)| n == mode).map(|(_, c)| *c)
    }
    fn has_modes(&self) -> bool {
        !self.st().mode_values.is_empty()
    }
    fn modes_unsupported(&self) -> bool {
        matches!(self.st().dialect.stack(), Stack::Generic | Stack::Betaflight)
    }
    fn home_alt_amsl(&self) -> Option<f64> {
        self.st().home_alt
    }
    fn position_home_alt_amsl(&self) -> Option<f64> {
        self.st().position_home_alt
    }
    fn request_home(&self) {
        self.requests.request_home(self);
    }
    fn validate_fly_to_points(&self, points: &Value) -> Option<Vec<(f64, f64, f64)>> {
        let ground = crate::dialect::is_ground_vehicle(self.st().mav_type);
        validate_fly_to_points(points, ground, &|text| self.set_last_error(text))
    }
    fn takeoff_item_position(&self, first: (f64, f64, f64)) -> (f64, f64) {
        takeoff_item_position(first, &self.store_list("position"), &self.store_list("home"))
    }
    fn build_mission_item_spec(
        &self,
        seq: i64,
        command: i64,
        lat: f64,
        lon: f64,
        alt: f64,
        p1: f64,
        p2: f64,
        p3: f64,
        p4: f64,
    ) -> MissionItem {
        build_mission_item_spec(seq, command, lat, lon, alt, p1, p2, p3, p4, None)
    }
    fn with_mission_home_slot(&self, items: Vec<MissionItem>) -> Vec<MissionItem> {
        let (dialect, home_alt) = {
            let st = self.st();
            (st.dialect, st.home_alt)
        };
        with_mission_home_slot(items, &dialect, &self.store_list("home"), home_alt)
    }
    fn upload_mission(&self, items: &[MissionItem]) -> i64 {
        self.engines.missions.upload_mission(self, items, 0)
    }
    fn mission_ack_to_result(&self, ack: i64) -> i64 {
        mission_ack_to_result(ack)
    }
    fn note_vehicle_mission_cleared(&self) {
        self.engines.missions.note_vehicle_mission(self, None);
    }
}

impl Shared {
    fn store_list(&self, key: &str) -> Vec<f64> {
        self.store
            .get(key)
            .and_then(|v| v.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()))
            .unwrap_or_default()
    }
}

impl ReceiveHost for Shared {
    fn early_ack_settle_s(&self, command: i64) -> f64 {
        let (dialect, firmware) = {
            let st = self.st();
            (st.dialect, st.firmware)
        };
        let settle = dialect.early_ack_settle_s(command, firmware);
        if RequestsHost::is_slow_link(self) {
            settle * 2.0
        } else {
            settle
        }
    }
    fn target(&self) -> (u8, u8) {
        self.st().target
    }
    fn link_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
    fn has_connection(&self) -> bool {
        self.conn().is_some()
    }
    fn source_ids(&self) -> (i64, i64) {
        (i64::from(GCS_SYSTEM_ID), i64::from(GCS_COMPONENT_ID))
    }
    fn connection_ready(&self) -> bool {
        self.link_ready()
    }
    fn send(&self, msg: Message) -> Result<bool, String> {
        self.do_send(msg)
    }
    fn lock(&self) -> &PriorityLock {
        &self.op_lock
    }
    fn now(&self) -> f64 {
        clock::monotonic()
    }
    fn console(&self, source: &str, text: &str, level: &str) {
        self.console_publish(source, text, level);
    }
    fn log(&self, level: &str, text: &str) {
        self.log_line(level, text);
    }
    fn store_heartbeat(&self) -> f64 {
        self.store.heartbeat()
    }
    fn store_update(&self, fields: Map<String, Value>) {
        self.store.update(fields);
    }
    fn store_flags(&self) -> StoreFlags {
        let get = |k: &str| self.store.get(k);
        let flag = |k: &str| get(k).is_some_and(|v| v.as_bool() == Some(true));
        StoreFlags {
            armed: flag("armed"),
            kill_switch: flag("kill_switch"),
            flight_termination: flag("flight_termination"),
            mode: get("mode")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
            autotune_running: get("autotune_state").is_some_and(|v| v.as_str() == Some("running")),
        }
    }
    fn resolve_warnings(&self, kinds: &[&str]) {
        self.store.resolve_warnings(kinds);
    }
    fn armed_now(&self) -> bool {
        self.store.get("armed").is_some_and(|v| v.as_bool() == Some(true))
    }
    fn dialect(&self) -> Dialect {
        self.st().dialect
    }
    fn latch_dialect(&self, autopilot: i64, mav_type: i64) -> bool {
        let conn = self.connection();
        let mut st = self.st();
        let hint = crate::serial_ports::parse_serial_options(&conn).firmware;
        let dialect = dialect_for_id_hinted(autopilot, &hint);
        let changed = dialect != st.dialect || mav_type != st.mav_type;
        if dialect != st.dialect {
            // Another stack's release number says nothing about this one.
            st.firmware = None;
        }
        st.dialect = dialect;
        *self.wire_dialect.lock().unwrap_or_else(|e| e.into_inner()) = dialect;
        st.mav_type = mav_type;
        changed
    }
    fn build_mode_mapping(&self) {
        self.rebuild_mode_mapping();
    }
    fn firmware_version(&self) -> Option<(i64, i64, i64)> {
        self.st().firmware
    }
    fn set_firmware_version(&self, version: (i64, i64, i64)) {
        self.st().firmware = Some(version);
    }
    fn set_board_ids(&self, vendor: i64, product: i64) {
        self.st().board = (vendor, product);
    }
    fn set_param_encoding_declared(&self, encoding: &str) {
        self.st().param_encoding_declared = encoding.into();
    }
    fn rangefinder_seen(&self) -> Option<f64> {
        self.st().rangefinder_seen
    }
    fn set_rangefinder_seen(&self, at: Option<f64>) {
        self.st().rangefinder_seen = at;
    }
    fn degraded_warned(&self) -> bool {
        self.st().degraded_warned
    }
    fn set_degraded_warned(&self, warned: bool) {
        self.st().degraded_warned = warned;
    }
    fn warn_timeout(&self) -> f64 {
        Shared::warn_timeout(self)
    }
    fn set_kill_evidence(&self, at: f64) {
        self.st().kill_evidence_at = at;
    }
    fn last_boot_ms(&self) -> Option<i64> {
        self.st().last_boot_ms
    }
    fn set_last_boot_ms(&self, ms: i64) {
        self.st().last_boot_ms = Some(ms);
    }
    fn set_position_home_alt_amsl(&self, metres: f64) {
        self.st().position_home_alt = Some(metres);
    }
    fn set_home_alt_amsl(&self, metres: f64) {
        self.st().home_alt = Some(metres);
    }
    fn observe_fleet(&self, frame: &Frame, vehicle_heartbeat: bool) {
        self.fleet_tracker.observe(frame, vehicle_heartbeat, None);
    }
    fn write_tlog(&self, frame: &Frame) {
        self.tlog.write_tlog(frame.raw);
    }
    fn record_scope(&self, frame: &Frame) {
        if let Payload::Message(m) = &frame.payload {
            self.engines
                .scope
                .record(m, frame.system, frame.component, frame.raw.map_or(0, <[u8]>::len));
        }
    }
    fn handle_autotune_ack(&self, result: i64, progress: i64) {
        self.engines.setup.handle_autotune_ack(self, result, progress);
    }
    fn handle_autotune_left(&self, mode: &str) {
        self.engines.setup.note_autotune_left(self, mode);
    }
    fn handle_mission_request(&self, msg: &Message, as_int: bool) {
        self.engines.missions.handle_mission_request(self, msg, as_int);
    }
    fn handle_mission_ack(&self, msg: &Message) {
        self.engines.missions.handle_mission_ack(self, msg);
    }
    fn handle_mission_count(&self, msg: &Message) {
        self.engines.missions.handle_mission_count(self, msg);
    }
    fn handle_mission_item(&self, msg: &Message, as_int: bool) {
        self.engines.missions.handle_mission_item(self, msg, as_int);
    }
    fn handle_mission_current(&self, msg: &Message) {
        self.engines.missions.handle_mission_current(self, msg);
    }
    fn handle_mission_item_reached(&self, msg: &Message) {
        self.engines.missions.handle_mission_item_reached(self, msg);
    }
    fn handle_serial_control(&self, msg: &Message) {
        self.engines.shell.handle(self, msg);
    }
    fn handle_radio_status(&self, msg: &Message) {
        self.telemetry.handle_radio_status(self, msg);
    }
    fn handle_gnss_integrity(&self, frame: &Frame) {
        match &frame.payload {
            Payload::Message(m) => self.telemetry.handle_gnss_integrity(self, m, frame.system),
            Payload::Unknown { data, .. } => self.telemetry.handle_gnss_integrity_frame(self, data),
        }
    }
    fn handle_remote_id_arm_status(&self, msg: &Message) {
        self.engines.remote_id.handle_arm_status(msg);
    }
    fn handle_battery_status(&self, msg: &Message) {
        self.telemetry.handle_battery_status(self, msg);
    }
    fn handle_statustext(&self, msg: &Message) {
        // The frame's sender is not carried here; one link is one vehicle.
        let (system, component) = self.st().target;
        self.status.handle_statustext(
            self,
            &StatusText {
                msg,
                system: i64::from(system),
                component: i64::from(component),
            },
        );
    }
    fn handle_param_value(&self, msg: &Message) {
        self.engines.params.handle_param_value(self, msg, None);
    }
    fn handle_ftp_message(&self, msg: &Message) {
        let get = |k: &str| msg.get(k).and_then(Wv::as_i64).unwrap_or(0) as u8;
        let payload: Vec<u8> = match msg.get("payload") {
            Some(Wv::Array(items)) => items.iter().filter_map(Wv::as_i64).map(|v| v as u8).collect(),
            _ => Vec::new(),
        };
        self.engines
            .ftp
            .handle_message(self, get("target_system"), get("target_component"), &payload);
    }
    fn handle_rc_channels(&self, msg: &Message, raw: bool) {
        self.telemetry.handle_rc_channels(self, msg, raw);
    }
    fn handle_attitude_target(&self, msg: &Message) {
        self.telemetry.handle_attitude_target(self, msg);
    }
    fn handle_position_target(&self, msg: &Message) {
        self.telemetry.handle_position_target(self, msg);
    }
    fn log_sink(&self, msg: &Message) -> Result<bool, String> {
        let sink = self.engines.log_sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match sink {
            Some(sink) => {
                sink(msg);
                Ok(true)
            }
            None => Ok(false),
        }
    }
    fn note_heartbeat(&self, stamp: f64) {
        self.telemetry.note_heartbeat(stamp);
    }
    fn publish_heartbeat_jitter(&self) {
        self.telemetry.publish_heartbeat_jitter(self);
    }
    fn publish_link_quality(&self) {
        self.telemetry.publish_link_quality(self);
    }
    fn battery_fields(&self, voltage: f64, current: f64, reported: i64) -> Map<String, Value> {
        self.telemetry.battery_fields(voltage, current, reported)
    }
    fn battery_endurance_fields(&self, percent: Option<f64>, source: &str, armed: bool) -> Map<String, Value> {
        self.telemetry
            .battery_endurance_fields(percent, source, armed, clock::monotonic())
    }
    fn note_prearm_state(&self, prearm: Option<bool>) {
        self.status.note_prearm_state(self, prearm);
    }
    fn has_prearm_reasons(&self) -> bool {
        self.status.has_prearm_reasons()
    }
    fn clear_prearm_reasons(&self) {
        self.status.clear_prearm_reasons(self);
    }
    fn roll_tlog_on_disarm(&self, armed: bool) {
        if let Some(me) = self.me.upgrade() {
            self.tlog.roll_tlog_on_disarm(&(me as Arc<dyn TlogHost>), armed);
        }
    }
    fn reset_parameter_cache(&self) {
        self.engines.params.reset();
    }
    fn reset_param_metadata(&self) {
        self.engines.metadata.reset();
        self.engines.ftp.abort();
    }
    fn set_request_sent(&self, sent: bool) {
        self.st().request_sent = sent;
    }
    fn is_serial(&self) -> bool {
        Shared::is_radio_link(self)
    }
    fn request_streams(&self) {
        self.requests.request_streams(self);
    }
    fn request_version(&self) {
        self.requests.request_version(self);
    }
    fn request_home(&self) {
        self.requests.request_home(self);
    }
    fn schedule_message_intervals(&self) {
        if let Some(me) = self.me.upgrade() {
            me.schedule_message_intervals();
        }
    }
    fn cancel_mission_upload(&self) {
        self.engines.missions.cancel_upload();
    }
}

// ---------------------------------------------------- the other protocols

use crate::protocol::ftp::{Cancel, FtpEngine, FtpError, FtpHost, FtpLimits};
use crate::protocol::logs::LogEngine;
use crate::protocol::missions::{ConsoleSub, DownloadedItem, MissionEngine, MissionHost, PlanItem};
use crate::protocol::params::{Entry, ParamEngine, ParamHost, Status};
use crate::protocol::remote_id::{RemoteIdEngine, RemoteIdHost};
use crate::protocol::setup::{SetupEngine, SetupHost};
use crate::protocol::shell::{at_prompt as shell_at_prompt, ShellEngine, ShellHost, ShellLimits, Transcript};
use crate::protocol::RequestHost;

type ParamListener = Box<dyn Fn(&Status) + Send + Sync>;

/// Where LOG_ENTRY and LOG_DATA go while a log job runs.
pub type LogSink = Arc<dyn Fn(&Message) + Send + Sync>;

/// The engines of the protocols that are not part of the receive path proper.
pub struct Engines {
    pub params: Arc<ParamEngine>,
    pub logs: LogEngine,
    pub shell: ShellEngine,
    pub ftp: FtpEngine,
    pub missions: MissionEngine,
    pub setup: SetupEngine,
    pub remote_id: RemoteIdEngine,
    param_listeners: Mutex<Vec<ParamListener>>,
    log_sink: Mutex<Option<LogSink>>,
    watchdog: Mutex<Option<JoinHandle<()>>>,
    upload: Mutex<Option<JoinHandle<()>>>,
    metadata: crate::setup_schemas::MetadataFetch,
    pub scope: crate::scope::MessageScope,
    rx_source: Mutex<(i64, i64)>,
}

impl Engines {
    fn new() -> Engines {
        Engines {
            params: Arc::new(ParamEngine::new()),
            logs: LogEngine::new(),
            shell: ShellEngine::new(ShellLimits {
                line_max_chars: 8192,
                backlog_chars: 65_536,
                write_max_chars: 4096,
            }),
            ftp: FtpEngine::new(FtpLimits::default()),
            missions: MissionEngine::new(),
            setup: SetupEngine::new(),
            remote_id: RemoteIdEngine::new(),
            param_listeners: Mutex::new(Vec::new()),
            log_sink: Mutex::new(None),
            watchdog: Mutex::new(None),
            upload: Mutex::new(None),
            metadata: crate::setup_schemas::MetadataFetch::new(),
            scope: crate::scope::MessageScope::new(),
            rx_source: Mutex::new((0, 0)),
        }
    }
}

impl Shared {
    /// Is this frame addressed to us from the vehicle we talk to? The source of
    /// the frame being dispatched is the one the receive thread noted.
    fn frame_is_for_us(&self, msg: &Message) -> bool {
        if self.conn().is_none() {
            return false;
        }
        let (system, component) = *self.engines.rx_source.lock().unwrap_or_else(|e| e.into_inner());
        let target = self.st().target;
        if system != 0 && system != i64::from(target.0) {
            return false;
        }
        if component != 0 && component != i64::from(target.1) {
            return false;
        }
        let get = |k: &str| msg.get(k).and_then(Wv::as_i64).unwrap_or(0);
        let (to_system, to_component) = (get("target_system"), get("target_component"));
        let (mine_system, mine_component) = (i64::from(GCS_SYSTEM_ID), i64::from(GCS_COMPONENT_ID));
        !(to_system != 0 && to_system != mine_system) && !(to_component != 0 && to_component != mine_component)
    }
}

impl RequestHost for Shared {
    fn connection_ready(&self) -> bool {
        self.link_ready()
    }
    fn armed(&self) -> bool {
        self.store.get("armed").is_some_and(|v| v.as_bool() == Some(true))
    }
    fn send(&self, msg: Message) -> Result<bool, String> {
        self.do_send(msg)
    }
    fn target(&self) -> (u8, u8) {
        self.st().target
    }
    fn set_error(&self, text: &str) {
        self.set_last_error(text);
    }
    fn last_error(&self) -> String {
        self.st().last_error.clone()
    }
    fn console(&self, source: &str, text: &str, level: &str) {
        self.console_publish(source, text, level);
    }
    fn log(&self, level: &str, text: &str) {
        self.log_line(level, text);
    }
}

impl ParamHost for Shared {
    fn command_lock(&self) -> Option<&PriorityLock> {
        Some(&self.op_lock)
    }
    fn now(&self) -> f64 {
        clock::monotonic()
    }
    fn sleep(&self, seconds: f64) {
        std::thread::sleep(Duration::from_secs_f64(seconds.max(0.0)));
    }
    fn interruptible_sleep(&self, seconds: f64) {
        Shared::interruptible_sleep(self, seconds);
    }
    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
    fn stopping(&self) -> bool {
        Shared::stopping(self)
    }
    fn encoding(&self) -> String {
        let st = self.st();
        if st.param_encoding_declared.is_empty() {
            st.dialect.param_encoding().to_string()
        } else {
            st.param_encoding_declared.clone()
        }
    }
    fn slow_link(&self) -> bool {
        RequestsHost::is_slow_link(self)
    }
    fn notify(&self, status: &Status) {
        for f in self
            .engines
            .param_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            f(status);
        }
    }
    fn start_watchdog(&self) {
        let Some(me) = self.me.upgrade() else { return };
        let mut slot = self.engines.watchdog.lock().unwrap_or_else(|e| e.into_inner());
        if self.ending() || slot.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let engine = Arc::clone(&self.engines.params);
        *slot = std::thread::Builder::new()
            .name("param-watchdog".into())
            .spawn(move || engine.run_watchdog(me.as_ref()))
            .ok();
    }
}

impl ShellHost for Shared {
    fn supports_shell(&self) -> bool {
        self.st().dialect.supports_shell()
    }
    fn label(&self) -> String {
        self.st().dialect.label().to_string()
    }
    fn command_failure(&self, action: &str, result: i64) -> bool {
        FlightHost::command_failure(self, action, result)
    }
    fn ack_is_for_us(&self, msg: &Message) -> bool {
        self.frame_is_for_us(msg)
    }
}

impl FtpHost for Shared {
    fn now(&self) -> f64 {
        clock::monotonic()
    }
    fn slow_link(&self) -> bool {
        RequestsHost::is_slow_link(self)
    }
    fn stopping(&self) -> bool {
        Shared::stopping(self)
    }
    fn connected(&self) -> bool {
        self.conn().is_some()
    }
    fn send_ftp(&self, payload: &[u8]) -> Result<bool, String> {
        let (system, component) = self.st().target;
        let mut data: Vec<Wv> = payload.iter().map(|b| int(i64::from(*b))).collect();
        data.resize(251, int(0));
        let msg = Message::named("FILE_TRANSFER_PROTOCOL", corvus_link::plain::defs::Wire::V2)
            .ok_or("this dialect has no FILE_TRANSFER_PROTOCOL")?
            .with("target_network", int(0))
            .with("target_system", int(i64::from(system)))
            .with("target_component", int(i64::from(component)))
            .with("payload", Wv::Array(data));
        self.do_send(msg)
    }
    fn source(&self) -> (u8, u8) {
        (GCS_SYSTEM_ID, GCS_COMPONENT_ID)
    }
    fn log(&self, level: &str, text: &str) {
        self.log_line(level, text);
    }
}

impl SetupHost for Shared {
    fn frame(&self) -> Option<(i64, i64)> {
        let names = {
            let st = self.st();
            st.dialect.motor_frame_params(st.mav_type)?
        };
        let whole = |name: &str| self.engines.params.entry(name).map(|e| e.value.round() as i64);
        Some((whole(names[0])?, whole(names[1])?))
    }
    fn connection_ready(&self) -> bool {
        self.link_ready()
    }
    fn set_error(&self, text: &str) {
        self.set_last_error(text);
    }
    fn console(&self, source: &str, text: &str, level: &str) {
        self.console_publish(source, text, level);
    }
    fn command_failure(&self, action: &str, result: i64) -> bool {
        FlightHost::command_failure(self, action, result)
    }
    fn lock(&self) -> &PriorityLock {
        &self.op_lock
    }
    fn snapshot(&self) -> FlightSnapshot {
        FlightHost::snapshot(self)
    }
    fn autotune_state(&self) -> String {
        self.store
            .get("autotune_state")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default()
    }
    fn dialect(&self) -> Dialect {
        self.st().dialect
    }
    fn mav_type(&self) -> i64 {
        self.st().mav_type
    }
    fn firmware_version(&self) -> Option<(i64, i64, i64)> {
        self.st().firmware
    }
    fn send_command(
        &self,
        command: i64,
        params: &[f64],
        timeout: f64,
        retries: i64,
        accept_in_progress: bool,
        interim: &[i64],
    ) -> i64 {
        self.receive
            .send_command_and_wait(self, command, params, timeout, retries, accept_in_progress, interim)
    }
    fn update_autotune(&self, state: &str, progress: Option<i64>) {
        if state == "running" {
            self.st().autotune_heard_at = clock::monotonic();
        }
        let mut update = vec![("autotune_state", json!(state))];
        if let Some(p) = progress {
            update.push(("autotune_progress", json!(p)));
        }
        self.store.update(update);
    }
    fn merge_warning(&self, text: &str, level: &str) {
        self.store.merge_warning(text, level, None, MAX_WARNINGS, None);
    }
    fn set_mode(&self, mode: &str) -> bool {
        self.flight.set_mode(self, mode)
    }
    fn has_mode(&self, mode: &str) -> bool {
        self.st().mode_values.iter().any(|(n, _)| n == mode)
    }
    fn reset_parameter_cache(&self) {
        self.engines.params.reset();
    }
}

impl RemoteIdHost for Shared {
    fn link_supports_remote_id(&self) -> bool {
        self.conn().is_some_and(|c| c.proto() == Proto::V2)
    }
    fn send(&self, msg: Message) -> Result<bool, String> {
        self.do_send(msg)
    }
    fn target(&self) -> (u8, u8) {
        self.st().target
    }
    fn now(&self) -> f64 {
        clock::monotonic()
    }
    fn unix_now(&self) -> f64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }
}

impl MissionHost for Shared {
    fn connection_ready(&self) -> bool {
        self.link_ready()
    }
    fn set_error(&self, text: &str) {
        self.set_last_error(text);
    }
    fn console(&self, source: &str, text: &str, level: &str) {
        self.console_publish(source, text, level);
    }
    fn log(&self, level: &str, text: &str) {
        self.log_line(level, text);
    }
    fn command_failure(&self, action: &str, result: i64) -> bool {
        FlightHost::command_failure(self, action, result)
    }
    fn lock(&self) -> &PriorityLock {
        &self.op_lock
    }
    fn send(&self, msg: Message) -> Result<bool, String> {
        self.do_send(msg)
    }
    fn target(&self) -> (u8, u8) {
        self.st().target
    }
    fn ack_is_for_us(&self, msg: &Message) -> bool {
        self.frame_is_for_us(msg)
    }
    fn now(&self) -> f64 {
        clock::monotonic()
    }
    fn stopping(&self) -> bool {
        Shared::stopping(self)
    }
    fn is_slow_link(&self) -> bool {
        RequestsHost::is_slow_link(self)
    }
    fn dialect(&self) -> Dialect {
        self.st().dialect
    }
    fn mav_type(&self) -> i64 {
        self.st().mav_type
    }
    fn store_update(&self, fields: Map<String, Value>) {
        self.store.update(fields);
    }
    fn home(&self) -> Vec<f64> {
        self.store_list("home")
    }
    fn home_alt_amsl(&self) -> Option<f64> {
        self.st().home_alt
    }
    fn add_console_sub(&self, sub: ConsoleSub) -> u64 {
        ReceiveHostConsole::add(self, sub)
    }
    fn remove_console_sub(&self, id: u64) {
        self.subs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(i, _)| *i != id);
    }
    fn lower_circles(&self, items: &[PlanItem]) -> Vec<PlanItem> {
        crate::mission::lower_circles(items)
    }
    fn items_to_plan(&self, items: &[DownloadedItem], home: Option<(f64, f64)>, home_alt: Option<f64>) -> Value {
        crate::mission::items_to_plan(items, home, home_alt, "Vehicle mission")
    }
}

impl Bridge {
    /// Why the connected stack cannot do `action`, or None when it can.
    pub fn refusal(&self, action: Action) -> Option<&'static str> {
        self.shared.st().dialect.refusal(action)
    }

    /// Is `action` one the connected stack has no way of doing? Then the reason
    /// is the last error and nothing goes out.
    fn refused(&self, action: Action) -> bool {
        let why = self.refusal(action);
        if let Some(why) = why {
            self.shared.set_last_error(why);
        }
        why.is_some()
    }

    /// Is the mission locked because the vehicle is armed?
    fn mission_locked(&self) -> bool {
        let armed = self
            .shared
            .store
            .get("armed")
            .is_some_and(|v| v.as_bool() == Some(true));
        let why = self.shared.st().dialect.mission_locked_while_armed().filter(|_| armed);
        if let Some(why) = why {
            self.shared.set_last_error(why);
        }
        why.is_some()
    }

    /// The engines of the other protocols, for the callers that drive them.
    pub fn engines(&self) -> &Engines {
        &self.shared.engines
    }

    /// Adds a listener to the parameter engine's progress and values.
    pub fn add_param_listener(&self, f: impl Fn(&Status) + Send + Sync + 'static) {
        self.shared
            .engines
            .param_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(f));
    }

    /// Starts the full parameter download.
    pub fn request_param_list(&self) -> bool {
        if self.refused(Action::Parameters) {
            return false;
        }
        let _gate = self.shared.op_lock.lock();
        self.shared.engines.params.request_param_list(self.shared.as_ref())
    }

    pub fn param_status(&self) -> Status {
        self.shared.engines.params.status()
    }

    pub fn params(&self) -> Vec<Entry> {
        self.shared.engines.params.params()
    }

    /// A confirmed write of one parameter.
    pub fn set_param(&self, name: &str, value: f64) -> bool {
        if self.refused(Action::Parameters) {
            return false;
        }
        let _gate = self.shared.op_lock.lock();
        self.shared.engines.params.set_param(self.shared.as_ref(), name, value)
    }

    /// A named read of parameters; with `fresh` only values that arrive after
    /// the call count, so a page redraws from what the vehicle holds now.
    pub fn fetch_params(&self, names: &[String], timeout: f64, fresh: bool) -> Vec<(String, f64)> {
        if self.refused(Action::Parameters) {
            return Vec::new();
        }
        self.shared
            .engines
            .params
            .fetch_params(self.shared.as_ref(), names, timeout, fresh)
            .into_iter()
            .collect()
    }

    /// The major and minor release of the firmware, once the vehicle named it.
    pub fn firmware_release(&self) -> Option<(i64, i64)> {
        self.shared.st().firmware.map(|(major, minor, _)| (major, minor))
    }

    /// The flight stack of this link as the dialect names it.
    pub fn stack_name(&self) -> &'static str {
        self.shared.st().dialect.stack().as_str()
    }

    /// Reads the parameters back and writes again what did not stick.
    pub fn verify_params(&self, targets: &[(String, f64)], names: &[String]) -> Option<Value> {
        if self.refused(Action::Parameters) {
            return None;
        }
        let report = self
            .shared
            .engines
            .params
            .verify_params(self.shared.as_ref(), targets, Some(names), true, 4.0)?;
        let results: Vec<Value> = report
            .results
            .iter()
            .map(|r| {
                json!({
                    "name": r.name, "wanted": crate::json::num(r.wanted),
                    "before": r.before.map(crate::json::num), "after": r.after.map(crate::json::num),
                    "rewritten": r.rewritten, "ok": r.ok, "error": r.error,
                })
            })
            .collect();
        let values: Map<String, Value> = report
            .values
            .iter()
            .map(|(k, v)| (k.clone(), crate::json::num(*v)))
            .collect();
        Some(json!({
            "results": results, "values": values, "missing": report.missing,
            "confirmed": report.confirmed, "failed": report.failed,
            "all_confirmed": report.all_confirmed,
        }))
    }

    /// Applies a parameter file as a background upload on one joined thread.
    pub fn start_param_upload(&self, params: Vec<(String, f64)>) -> bool {
        if self.refused(Action::Parameters) {
            return false;
        }
        let sh = &self.shared;
        let _gate = sh.op_lock.lock();
        sh.set_last_error("");
        let mut slot = sh.engines.upload.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|t| !t.is_finished()) {
            sh.set_last_error("another parameter operation in progress");
            return false;
        }
        if !sh.engines.params.begin_upload(sh.as_ref(), &params) {
            return false;
        }
        if let Some(old) = slot.take() {
            let _ = old.join();
        }
        let me = Arc::clone(sh);
        *slot = std::thread::Builder::new()
            .name("param-upload".into())
            .spawn(move || me.engines.params.run_upload(me.as_ref(), &params))
            .ok();
        true
    }

    /// The tally of the last upload: `{state, written, failed, errors}`.
    pub fn param_upload_result(&self) -> Value {
        let r = self.shared.engines.params.upload_result();
        json!({
            "state": r.state, "written": r.written, "failed": r.failed.len(),
            "errors": r.failed.iter().map(|f| json!({"name": f.name, "error": f.error})).collect::<Vec<_>>(),
        })
    }

    /// The cached parameters, sorted: `[{name, value, type}]`.
    pub fn params_json(&self) -> Vec<Value> {
        self.params()
            .iter()
            .map(|e| json!({"name": e.name, "value": crate::json::num(e.value), "type": e.ptype}))
            .collect()
    }

    /// What a parameter file written for this vehicle says about it.
    pub fn param_file_info(&self) -> Value {
        let snap = self.shared.store.snapshot();
        let text = |k: &str| snap.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let st = self.shared.st();
        json!({
            "format": st.dialect.param_file_format(),
            "system_id": if st.target.0 == 0 { 1 } else { i64::from(st.target.0) },
            "component_id": if st.target.1 == 0 { 1 } else { i64::from(st.target.1) },
            "stack": st.dialect.label(),
            "vehicle": text("vehicle_type"),
            "version": text("px4_version"),
            "git_hash": text("px4_version_detail"),
        })
    }

    /// Confirms to ArduPilot that the aircraft is in the position it asked for.
    pub fn accel_calibration_position(&self, position: &str) -> bool {
        if self.refused(Action::Calibration) {
            return false;
        }
        self.shared
            .engines
            .setup
            .accel_calibration_position(self.shared.as_ref(), position)
    }

    /// `usb` (a direct FC cable), `sik` (an adapter), `udp`, `tcp` or `unknown`.
    pub fn transport(&self) -> String {
        let conn = self.shared.connection();
        if ["udp:", "udpin:", "udpout:", "udpbcast:"]
            .iter()
            .any(|p| conn.starts_with(p))
        {
            return "udp".into();
        }
        if conn.starts_with("tcp:") || conn.starts_with("tcpin:") {
            return "tcp".into();
        }
        if !conn.starts_with("serial:") {
            return "unknown".into();
        }
        let device = split_serial_connection(&conn).0;
        let lower = device.trim().to_lowercase();
        let mut aliases = vec![lower.clone()];
        for (this, other) in [("/dev/tty.", "/dev/cu."), ("/dev/cu.", "/dev/tty.")] {
            if let Some(rest) = lower.strip_prefix(this) {
                aliases.push(format!("{other}{rest}"));
            }
        }
        let ports = crate::serial_ports::list_serial_ports();
        let mut descriptor = String::new();
        for candidate in &aliases {
            if let Some(p) = ports.iter().find(|p| p.device.trim().to_lowercase() == *candidate) {
                descriptor = format!("{} {}", p.hwid, p.description);
                if !descriptor.trim().is_empty() {
                    break;
                }
            }
        }
        let by_name = crate::serial_ports::classify_serial_device(&device, "", "");
        if by_name != "unknown" {
            return by_name.to_string();
        }
        match crate::serial_ports::classify_serial_device(&device, &descriptor, "") {
            "rtk" => "unknown",
            other => other,
        }
        .to_string()
    }

    /// Whatever identifies the connected board, for the firmware picker.
    pub fn board_identity(&self) -> Value {
        let (vendor, product) = self.shared.st().board;
        let mut out = json!({
            "device": "", "description": "", "hwid": "",
            "vendor_id": vendor, "product_id": product,
        });
        let device = self.serial_device();
        if device.is_empty() {
            return out;
        }
        out["device"] = json!(device);
        for port in crate::serial_ports::list_serial_ports() {
            if port.device == device {
                out["description"] = json!(port.description);
                out["hwid"] = json!(port.hwid);
                break;
            }
        }
        out
    }

    pub fn shell_command(&self, text: &str) -> bool {
        if self.refused(Action::Shell) {
            return false;
        }
        let _gate = self.shared.op_lock.lock();
        self.shared.engines.shell.send_command(self.shared.as_ref(), text)
    }

    pub fn shell_write(&self, text: &str) -> bool {
        if self.refused(Action::Shell) {
            return false;
        }
        let _gate = self.shared.op_lock.lock();
        self.shared.engines.shell.write(self.shared.as_ref(), text)
    }

    /// Runs one line in the shell and returns what it printed, at most `limit`
    /// long. A shell that was not open before is ended again.
    pub fn shell_run(&self, line: &str, limit: Duration, stopping: &dyn Fn() -> bool) -> Result<Transcript, String> {
        let shell = &self.shared.engines.shell;
        let _one = shell.one_command()?;
        let backlog = shell.backlog();
        if !backlog.is_empty() && !shell_at_prompt(&backlog) {
            return Err("A program is running in the shell.".into());
        }
        let heard = Arc::new((Mutex::new(Transcript::of(line)), Condvar::new()));
        let sink = Arc::clone(&heard);
        let (id, _) = shell.add_sub(move |text| {
            sink.0.lock().unwrap_or_else(|e| e.into_inner()).feed(text);
            sink.1.notify_all();
        });
        let sent = self.shell_write(&format!("{line}\n"));
        let until = Instant::now() + limit;
        let mut transcript = heard.0.lock().unwrap_or_else(|e| e.into_inner());
        while sent && !transcript.complete() && !stopping() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let wait = left.min(Duration::from_millis(200));
            transcript = heard
                .1
                .wait_timeout(transcript, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let out = transcript.clone();
        drop(transcript);
        shell.remove_sub(id);
        if !sent {
            let why = self.last_error();
            return Err(if why.is_empty() {
                "The shell did not take the command.".into()
            } else {
                why
            });
        }
        if backlog.is_empty() && !shell.watched() {
            self.shell_stop();
        } else if !out.complete() {
            self.shell_write("\x03");
        }
        Ok(out)
    }

    pub fn calibration_status(&self) -> (String, Vec<String>) {
        let setup = &self.shared.engines.setup;
        (setup.active_calibration(), setup.calibration_said())
    }

    pub fn shell_stop(&self) {
        self.shared.engines.shell.stop(self.shared.as_ref());
    }

    /// Routes LOG_ENTRY and LOG_DATA to `sink`; `None` detaches.
    pub fn set_log_sink(&self, sink: Option<LogSink>) {
        *self.shared.engines.log_sink.lock().unwrap_or_else(|e| e.into_inner()) = sink;
    }

    pub fn log_request_list(&self, start: i64, end: i64) -> bool {
        if self.refused(Action::Logs) {
            return false;
        }
        let _gate = self.shared.op_lock.lock();
        self.shared.engines.logs.request_list(self.shared.as_ref(), start, end)
    }

    pub fn log_request_data(&self, id: i64, offset: i64, count: i64) -> bool {
        if self.refused(Action::Logs) {
            return false;
        }
        let _gate = self.shared.op_lock.lock();
        self.shared
            .engines
            .logs
            .request_data(self.shared.as_ref(), id, offset, count)
    }

    pub fn log_erase(&self) -> bool {
        if self.refused(Action::Logs) {
            return false;
        }
        let _gate = self.shared.op_lock.lock();
        self.shared.engines.logs.erase(self.shared.as_ref())
    }

    pub fn log_request_end(&self) -> bool {
        let _gate = self.shared.op_lock.lock();
        self.shared.engines.logs.request_end(self.shared.as_ref())
    }

    pub fn ftp_read_file(&self, path: &str, cancel: Option<Cancel>) -> Result<Vec<u8>, FtpError> {
        self.shared
            .engines
            .ftp
            .read_file(self.shared.as_ref(), path, None, cancel)
    }

    /// `ftp_read_file` with a progress callback `(received, size)`.
    pub fn ftp_read_file_with(
        &self,
        path: &str,
        progress: Option<&(dyn Fn(u64, u64) + Sync)>,
        cancel: Option<Cancel>,
    ) -> Result<Vec<u8>, FtpError> {
        self.shared
            .engines
            .ftp
            .read_file(self.shared.as_ref(), path, progress, cancel)
    }

    pub fn ftp_file_crc32_with(&self, path: &str, cancel: Option<Cancel>) -> Result<u32, FtpError> {
        self.shared.engines.ftp.file_crc32(self.shared.as_ref(), path, cancel)
    }

    /// The dialect of the connected stack.
    pub fn dialect(&self) -> Dialect {
        self.shared.st().dialect
    }

    pub(crate) fn metadata_fetch(&self) -> &crate::setup_schemas::MetadataFetch {
        &self.shared.engines.metadata
    }

    /// Starts the background read of the vehicle's parameter metadata.
    pub fn start_param_metadata(
        &self,
        cache: Option<crate::setup_schemas::param_metadata::ParamMetadataCache>,
    ) -> Value {
        self.shared.engines.metadata.start(self, cache)
    }

    pub fn param_metadata_status(&self, include_params: bool) -> Value {
        self.shared.engines.metadata.status(include_params)
    }

    pub fn ftp_file_crc32(&self, path: &str) -> Result<u32, FtpError> {
        self.shared.engines.ftp.file_crc32(self.shared.as_ref(), path, None)
    }

    pub fn calibrate(&self, sensor: &str) -> bool {
        if self.refused(Action::Calibration) {
            return false;
        }
        self.shared.engines.setup.calibrate(self.shared.as_ref(), sensor)
    }

    pub fn cancel_calibration(&self) -> bool {
        if self.refused(Action::Calibration) {
            return false;
        }
        self.shared.engines.setup.cancel_calibration(self.shared.as_ref())
    }

    /// Starts or stops the DISTANCE_SENSOR stream behind the altitude card.
    pub fn set_rangefinder_stream(&self, enabled: bool) -> bool {
        self.shared.telemetry.rangefinder_stream(self.shared.as_ref(), enabled)
    }

    /// Enables or disables the high rate RC_CHANNELS stream.
    pub fn set_rc_stream(&self, enabled: bool, rate_hz: i64) -> bool {
        self.shared.telemetry.rc_stream(self.shared.as_ref(), enabled, rate_hz)
    }

    /// Enables or disables the high rate VIBRATION stream.
    pub fn set_vibration_stream(&self, enabled: bool, rate_hz: i64) -> bool {
        self.shared
            .telemetry
            .vibration_stream(self.shared.as_ref(), enabled, rate_hz)
    }

    /// Enables or disables the controller setpoint stream of the tuning page.
    pub fn set_tuning_stream(&self, enabled: bool, rate_hz: i64) -> bool {
        self.shared
            .telemetry
            .tuning_stream(self.shared.as_ref(), enabled, rate_hz)
    }

    /// Reads the frame the motor numbers depend on, unless it is known. Here
    /// and not under the command lock: it waits for the vehicle.
    fn read_motor_frame(&self) {
        let names = {
            let st = self.shared.st();
            st.dialect.motor_frame_params(st.mav_type)
        };
        if let Some(names) = names.filter(|_| SetupHost::frame(self.shared.as_ref()).is_none()) {
            self.fetch_params(&names.map(str::to_string), 2.0, false);
        }
    }

    /// Will a motor test spin the motor it names? Not on a frame whose test
    /// order is not known.
    pub fn motor_order_known(&self, motor: i64) -> bool {
        let (dialect, mav_type) = {
            let st = self.shared.st();
            (st.dialect, st.mav_type)
        };
        let frame = SetupHost::frame(self.shared.as_ref());
        dialect.motor_test_number(motor, mav_type, frame).is_some()
    }

    pub fn motor_test(&self, motor: i64, throttle_pct: f64, duration_s: f64) -> bool {
        if self.refused(Action::MotorTest) {
            return false;
        }
        self.read_motor_frame();
        if !self.motor_order_known(motor) {
            self.shared.console_publish("MOTOR", MOTOR_ORDER_UNKNOWN, "warning");
        }
        self.shared
            .engines
            .setup
            .motor_test(self.shared.as_ref(), motor, throttle_pct, duration_s)
    }

    pub fn stop_motor_test(&self) -> bool {
        if self.refused(Action::MotorTest) {
            return false;
        }
        self.shared.engines.setup.stop_motor_test(self.shared.as_ref())
    }

    pub fn autotune(&self, axis: &str, enable: bool) -> bool {
        self.shared.engines.setup.autotune(self.shared.as_ref(), axis, enable)
    }

    pub fn reboot_autopilot(&self) -> bool {
        if self.refused(Action::Reboot) {
            return false;
        }
        self.shared.engines.setup.reboot_autopilot(self.shared.as_ref())
    }

    /// Reboots the autopilot into its USB bootloader, for flashing; refused while armed.
    pub fn reboot_to_bootloader(&self) -> bool {
        if self.refused(Action::Reboot) {
            return false;
        }
        self.shared.engines.setup.reboot_to_bootloader(self.shared.as_ref())
    }

    /// The USB vendor and product ids AUTOPILOT_VERSION reported, `(0, 0)` before it did.
    pub fn board_ids(&self) -> (i64, i64) {
        self.shared.st().board
    }

    /// The modes this vehicle can be commanded into, in the dialect's order:
    /// those the link's own mode table has, then any it has beyond them.
    pub fn available_modes(&self) -> Vec<String> {
        let st = self.shared.st();
        let firmware = st.firmware.map(|f| [f.0, f.1, f.2]);
        let ordered = st
            .dialect
            .available_modes(st.mav_type, firmware.as_ref().map(|a| &a[..]));
        if st.mode_values.is_empty() {
            return ordered;
        }
        let have: Vec<&String> = st.mode_values.iter().map(|(n, _)| n).collect();
        let mut known: Vec<String> = ordered.iter().filter(|n| have.contains(n)).cloned().collect();
        let mut extra: Vec<String> = have.into_iter().filter(|n| !known.contains(n)).cloned().collect();
        extra.sort();
        known.extend(extra);
        known
    }

    /// What the operator reads for each mode `available_modes` offers.
    pub fn mode_labels(&self) -> Map<String, Value> {
        let modes = self.available_modes();
        let dialect = self.shared.st().dialect;
        modes
            .into_iter()
            .map(|m| (m.clone(), json!(dialect.mode_label(&m))))
            .collect()
    }

    /// What the connected stack can do, for the interface to adapt to.
    pub fn capabilities(&self) -> Value {
        let (dialect, mav_type) = {
            let st = self.shared.st();
            (st.dialect, st.mav_type)
        };
        let mut caps = dialect.capabilities(mav_type);
        caps.insert("modes".into(), json!(self.available_modes()));
        caps.insert("vehicle_type".into(), json!(mav_type));
        let refusals: Vec<(i64, String)> = dialect
            .mission_refusals(mav_type)
            .into_iter()
            .map(|(c, r)| (c, r.to_string()))
            .collect();
        caps.insert(
            "mission_unsupported".into(),
            Value::Object(crate::mission::refused_item_types(&refusals)),
        );
        Value::Object(caps)
    }

    /// One MANUAL_CONTROL frame: axes normalised (`x`, `y`, `r` in -1 to 1,
    /// `z` thrust 0 to 1, 0.5 neutral), clamped rather than refused.
    pub fn manual_control(&self, x: f64, y: f64, z: f64, r: f64, buttons: i64) -> bool {
        if self.refused(Action::Sticks) {
            return false;
        }
        let sh = &self.shared;
        sh.set_last_error("");
        let axis = |v: f64, lo: f64, hi: f64| {
            let v = if v.is_nan() { 0.0 } else { v };
            (v.clamp(lo, hi) * 1000.0).round() as i128
        };
        let target = i128::from(sh.st().target.0);
        let msg = Message::named("MANUAL_CONTROL", corvus_link::plain::defs::Wire::V2)
            .expect("the dialect has MANUAL_CONTROL")
            .with("target", Wv::Int(target))
            .with("x", Wv::Int(axis(x, -1.0, 1.0)))
            .with("y", Wv::Int(axis(y, -1.0, 1.0)))
            .with("z", Wv::Int(axis(z, 0.0, 1.0)))
            .with("r", Wv::Int(axis(r, -1.0, 1.0)))
            .with("buttons", Wv::Int(i128::from(buttons & 0xFFFF)));
        match sh.do_send(msg) {
            Ok(true) => true,
            Ok(false) => {
                sh.set_last_error("Manual control failed: DISCONNECTED");
                false
            }
            Err(e) => {
                sh.set_last_error(&format!("Manual control send failed: {e}"));
                false
            }
        }
    }

    /// Moves home to a clicked coordinate; the altitude stays.
    pub fn set_home(&self, lat: f64, lon: f64) -> bool {
        if self.refused(Action::SetHome) {
            return false;
        }
        self.shared.flight.set_home(self.shared.as_ref(), lat, lon)
    }

    /// One MAV_CMD a plugin names, from the connected stack's list.
    pub fn plugin_command(&self, command: i64, params: &[f64], position: Option<(f64, f64, f64, &str)>) -> bool {
        self.shared
            .flight
            .plugin_command(self.shared.as_ref(), command, Some(params), position)
    }

    /// One velocity setpoint, a stream with no ACK.
    pub fn velocity_setpoint(&self, vx: f64, vy: f64, vz: f64, yaw_rate_deg: Option<f64>, body: bool) -> bool {
        if self.refused(Action::Velocity) {
            return false;
        }
        self.shared
            .flight
            .velocity_setpoint(self.shared.as_ref(), vx, vy, vz, yaw_rate_deg, body)
    }

    /// The plan items with every Circle flown as waypoints when the stack
    /// refuses `NAV_LOITER_TURNS` in a mission.
    pub fn lower_mission_plan(&self, items: &[PlanItem]) -> Vec<PlanItem> {
        self.shared
            .engines
            .missions
            .lower_mission_plan(self.shared.as_ref(), items)
    }

    /// The area the vehicle holds as far as this link knows: the one last put
    /// on it or read from it, `Some(empty)` for none, None while unknown.
    pub fn vehicle_fence(&self) -> Option<Vec<(f64, f64)>> {
        self.shared.engines.missions.vehicle_fence()
    }

    /// The MAV_TYPE of the vehicle on this link, 0 before one is heard.
    pub fn vehicle_type_id(&self) -> i64 {
        self.shared.st().mav_type
    }

    pub fn upload_mission_plan(&self, items: &[PlanItem]) -> bool {
        if self.mission_locked() {
            return false;
        }
        self.shared
            .engines
            .missions
            .upload_mission_plan(self.shared.as_ref(), items)
    }

    pub fn download_mission(&self) -> Option<Value> {
        self.shared.engines.missions.download_mission(self.shared.as_ref())
    }

    pub fn clear_mission(&self) -> bool {
        if self.mission_locked() {
            return false;
        }
        self.shared.engines.missions.clear_mission(self.shared.as_ref())
    }

    pub fn start_mission(&self, count: i64) -> bool {
        if self.refused(Action::MissionStart) {
            return false;
        }
        self.shared.flight.start_mission(self.shared.as_ref(), count)
    }

    /// A point for `start_mission_since`, taken before the upload.
    pub fn abort_mark(&self) -> u64 {
        self.shared.op_lock.abort_mark()
    }

    /// Starts the mission unless an abort ran since `mark`.
    pub fn start_mission_since(&self, count: i64, mark: u64) -> bool {
        if self.refused(Action::MissionStart) {
            return false;
        }
        self.shared
            .flight
            .start_mission_since(self.shared.as_ref(), count, mark)
    }

    pub fn fly_to_points(&self, points: &Value) -> bool {
        self.shared.flight.fly_to_points(self.shared.as_ref(), points)
    }

    pub fn upload_fence(&self, polygon: &[(f64, f64)]) -> bool {
        if self.refused(Action::Geofence) {
            return false;
        }
        self.shared.engines.missions.upload_fence(self.shared.as_ref(), polygon)
    }

    pub fn clear_fence(&self) -> bool {
        if self.refused(Action::Geofence) {
            return false;
        }
        self.shared.engines.missions.clear_fence(self.shared.as_ref())
    }

    /// Reads the fence the vehicle holds; None with the reason as the last error.
    pub fn download_fence(&self) -> Option<Vec<(f64, f64)>> {
        if self.refused(Action::Geofence) {
            return None;
        }
        self.shared.engines.missions.download_fence(self.shared.as_ref())
    }

    /// True when the fence read from the vehicle is not one area drawn here.
    pub fn vehicle_fence_foreign(&self) -> bool {
        self.shared.engines.missions.vehicle_fence_foreign()
    }

    /// Installs the battery estimator settings and returns them resolved.
    pub fn set_battery_settings(&self, raw: Option<&Value>) -> Value {
        self.shared.telemetry.set_battery_settings(raw)
    }

    pub fn set_remote_id(&self, raw: Option<&Value>) -> Value {
        self.shared.engines.remote_id.set_remote_id(raw)
    }

    pub fn remote_id_status(&self) -> Value {
        self.shared.engines.remote_id.remote_id_status(self.shared.as_ref())
    }

    /// Stops the parameter watchdog with the rest; called from `stop`.
    fn join_workers(&self) {
        self.shared.engines.params.abort();
        self.shared.engines.metadata.stop();
        // Each taken in a statement of its own, so the lock is not held while it is joined.
        let engines = &self.shared.engines;
        let upload = engines.upload.lock().unwrap_or_else(|e| e.into_inner()).take();
        join_bounded(upload, Duration::from_secs(2));
        let watchdog = engines.watchdog.lock().unwrap_or_else(|e| e.into_inner()).take();
        join_bounded(watchdog, Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_strings_are_validated_like_python() {
        assert_eq!(
            validate_connection(""),
            Err("connection must be a non-empty string".into())
        );
        assert_eq!(
            validate_connection("http://x"),
            Err("connection must start with one of: udp:, udpin:, udpout:, udpbcast:, tcp:, tcpin:, serial:".into())
        );
        assert_eq!(
            validate_connection("serial:"),
            Err("serial connection requires a device path".into())
        );
        assert_eq!(
            validate_connection("serial:/dev/x:0"),
            Err("serial connection requires a numeric baud rate".into())
        );
        assert!(validate_connection("serial:/dev/ttyUSB0:57600").is_ok());
        assert!(validate_connection("udpin:0.0.0.0:14550").is_ok());
        let elrs = "serial:/dev/ttyUSB0:460800?link=elrs&dtr=off&rts=off&fc=betaflight";
        assert!(validate_connection(elrs).is_ok());
        assert_eq!(split_serial_connection(elrs), ("/dev/ttyUSB0".to_string(), 460_800));
        // What is asked of the vehicle follows what the link carries.
        assert_eq!(link_budget_of("udp:0.0.0.0:14550"), LinkBudget::Wide);
        assert_eq!(link_budget_of("serial:/dev/ttyUSB0:57600"), LinkBudget::Radio);
        assert_eq!(link_budget_of(elrs), LinkBudget::Narrow);
        assert_eq!(
            link_budget_of("serial:/dev/ttyUSB0:460800?link=elrs&tlm=low"),
            LinkBudget::Thin
        );
        assert_eq!(
            link_budget_of("serial:/dev/ttyUSB0:460800?link=elrs&tlm=high"),
            LinkBudget::Radio
        );
        assert_eq!(
            link_budget_of("serial:/dev/ttyUSB0:57600?tlm=low"),
            LinkBudget::Radio,
            "the budget is an ExpressLRS setting"
        );
        // ExpressLRS over TX Backpack UDP/TCP uses the same telemetry budget.
        assert_eq!(link_budget_of("udp:0.0.0.0:14550?link=elrs"), LinkBudget::Narrow);
        assert_eq!(link_budget_of("udp:0.0.0.0:14550?link=elrs&tlm=low"), LinkBudget::Thin);
        assert_eq!(
            link_budget_of("tcp:192.168.4.1:5760?link=elrs&tlm=high"),
            LinkBudget::Radio
        );
        assert!(validate_connection("udp:0.0.0.0:14550?link=elrs&tlm=low").is_ok());
        assert_eq!(
            validate_connection("udp:0.0.0.0:14550?link=elrs&tlm=fast").unwrap_err(),
            "tlm must be one of: low, high"
        );
        // Direct USB flight controllers run at Wide budget and bypass slow-link throttling.
        let store = Arc::new(VehicleStateStore::new());
        let usb_bridge = Bridge::new(
            Arc::clone(&store),
            BridgeConfig::new(
                "serial:/dev/serial/by-id/usb-PX4_Pixhawk6X-if00:115200",
                std::path::PathBuf::new(),
            ),
        );
        assert_eq!(RequestsHost::link_budget(usb_bridge.shared.as_ref()), LinkBudget::Wide);
        assert!(!RequestsHost::is_slow_link(usb_bridge.shared.as_ref()));
        assert!(!ParamHost::slow_link(usb_bridge.shared.as_ref()));
        usb_bridge
            .set_connection("serial:/dev/ttyUSB0:460800?link=elrs&tlm=low")
            .unwrap();
        assert_eq!(RequestsHost::link_budget(usb_bridge.shared.as_ref()), LinkBudget::Thin);
        assert!(RequestsHost::is_slow_link(usb_bridge.shared.as_ref()));
        assert!(usb_bridge.shared.is_radio_link());
        usb_bridge
            .set_connection("udp:0.0.0.0:14550?link=elrs&tlm=low")
            .unwrap();
        assert_eq!(RequestsHost::link_budget(usb_bridge.shared.as_ref()), LinkBudget::Thin);
        assert!(RequestsHost::is_slow_link(usb_bridge.shared.as_ref()));
        assert!(usb_bridge.shared.is_radio_link());
        assert!(validate_connection("serial:/dev/ttyUSB0:460800?link=elrs&tlm=low").is_ok());
        assert_eq!(
            validate_connection("serial:/dev/ttyUSB0:460800?link=elrs&tlm=fast").unwrap_err(),
            "tlm must be one of: low, high"
        );
        assert_eq!(
            validate_connection("serial:/dev/ttyUSB0:460800?rts=sometimes"),
            Err("rts must be one of: on, off, default".into())
        );
    }

    #[test]
    fn serial_strings_split_like_python() {
        assert_eq!(
            split_serial_connection("serial:/dev/ttyACM0:921600"),
            ("/dev/ttyACM0".to_string(), 921_600)
        );
        assert_eq!(
            split_serial_connection("serial:/dev/ttyACM0"),
            ("/dev/ttyACM0".to_string(), DEFAULT_SERIAL_BAUD)
        );
        assert_eq!(
            split_serial_connection("serial:/dev/serial/by-path/pci-0:1.2:0"),
            ("/dev/serial/by-path/pci-0:1.2".to_string(), 0)
        );
        assert_eq!(
            split_serial_connection("serial:COM3:abc"),
            ("COM3:abc".to_string(), DEFAULT_SERIAL_BAUD)
        );
        assert_eq!(split_serial_connection("serial:"), (String::new(), DEFAULT_SERIAL_BAUD));
    }

    #[test]
    fn the_backoff_doubles_to_a_cap_with_jitter() {
        assert_eq!(reconnect_delay(1, 0.0), 0.5);
        assert_eq!(reconnect_delay(2, 0.0), 1.0);
        assert_eq!(reconnect_delay(3, 0.0), 2.0);
        assert_eq!(reconnect_delay(5, 0.0), 8.0);
        assert_eq!(reconnect_delay(9, 0.0), 8.0);
        assert_eq!(reconnect_delay(1, 1.0), 0.625);
        assert_eq!(reconnect_delay(1, -1.0), 0.375);
        assert!(reconnect_delay(0, -1.0) >= RECONNECT_MIN_S);
        for _ in 0..50 {
            let d = reconnect_delay(3, jitter_unit());
            assert!((1.5..=2.5).contains(&d), "{d}");
        }
    }

    #[test]
    fn stop_joins_a_cycle_that_is_about_to_start_its_workers_and_none_starts_after() {
        let bridge = Bridge::new(
            Arc::new(VehicleStateStore::new()),
            BridgeConfig::new("udp:127.0.0.1:1", std::env::temp_dir()),
        );
        let sh = Arc::clone(&bridge.shared);
        sh.running.store(true, Ordering::SeqCst);
        let ended = Arc::new(AtomicBool::new(false));
        let (me, end) = (Arc::clone(&sh), Arc::clone(&ended));
        let cycle = std::thread::spawn(move || {
            while !me.stopping() {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(200));
            me.start_gcs_heartbeat();
            me.schedule_message_intervals();
            end.store(true, Ordering::SeqCst);
        });
        sh.threads.lock().unwrap().cycle = Some(cycle);
        let began = std::time::Instant::now();
        bridge.stop();
        assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
        assert!(ended.load(Ordering::SeqCst), "the cycle was joined, not given up");
        let threads = sh.threads.lock().unwrap();
        assert!(threads.heartbeat.is_none() && threads.intervals.is_none());
    }

    #[test]
    fn a_vehicle_heard_while_the_link_is_closed_does_not_stay_connected() {
        let bridge = Bridge::new(
            Arc::new(VehicleStateStore::new()),
            BridgeConfig::new("udp:127.0.0.1:1", std::env::temp_dir()),
        );
        let sh = Arc::clone(&bridge.shared);
        sh.running.store(true, Ordering::SeqCst);
        let me = Arc::clone(&sh);
        let cycle = std::thread::spawn(move || {
            while !me.stopping() {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(100));
            me.store
                .update([("connected", json!(true)), ("link_status", json!("connected"))]);
        });
        sh.threads.lock().unwrap().cycle = Some(cycle);
        bridge.stop();
        assert_eq!(sh.store.get("connected"), Some(json!(false)));
        assert_eq!(sh.store.get("link_status"), Some(json!("disconnected")));
    }

    #[test]
    fn a_connection_that_opens_after_a_stop_or_a_restart_is_closed_and_not_kept() {
        let bridge = Bridge::new(
            Arc::new(VehicleStateStore::new()),
            BridgeConfig::new("udp:127.0.0.1:1", std::env::temp_dir()),
        );
        let sh = &bridge.shared;
        let late = || open("udpin:127.0.0.1:0", &Options::default()).unwrap();
        sh.running.store(true, Ordering::SeqCst);
        let first = sh.adopt(late(), 0).expect("a running cycle keeps its connection");
        assert!(sh.conn().is_some());
        bridge.stop();
        assert!(first.is_closed() && sh.conn().is_none());
        assert!(sh.adopt(late(), 0).is_err() && sh.conn().is_none(), "after a stop");
        sh.run_generation.store(1, Ordering::SeqCst);
        sh.stop_event.store(false, Ordering::SeqCst);
        sh.running.store(true, Ordering::SeqCst);
        assert!(sh.adopt(late(), 0).is_err() && sh.conn().is_none(), "after a restart");
        assert!(sh.adopt(late(), 1).is_ok());
        bridge.stop();
    }
}
