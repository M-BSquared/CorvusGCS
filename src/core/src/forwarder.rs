//! Second station forwarding (`mavlink_forwarder.py`), grown into a MAVLink
//! router: every frame the vehicle link receives is mirrored to UDP endpoints
//! (QGroundControl on 127.0.0.1:14550 by default) and to every TCP station,
//! and, when the operator allows it, whole frames from the stations are put
//! on the vehicle's uplink.
//!
//! The router side is TCP: a port the operator opens accepts any number of
//! stations, and `endpoints` entries written as `tcp:host:port` are dialed
//! and redialed. Frames flow between all stations and the vehicle, minus the
//! connection they came from, and Corvus' own transmissions (its heartbeats,
//! parameter requests, mission uploads) are mirrored out byte for byte
//! through [`Forwarder::feed_own`], so a second station sees the same
//! conversation and does not repeat it.
//!
//! The receive loops only append to bounded drop-oldest queues that sender
//! threads drain, so a wedged endpoint never stalls the link to the aircraft.
//! Inbound bytes are split into whole MAVLink frames before anything is
//! injected. A UDP endpoint is learned only on a whole frame and may command
//! only when the operator named it; a TCP connection commands when the
//! operator allowed commanding at all, because it was opened deliberately: a
//! client dialed the port the operator chose, or Corvus dialed a configured
//! endpoint. Frames under Corvus' own system id are never injected, the
//! vehicle link's own socket is never mirrored to, and nothing is ever sent
//! back to the connection it came from. Every thread, socket and queue is
//! released by [`Forwarder::stop`].

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Value};
use socket2::{Domain, Protocol, Socket, Type};

use crate::clock::{Clock, SystemClock};

pub const DEFAULT_PORT: u16 = 14550;
pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_LISTEN_HOST: &str = "127.0.0.1";
pub const DEFAULT_LISTEN_PORT: u16 = 14551;
pub const DEFAULT_TCP_LISTEN_HOST: &str = "127.0.0.1";

const STX_V1: u8 = 0xFE;
const STX_V2: u8 = 0xFD;
const V1_OVERHEAD: usize = 8;
const V2_OVERHEAD: usize = 12;
const V2_SIGNATURE_LEN: usize = 13;
const IFLAG_SIGNED: u8 = 0x01;
const MAX_FRAME: usize = 280;
const MAX_QUEUE: usize = 2000;
const MAX_RX_BUFFERS: usize = 64;
/// Frames a single TCP station may owe its writer before the oldest is
/// dropped: the newest telemetry survives a slow reader.
const MAX_TCP_QUEUE: usize = 512;
const TCP_CHUNK: usize = 4096;
const TCP_BACKLOG: i32 = 16;
/// How long one write to a station may take: a client that stops draining is
/// dropped after this, never allowed to stall the others.
const TCP_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long one dial attempt may hold its thread, so `stop` stays fast.
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_POLL: Duration = Duration::from_millis(50);
/// The system id Corvus itself transmits under (`mavlink_bridge.GCS_SYSTEM_ID`).
const CORVUS_SYSTEM_ID: u8 = 254;

type Addr = (String, u16);

/// How many refused stations are remembered: a port scan or a peer that
/// changes its port with every frame must not grow the list without end.
const MAX_REFUSED_PEERS: usize = 256;

fn text(addr: &Addr) -> String {
    format!("{}:{}", addr.0, addr.1)
}

/// Python's `int(text)` for the digits an operator could type: a sign, spaces
/// around, single underscores between digits.
fn py_int(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    if !clean.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let value: i64 = clean.parse().ok()?;
    Some(if negative { -value } else { value })
}

/// `"host:port"` or `"host"` as `(host, port)`; None when unusable. One bad
/// line costs that line, not the whole feature.
pub fn parse_endpoint(raw: &str, default_port: u16) -> Option<(String, u16)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (host, port_text) = match raw.rfind(':') {
        Some(i) if i > 0 => (&raw[..i], &raw[i + 1..]),
        _ => (raw, ""),
    };
    let port = if port_text.is_empty() {
        i64::from(default_port)
    } else {
        py_int(port_text)?
    };
    if !(0 < port && port < 65536) || host.is_empty() {
        return None;
    }
    Some((host.to_string(), port as u16))
}

/// Where a forwarding endpoint sends its frames: an optional `udp:` or `tcp:`
/// prefix, then what [`parse_endpoint`] reads. A bare string parses exactly
/// as it always did and means UDP; `tcp:host` without a port means the
/// caller's default (14550 in the config).
pub fn parse_target(raw: &str, default_port: u16) -> Option<(TargetTransport, String, u16)> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("tcp:") {
        return parse_endpoint(rest, default_port).map(|(host, port)| (TargetTransport::Tcp, host, port));
    }
    if let Some(rest) = trimmed.strip_prefix("udp:") {
        return parse_endpoint(rest, default_port).map(|(host, port)| (TargetTransport::Udp, host, port));
    }
    parse_endpoint(raw, default_port).map(|(host, port)| (TargetTransport::Udp, host, port))
}

/// The transport one `endpoints` entry names ([`parse_target`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetTransport {
    Udp,
    Tcp,
}

/// Whole MAVLink frames in `buf` by length and framing, and what is left. The
/// CRC belongs to the link crate; this only keeps a truncated or garbage
/// datagram from putting a partial frame on the uplink.
pub fn split_frames(buf: &[u8]) -> (Vec<&[u8]>, &[u8]) {
    let mut frames = Vec::new();
    let mut i = 0;
    let n = buf.len();
    while i < n {
        let total = match buf[i] {
            STX_V1 => {
                if n - i < 2 {
                    break;
                }
                buf[i + 1] as usize + V1_OVERHEAD
            }
            STX_V2 => {
                if n - i < 3 {
                    break;
                }
                let mut total = buf[i + 1] as usize + V2_OVERHEAD;
                if buf[i + 2] & IFLAG_SIGNED != 0 {
                    total += V2_SIGNATURE_LEN;
                }
                total
            }
            _ => {
                i += 1;
                continue;
            }
        };
        if total > MAX_FRAME {
            i += 1;
            continue;
        }
        if n - i < total {
            break;
        }
        frames.push(&buf[i..i + total]);
        i += total;
    }
    (frames, &buf[i..])
}

/// The system id a whole frame was sent under, 0 when unreadable.
pub fn frame_source_system(frame: &[u8]) -> u8 {
    if frame.len() >= 6 && frame[0] == STX_V1 {
        return frame[3];
    }
    if frame.len() >= 8 && frame[0] == STX_V2 {
        return frame[5];
    }
    0
}

/// What the OS says for an I/O error, without the "(os error N)" Rust adds.
fn strerror(err: &std::io::Error) -> String {
    let full = err.to_string();
    match full.rfind(" (os error") {
        Some(i) => full[..i].to_string(),
        None => full,
    }
}

#[cfg(unix)]
fn machine_name() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is as long as the length passed.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

#[cfg(not(unix))]
fn machine_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

/// This machine's own IPv4 addresses, as far as the system can tell.
fn local_host_addresses() -> Vec<String> {
    let Some(name) = machine_name() else { return Vec::new() };
    (name.as_str(), 0)
        .to_socket_addrs()
        .map(|it| {
            it.filter_map(|a| {
                if let IpAddr::V4(v4) = a.ip() {
                    Some(v4.to_string())
                } else {
                    None
                }
            })
            .collect()
        })
        .unwrap_or_default()
}

/// Where the log lines go (`warning`, `info`).
pub type Logger = Arc<dyn Fn(&str, &str) + Send + Sync>;
pub type Inject = Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;
/// Where the vehicle link itself is bound, asked afresh each time.
pub type LinkAddress = Arc<dyn Fn() -> Option<(String, u16)> + Send + Sync>;

#[derive(Clone)]
pub struct ForwarderConfig {
    pub host: String,
    pub port: u16,
    pub listen_host: String,
    /// 0 means any free port.
    pub listen_port: u16,
    pub endpoints: Vec<String>,
    pub allow_commands: bool,
    /// When false, no UDP mirror socket is opened; the TCP router can still run alone.
    pub udp_enabled: bool,
    /// An endpoint that said nothing for this long is forgotten.
    pub peer_ttl_s: f64,
    /// How long a name that would not resolve is left alone.
    pub resolve_retry_s: f64,
    /// Where the router's TCP server listens, "" for the default.
    pub tcp_listen_host: String,
    /// 0 keeps the TCP router off; a busy port falls back to a free one.
    pub tcp_listen_port: u16,
}

impl Default for ForwarderConfig {
    fn default() -> Self {
        ForwarderConfig {
            host: DEFAULT_HOST.into(),
            port: DEFAULT_PORT,
            listen_host: DEFAULT_LISTEN_HOST.into(),
            listen_port: DEFAULT_LISTEN_PORT,
            endpoints: Vec::new(),
            allow_commands: false,
            udp_enabled: true,
            peer_ttl_s: 30.0,
            resolve_retry_s: 30.0,
            tcp_listen_host: DEFAULT_TCP_LISTEN_HOST.into(),
            tcp_listen_port: 0,
        }
    }
}

struct State {
    sock: Option<Arc<UdpSocket>>,
    bound: Option<Addr>,
    resolved: Vec<Addr>,
    unresolved: Vec<Addr>,
    resolved_at: f64,
    peers: Vec<(Addr, f64)>,
    local_hosts: Vec<String>,
    error: String,
    notice: String,
    sent: u64,
    received: u64,
    injected: u64,
    dropped: u64,
    sysid_conflict: bool,
    refused: u64,
    /// The oldest first, at most [`MAX_REFUSED_PEERS`].
    refused_peers: VecDeque<Addr>,
    loop_blocked: Option<Addr>,
    tcp_listener: Option<Arc<TcpListener>>,
    tcp_bound: Option<Addr>,
    tcp_peers: Vec<Arc<TcpPeer>>,
    tcp_error: String,
    tcp_notice: String,
    tcp_sent: u64,
    tcp_received: u64,
    tcp_refused: u64,
    own_mirrored: u64,
    tcp_loop_blocked: Option<Addr>,
}

/// One live TCP connection: a station that dialed the router's port, or a
/// configured endpoint Corvus dialed. Its frames are the reader's side, the
/// bounded queue is the writer's, and `teardown` unblocks both.
struct TcpPeer {
    id: u64,
    addr: Addr,
    dialled: bool,
    out: Mutex<VecDeque<Vec<u8>>>,
    wake: Condvar,
    gone: AtomicBool,
    warned: AtomicBool,
    /// A clone of the socket, so `teardown` can shut the connection down
    /// from outside the reader and writer threads that own theirs.
    shutdown: Mutex<Option<TcpStream>>,
}

impl TcpPeer {
    /// Marks the connection dead and unblocks whatever its threads are
    /// blocked on: the socket is shut down, so a read and a write fail now
    /// instead of at their next timeout.
    fn teardown(&self) {
        self.gone.store(true, Ordering::SeqCst);
        self.wake.notify_all();
        let stream = lock(&self.shutdown).take();
        if let Some(stream) = stream {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    /// One frame onto the bounded queue; the oldest is dropped when it is
    /// full, so a station that stops draining costs the other stations
    /// nothing.
    fn enqueue(&self, frame: &[u8]) {
        let mut out = lock(&self.out);
        if out.len() >= MAX_TCP_QUEUE {
            out.pop_front();
        }
        out.push_back(frame.to_vec());
    }
}

struct Inner {
    cfg: Mutex<ForwarderConfig>,
    static_eps: Mutex<Vec<Addr>>,
    /// The `tcp:` entries of `endpoints`, dialed and redialed.
    tcp_eps: Mutex<Vec<Addr>>,
    allow_commands: AtomicBool,
    inject: Option<Inject>,
    link_address: Option<LinkAddress>,
    logger: Logger,
    clock: Arc<dyn Clock>,
    st: Mutex<State>,
    out: Mutex<VecDeque<Vec<u8>>>,
    wake: Condvar,
    stopping: AtomicBool,
    rx_running: AtomicBool,
    accept_running: AtomicBool,
    dial_running: AtomicBool,
    rx_handle: Mutex<Option<JoinHandle<()>>>,
    tx_handle: Mutex<Option<JoinHandle<()>>>,
    accept_handle: Mutex<Option<JoinHandle<()>>>,
    dial_handles: Mutex<Vec<JoinHandle<()>>>,
    rx_buf: Mutex<HashMap<Addr, Vec<u8>>>,
    next_peer: AtomicU64,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

fn normalize_config(mut cfg: ForwarderConfig) -> ForwarderConfig {
    if cfg.host.is_empty() {
        cfg.host = DEFAULT_HOST.into();
    }
    if cfg.port == 0 {
        cfg.port = DEFAULT_PORT;
    }
    if cfg.listen_host.is_empty() {
        cfg.listen_host = DEFAULT_LISTEN_HOST.into();
    }
    if cfg.tcp_listen_host.is_empty() {
        cfg.tcp_listen_host = DEFAULT_TCP_LISTEN_HOST.into();
    }
    cfg
}

fn parse_targets(cfg: &ForwarderConfig, logger: &Logger) -> (Vec<Addr>, Vec<Addr>) {
    let own = (cfg.listen_host.clone(), cfg.listen_port);
    let mut static_eps: Vec<Addr> = Vec::new();
    let mut tcp_eps: Vec<Addr> = Vec::new();
    let items = std::iter::once(format!("{}:{}", cfg.host, cfg.port)).chain(cfg.endpoints.iter().cloned());
    for item in items {
        match parse_target(&item, DEFAULT_PORT) {
            None => {
                logger("warning", &format!("ignoring unusable forward endpoint '{item}'"));
            }
            Some((TargetTransport::Udp, host, port)) => {
                let parsed = (host, port);
                if static_eps.contains(&parsed) {
                    continue;
                }
                if parsed == own {
                    logger(
                        "warning",
                        &format!("ignoring forward endpoint '{item}': it is this forwarder's own address"),
                    );
                    continue;
                }
                static_eps.push(parsed);
            }
            Some((TargetTransport::Tcp, host, port)) => {
                let parsed = (host, port);
                if !tcp_eps.contains(&parsed) {
                    tcp_eps.push(parsed);
                }
            }
        }
    }
    (static_eps, tcp_eps)
}

const DRAIN: Duration = Duration::from_millis(200);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Mirrors the vehicle link onto UDP endpoints and routes frames between it,
/// the stations and Corvus itself over TCP; optionally accepts theirs.
pub struct Forwarder {
    inner: Arc<Inner>,
}

impl Forwarder {
    pub fn new(
        cfg: ForwarderConfig,
        inject: Option<Inject>,
        link_address: Option<LinkAddress>,
        logger: Logger,
    ) -> Forwarder {
        Forwarder::with_clock(cfg, inject, link_address, logger, Arc::new(SystemClock))
    }

    pub fn with_clock(
        cfg: ForwarderConfig,
        inject: Option<Inject>,
        link_address: Option<LinkAddress>,
        logger: Logger,
        clock: Arc<dyn Clock>,
    ) -> Forwarder {
        let cfg = normalize_config(cfg);
        let allow = cfg.allow_commands;
        let (static_eps, tcp_eps) = parse_targets(&cfg, &logger);
        let st = State {
            sock: None,
            bound: None,
            resolved: Vec::new(),
            unresolved: Vec::new(),
            resolved_at: 0.0,
            peers: Vec::new(),
            local_hosts: Vec::new(),
            error: String::new(),
            notice: String::new(),
            sent: 0,
            received: 0,
            injected: 0,
            dropped: 0,
            sysid_conflict: false,
            refused: 0,
            refused_peers: VecDeque::new(),
            loop_blocked: None,
            tcp_listener: None,
            tcp_bound: None,
            tcp_peers: Vec::new(),
            tcp_error: String::new(),
            tcp_notice: String::new(),
            tcp_sent: 0,
            tcp_received: 0,
            tcp_refused: 0,
            own_mirrored: 0,
            tcp_loop_blocked: None,
        };
        Forwarder {
            inner: Arc::new(Inner {
                cfg: Mutex::new(cfg),
                static_eps: Mutex::new(static_eps),
                tcp_eps: Mutex::new(tcp_eps),
                allow_commands: AtomicBool::new(allow),
                inject,
                link_address,
                logger,
                clock,
                st: Mutex::new(st),
                out: Mutex::new(VecDeque::new()),
                wake: Condvar::new(),
                stopping: AtomicBool::new(false),
                rx_running: AtomicBool::new(false),
                accept_running: AtomicBool::new(false),
                dial_running: AtomicBool::new(false),
                rx_handle: Mutex::new(None),
                tx_handle: Mutex::new(None),
                accept_handle: Mutex::new(None),
                dial_handles: Mutex::new(Vec::new()),
                rx_buf: Mutex::new(HashMap::new()),
                next_peer: AtomicU64::new(1),
                threads: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Binds and runs. False (with the error set) only if nothing binds: the
    /// UDP mirror and the TCP router start independently, so one failing
    /// leaves the other working.
    pub fn start(&self) -> bool {
        let inner = &self.inner;
        {
            let st = lock(&inner.st);
            if st.sock.is_some() || st.tcp_listener.is_some() || !lock(&inner.dial_handles).is_empty() {
                return true;
            }
        }
        let cfg = inner.cfg_snapshot();
        let tcp_eps = lock(&inner.tcp_eps).clone();
        let (sock, bound, note, udp_err) = if cfg.udp_enabled {
            inner.bind(&cfg)
        } else {
            (
                None,
                (cfg.listen_host.clone(), cfg.listen_port),
                String::new(),
                String::new(),
            )
        };
        let (tcp_listener, tcp_bound, tcp_note, tcp_err) = inner.bind_tcp(&cfg);
        if sock.is_none() && tcp_listener.is_none() && tcp_eps.is_empty() {
            if !tcp_err.is_empty() {
                (inner.logger)("warning", &format!("MAVLink routing disabled: {tcp_err}"));
            }
            let error = if udp_err.is_empty() { tcp_err } else { udp_err };
            if !error.is_empty() {
                (inner.logger)("warning", &format!("MAVLink forwarding disabled: {error}"));
            }
            return false;
        }
        let udp_up = sock.is_some();
        let tcp_up = tcp_listener.is_some();
        {
            let mut st = lock(&inner.st);
            if udp_up {
                st.sock = sock.map(Arc::new);
                st.bound = Some(bound.clone());
                st.error.clear();
                st.notice = note;
            } else {
                st.error = udp_err;
            }
            st.sysid_conflict = false;
            st.refused = 0;
            st.refused_peers.clear();
            st.loop_blocked = None;
            st.local_hosts = local_host_addresses();
            if tcp_up {
                st.tcp_listener = tcp_listener;
                st.tcp_bound = tcp_bound.clone();
            }
            st.tcp_error = tcp_err;
            st.tcp_notice = tcp_note;
            st.tcp_refused = 0;
            st.tcp_loop_blocked = None;
        }
        if cfg.udp_enabled {
            inner.resolve_static(true);
        }
        inner.stopping.store(false, Ordering::SeqCst);
        if udp_up {
            inner.spawn_rx();
        }
        inner.ensure_tx();
        if tcp_up {
            inner.spawn_accept();
        }
        inner.spawn_dials(&tcp_eps);
        let allowed = if inner.allow_commands.load(Ordering::SeqCst) {
            "allowed"
        } else {
            "blocked"
        };
        if udp_up {
            let static_eps = lock(&inner.static_eps).clone();
            let targets = if static_eps.is_empty() {
                "nothing".to_string()
            } else {
                static_eps.iter().map(text).collect::<Vec<_>>().join(", ")
            };
            (inner.logger)(
                "info",
                &format!(
                    "MAVLink forwarding: mirroring to {targets}, listening on {}:{} (commands from other stations: {allowed})",
                    bound.0, bound.1,
                ),
            );
        } else if cfg.udp_enabled {
            let error = lock(&inner.st).error.clone();
            (inner.logger)("warning", &format!("MAVLink forwarding disabled: {error}"));
        }
        if tcp_up {
            (inner.logger)(
                "info",
                &format!(
                    "MAVLink routing: stations can connect over TCP on {}:{} (commands from other stations: {allowed})",
                    tcp_bound.as_ref().map(|a| a.0.clone()).unwrap_or_default(),
                    tcp_bound.as_ref().map(|a| a.1).unwrap_or(0),
                ),
            );
        }
        true
    }

    /// Applies updated settings without tearing down an unchanged transport:
    /// toggling commands, switching UDP on or off, or editing the UDP port
    /// leaves active TCP stations connected.
    pub fn reconfigure(&self, new_cfg: ForwarderConfig) -> bool {
        let inner = &self.inner;
        let new_cfg = normalize_config(new_cfg);
        let (new_static_eps, new_tcp_eps) = parse_targets(&new_cfg, &inner.logger);
        inner.allow_commands.store(new_cfg.allow_commands, Ordering::SeqCst);

        let old_cfg = inner.cfg_snapshot();
        let old_static_eps = lock(&inner.static_eps).clone();
        let old_tcp_eps = lock(&inner.tcp_eps).clone();

        let udp_changed = old_cfg.udp_enabled != new_cfg.udp_enabled
            || old_cfg.host != new_cfg.host
            || old_cfg.port != new_cfg.port
            || old_cfg.listen_host != new_cfg.listen_host
            || old_cfg.listen_port != new_cfg.listen_port
            || old_static_eps != new_static_eps;
        let tcp_listen_changed =
            old_cfg.tcp_listen_host != new_cfg.tcp_listen_host || old_cfg.tcp_listen_port != new_cfg.tcp_listen_port;
        let tcp_eps_changed = old_tcp_eps != new_tcp_eps;

        *lock(&inner.cfg) = new_cfg.clone();
        *lock(&inner.static_eps) = new_static_eps;
        *lock(&inner.tcp_eps) = new_tcp_eps.clone();

        if udp_changed {
            inner.stop_rx();
            {
                let mut st = lock(&inner.st);
                st.bound = None;
                st.peers.clear();
                st.resolved.clear();
                st.unresolved.clear();
                st.error.clear();
                st.notice.clear();
                st.loop_blocked = None;
                st.refused = 0;
                st.refused_peers.clear();
                st.sysid_conflict = false;
            }
            if new_cfg.udp_enabled {
                let (sock, bound, note, udp_err) = inner.bind(&new_cfg);
                let udp_up = sock.is_some();
                {
                    let mut st = lock(&inner.st);
                    if udp_up {
                        st.sock = sock.map(Arc::new);
                        st.bound = Some(bound);
                        st.notice = note;
                    } else {
                        st.error = udp_err;
                    }
                    st.local_hosts = local_host_addresses();
                }
                if udp_up {
                    inner.resolve_static(true);
                    inner.spawn_rx();
                }
            }
        }

        if tcp_listen_changed {
            inner.stop_accept();
            let drop_inbound = {
                let mut st = lock(&inner.st);
                let mut drop_peers = Vec::new();
                st.tcp_peers.retain(|p| {
                    if p.dialled {
                        true
                    } else {
                        drop_peers.push(Arc::clone(p));
                        false
                    }
                });
                st.tcp_bound = None;
                st.tcp_error.clear();
                st.tcp_notice.clear();
                drop_peers
            };
            for peer in drop_inbound {
                peer.teardown();
            }
            if new_cfg.tcp_listen_port > 0 {
                let (tcp_listener, tcp_bound, tcp_note, tcp_err) = inner.bind_tcp(&new_cfg);
                let tcp_up = tcp_listener.is_some();
                {
                    let mut st = lock(&inner.st);
                    if tcp_up {
                        st.tcp_listener = tcp_listener;
                        st.tcp_bound = tcp_bound;
                    }
                    st.tcp_error = tcp_err;
                    st.tcp_notice = tcp_note;
                }
                if tcp_up {
                    inner.spawn_accept();
                }
            }
        }

        if tcp_eps_changed {
            inner.stop_dials();
            let drop_dialled = {
                let mut st = lock(&inner.st);
                let mut drop_peers = Vec::new();
                st.tcp_peers.retain(|p| {
                    if p.dialled {
                        drop_peers.push(Arc::clone(p));
                        false
                    } else {
                        true
                    }
                });
                st.tcp_loop_blocked = None;
                drop_peers
            };
            for peer in drop_dialled {
                peer.teardown();
            }
            inner.spawn_dials(&new_tcp_eps);
        }

        let active = {
            let st = lock(&inner.st);
            st.sock.is_some() || st.tcp_listener.is_some() || !new_tcp_eps.is_empty()
        };
        if active {
            inner.stopping.store(false, Ordering::SeqCst);
            inner.ensure_tx();
        }
        active
    }

    /// A forwarder on `bridge`: its frames mirrored out, a configured
    /// endpoint's commands injected, the bridge's own listening socket never
    /// mirrored into, and everything Corvus itself transmits copied to every
    /// station. Call [`Forwarder::attach`] to start the mirror.
    pub fn for_bridge(cfg: ForwarderConfig, bridge: &crate::bridge::Bridge, logger: Logger) -> Arc<Forwarder> {
        let inject: Inject = {
            let bridge = bridge.clone();
            Arc::new(move |frame: &[u8]| bridge.inject_raw(frame))
        };
        let link_address: LinkAddress = {
            let bridge = bridge.clone();
            Arc::new(move || bridge.local_udp_address())
        };
        Arc::new(Forwarder::new(cfg, Some(inject), Some(link_address), logger))
    }

    /// Sends every raw frame the bridge receives to this forwarder, and every
    /// frame Corvus itself transmits through the same link to
    /// [`Forwarder::feed_own`].
    pub fn attach(self: &Arc<Self>, bridge: &crate::bridge::Bridge) {
        let fwd = Arc::clone(self);
        bridge.set_frame_sink(Some(Arc::new(move |raw: &[u8]| fwd.feed(raw))));
        let fwd = Arc::clone(self);
        bridge.set_tx_sink(Some(Arc::new(move |raw: &[u8]| fwd.feed_own(raw))));
    }

    /// Stops sending frames here. Detach before the forwarder is dropped: the
    /// bridge's sinks hold it.
    pub fn detach(bridge: &crate::bridge::Bridge) {
        bridge.set_frame_sink(None);
        bridge.set_tx_sink(None);
    }

    /// Idempotent teardown: threads joined, sockets closed, queues dropped.
    pub fn stop(&self) {
        let inner = &self.inner;
        inner.stopping.store(true, Ordering::SeqCst);
        inner.rx_running.store(false, Ordering::SeqCst);
        inner.accept_running.store(false, Ordering::SeqCst);
        inner.dial_running.store(false, Ordering::SeqCst);
        lock(&inner.out).clear();
        inner.wake.notify_all();
        let peers = {
            let mut st = lock(&inner.st);
            st.sock = None;
            st.tcp_listener = None;
            st.tcp_peers.clone()
        };
        for peer in &peers {
            peer.teardown();
        }
        if let Some(h) = lock(&inner.rx_handle).take() {
            let _ = h.join();
        }
        if let Some(h) = lock(&inner.tx_handle).take() {
            let _ = h.join();
        }
        if let Some(h) = lock(&inner.accept_handle).take() {
            let _ = h.join();
        }
        for h in lock(&inner.dial_handles).drain(..) {
            let _ = h.join();
        }
        // The accept and dial threads spawn per station threads; joining
        // them ends the spawning, so a second pass joins the stragglers.
        loop {
            let handles: Vec<JoinHandle<()>> = lock(&inner.threads).drain(..).collect();
            if handles.is_empty() {
                break;
            }
            for handle in handles {
                let _ = handle.join();
            }
        }
        let mut st = lock(&inner.st);
        st.peers.clear();
        st.bound = None;
        st.tcp_bound = None;
        st.tcp_peers.clear();
        drop(st);
        lock(&inner.rx_buf).clear();
    }

    /// Queues one raw frame from the aircraft. Never blocks.
    pub fn feed(&self, raw: &[u8]) {
        self.enqueue(raw, false);
    }

    /// Queues one raw frame Corvus itself put on the vehicle link, so every
    /// station sees the same conversation and does not repeat it. Never
    /// blocks; counted apart in [`Forwarder::routing`].
    pub fn feed_own(&self, raw: &[u8]) {
        self.enqueue(raw, true);
    }

    /// The one outbound path of the mirrors: the bounded queue the sender
    /// thread drains into the UDP targets and every TCP station.
    fn enqueue(&self, raw: &[u8], own: bool) {
        let inner = &self.inner;
        {
            let st = lock(&inner.st);
            if inner.stopping.load(Ordering::SeqCst)
                || raw.is_empty()
                || (st.sock.is_none() && st.tcp_listener.is_none() && st.tcp_peers.is_empty())
            {
                return;
            }
        }
        let mut out = lock(&inner.out);
        let full = out.len() >= MAX_QUEUE;
        if full {
            out.pop_front();
        }
        out.push_back(raw.to_vec());
        drop(out);
        let mut st = lock(&inner.st);
        if full {
            st.dropped += 1;
        }
        if own {
            st.own_mirrored += 1;
        }
        drop(st);
        inner.wake.notify_one();
    }

    pub fn error(&self) -> String {
        lock(&self.inner.st).error.clone()
    }

    pub fn notice(&self) -> String {
        lock(&self.inner.st).notice.clone()
    }

    /// The address actually bound, which is not always the one asked for.
    pub fn listen_address(&self) -> (String, u16) {
        self.inner.listen_address()
    }

    /// What the LINK tab shows.
    pub fn status(&self) -> Value {
        let inner = &self.inner;
        let cfg = inner.cfg_snapshot();
        let static_eps = lock(&inner.static_eps).clone();
        let (listen_host, listen_port) = inner.listen_address();
        let peers = inner.live_peers();
        let targets = inner.targets();
        let st = lock(&inner.st);
        let running = st.sock.is_some() && !inner.stopping.load(Ordering::SeqCst);
        let mut refused_from: Vec<&Addr> = st.refused_peers.iter().collect();
        refused_from.sort();
        json!({
            "running": running,
            "host": cfg.host,
            "port": cfg.port,
            "listen_host": listen_host,
            "listen_port": listen_port,
            "listen_port_requested": cfg.listen_port,
            "allow_commands": inner.allow_commands.load(Ordering::SeqCst),
            "endpoints": static_eps.iter().map(text).collect::<Vec<_>>(),
            "peers": peers.iter().map(text).collect::<Vec<_>>(),
            "targets": targets.iter().map(text).collect::<Vec<_>>(),
            "frames_sent": st.sent,
            "datagrams_received": st.received,
            "frames_injected": st.injected,
            "dropped": st.dropped,
            "sysid_conflict": st.sysid_conflict,
            "commands_refused": st.refused,
            "commands_refused_from": refused_from.into_iter().map(text).collect::<Vec<_>>(),
            "loop_blocked": st.loop_blocked.as_ref().map(text).unwrap_or_default(),
            "notice": if st.notice.is_empty() { Self::loop_text(&st) } else { st.notice.clone() },
            "error": st.error,
        })
    }

    fn loop_text(st: &State) -> String {
        match &st.loop_blocked {
            None => String::new(),
            Some((host, port)) => format!(
                "Not mirroring to {host}:{port}: Corvus receives the vehicle on that port, so every frame would come straight back. Choose another forwarding port, for example 14560, and set the other station's UDP link to it."
            ),
        }
    }

    /// The TCP side of the router: whether the station port is open, who is
    /// connected, and what flowed through it. The names and shapes are the
    /// contract of the LINK and ROUTING surfaces.
    pub fn routing(&self) -> Value {
        let inner = &self.inner;
        let cfg = inner.cfg_snapshot();
        let st = lock(&inner.st);
        let (host, port) = st
            .tcp_bound
            .clone()
            .unwrap_or((cfg.tcp_listen_host.clone(), cfg.tcp_listen_port));
        json!({
            "tcp_running": st.tcp_listener.is_some() && !inner.stopping.load(Ordering::SeqCst),
            "tcp_listen_host": host,
            "tcp_listen_port": port,
            "tcp_listen_port_requested": cfg.tcp_listen_port,
            "tcp_peers": st.tcp_peers.iter().map(|p| text(&p.addr)).collect::<Vec<_>>(),
            "tcp_frames_sent": st.tcp_sent,
            "tcp_frames_received": st.tcp_received,
            "tcp_commands_refused": st.tcp_refused,
            "own_frames_mirrored": st.own_mirrored,
            "tcp_notice": if st.tcp_notice.is_empty() {
                Self::tcp_loop_text(&st)
            } else {
                st.tcp_notice.clone()
            },
            "tcp_error": st.tcp_error,
        })
    }

    fn tcp_loop_text(st: &State) -> String {
        match &st.tcp_loop_blocked {
            None => String::new(),
            Some(addr) => format!(
                "Not routing through tcp {}: that is this router's own TCP port, so every frame would come straight back.",
                text(addr)
            ),
        }
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Inner {
    fn cfg_snapshot(&self) -> ForwarderConfig {
        lock(&self.cfg).clone()
    }

    fn spawn_rx(self: &Arc<Self>) {
        self.rx_running.store(true, Ordering::SeqCst);
        let me = Arc::clone(self);
        if let Ok(handle) = std::thread::Builder::new()
            .name("mav-forward-rx".into())
            .spawn(move || me.rx_loop())
        {
            *lock(&self.rx_handle) = Some(handle);
        }
    }

    fn stop_rx(&self) {
        self.rx_running.store(false, Ordering::SeqCst);
        lock(&self.st).sock = None;
        if let Some(h) = lock(&self.rx_handle).take() {
            let _ = h.join();
        }
    }

    fn ensure_tx(self: &Arc<Self>) {
        let mut slot = lock(&self.tx_handle);
        if slot.is_none() {
            let me = Arc::clone(self);
            if let Ok(handle) = std::thread::Builder::new()
                .name("mav-forward-tx".into())
                .spawn(move || me.tx_loop())
            {
                *slot = Some(handle);
            }
        }
    }

    fn spawn_accept(self: &Arc<Self>) {
        self.accept_running.store(true, Ordering::SeqCst);
        let me = Arc::clone(self);
        if let Ok(handle) = std::thread::Builder::new()
            .name("mav-router-accept".into())
            .spawn(move || me.accept_loop())
        {
            *lock(&self.accept_handle) = Some(handle);
        }
    }

    fn stop_accept(&self) {
        self.accept_running.store(false, Ordering::SeqCst);
        lock(&self.st).tcp_listener = None;
        if let Some(h) = lock(&self.accept_handle).take() {
            let _ = h.join();
        }
    }

    fn spawn_dials(self: &Arc<Self>, tcp_eps: &[Addr]) {
        if tcp_eps.is_empty() {
            return;
        }
        self.dial_running.store(true, Ordering::SeqCst);
        let mut handles = lock(&self.dial_handles);
        for (i, target) in tcp_eps.iter().enumerate() {
            let me = Arc::clone(self);
            let target = target.clone();
            if let Ok(handle) = std::thread::Builder::new()
                .name(format!("mav-router-dial-{i}"))
                .spawn(move || me.dial_loop(target))
            {
                handles.push(handle);
            }
        }
    }

    fn stop_dials(&self) {
        self.dial_running.store(false, Ordering::SeqCst);
        let handles: Vec<JoinHandle<()>> = lock(&self.dial_handles).drain(..).collect();
        for h in handles {
            let _ = h.join();
        }
    }

    fn listen_address(&self) -> Addr {
        let cfg = self.cfg_snapshot();
        lock(&self.st)
            .bound
            .clone()
            .unwrap_or((cfg.listen_host, cfg.listen_port))
    }

    fn bind(&self, cfg: &ForwarderConfig) -> (Option<UdpSocket>, Addr, String, String) {
        let requested = cfg.listen_port;
        let mut error = String::new();
        for (port, fallback) in [(requested, false), (0, true)] {
            if fallback && requested == 0 {
                break;
            }
            match self.open(&cfg.listen_host, port) {
                Ok(sock) => {
                    let bound = sock
                        .local_addr()
                        .map(|a| (a.ip().to_string(), a.port()))
                        .unwrap_or((cfg.listen_host.clone(), port));
                    let mut note = String::new();
                    if fallback {
                        note = format!(
                            "port {requested} was busy, listening on {}:{} instead",
                            bound.0, bound.1
                        );
                        (self.logger)("warning", &format!("MAVLink forwarding: {note}"));
                    }
                    return (Some(sock), bound, note, String::new());
                }
                Err(err) => {
                    error = format!("cannot listen on {}:{} ({})", cfg.listen_host, port, strerror(&err));
                }
            }
        }
        (None, (cfg.listen_host.clone(), requested), String::new(), error)
    }

    fn open(&self, listen_host: &str, port: u16) -> std::io::Result<UdpSocket> {
        let ip: Ipv4Addr = listen_host.parse().or_else(|_| {
            (listen_host, port)
                .to_socket_addrs()?
                .find_map(|a| if let IpAddr::V4(v4) = a.ip() { Some(v4) } else { None })
                .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidInput, "no IPv4 address"))
        })?;
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_reuse_address(true)?;
        socket.bind(&SocketAddr::new(IpAddr::V4(ip), port).into())?;
        let sock: UdpSocket = socket.into();
        sock.set_read_timeout(Some(DRAIN))?;
        Ok(sock)
    }

    /// Turns the static endpoints' host names into addresses, once; afterwards
    /// only the names that failed, at most every `resolve_retry_s`.
    fn resolve_static(&self, force: bool) {
        let now = self.clock.monotonic();
        let resolve_retry_s = self.cfg_snapshot().resolve_retry_s;
        let (pending, mut keep) = {
            let st = lock(&self.st);
            if !force && (st.unresolved.is_empty() || now - st.resolved_at < resolve_retry_s) {
                return;
            }
            if force {
                (lock(&self.static_eps).clone(), Vec::new())
            } else {
                (st.unresolved.clone(), st.resolved.clone())
            }
        };
        let mut unresolved: Vec<Addr> = Vec::new();
        for (host, port) in pending {
            let found = (host.as_str(), port)
                .to_socket_addrs()
                .ok()
                .and_then(|mut it| it.find(|a| a.is_ipv4()));
            match found {
                None => {
                    (self.logger)("warning", &format!("forward endpoint {host}:{port} does not resolve"));
                    unresolved.push((host, port));
                }
                Some(addr) => {
                    let entry = (addr.ip().to_string(), addr.port());
                    if !keep.contains(&entry) {
                        keep.push(entry);
                    }
                }
            }
        }
        let mut st = lock(&self.st);
        st.resolved = keep;
        st.unresolved = unresolved;
        st.resolved_at = now;
    }

    fn live_peers(&self) -> Vec<Addr> {
        let now = self.clock.monotonic();
        let peer_ttl_s = self.cfg_snapshot().peer_ttl_s;
        let mut st = lock(&self.st);
        let live: Vec<(Addr, f64)> = st
            .peers
            .iter()
            .filter(|(_, seen)| now - seen <= peer_ttl_s)
            .cloned()
            .collect();
        let addrs = live.iter().map(|(a, _)| a.clone()).collect();
        if live.len() != st.peers.len() {
            st.peers = live;
        }
        addrs
    }

    fn targets(&self) -> Vec<Addr> {
        let (bound, resolved) = {
            let st = lock(&self.st);
            (st.bound.clone(), st.resolved.clone())
        };
        let mut out: Vec<Addr> = Vec::new();
        for addr in resolved.into_iter().chain(self.live_peers()) {
            if out.contains(&addr) || Some(&addr) == bound.as_ref() {
                continue;
            }
            if self.is_vehicle_link(&addr) {
                self.note_loop(&addr);
                continue;
            }
            out.push(addr);
        }
        out
    }

    /// Is `addr` the socket Corvus receives the aircraft on? SITL and
    /// QGroundControl both default to UDP 14550, so accepting both defaults
    /// would mirror every frame straight back onto the vehicle link.
    fn is_vehicle_link(&self, addr: &Addr) -> bool {
        let Some(getter) = &self.link_address else { return false };
        let Some((host, port)) = getter() else { return false };
        if addr.1 != port {
            return false;
        }
        let peer = addr.0.as_str();
        if host.is_empty() || host == "0.0.0.0" {
            return peer.starts_with("127.") || lock(&self.st).local_hosts.iter().any(|h| h == peer);
        }
        if peer == host {
            return true;
        }
        peer.starts_with("127.") && host.starts_with("127.")
    }

    fn note_loop(&self, addr: &Addr) {
        {
            let mut st = lock(&self.st);
            if st.loop_blocked.as_ref() == Some(addr) {
                return;
            }
            st.loop_blocked = Some(addr.clone());
        }
        (self.logger)(
            "warning",
            &format!(
                "not forwarding to {}:{}: that is the port Corvus receives the vehicle on, so every frame would come straight back. Set forwarding to another port (for example 14560) and point the other station's UDP link at it.",
                addr.0, addr.1
            ),
        );
    }

    fn tx_loop(&self) {
        while !self.stopping.load(Ordering::SeqCst) {
            let batch: Vec<Vec<u8>> = {
                let mut out = lock(&self.out);
                if out.is_empty() {
                    let (guard, _) = self.wake.wait_timeout(out, DRAIN).unwrap_or_else(|e| e.into_inner());
                    drop(guard);
                    continue;
                }
                out.drain(..).collect()
            };
            // The socket is cloned out of the lock first: an `if let` keeps
            // its scrutinee's guard until the end of the statement, and the
            // body takes the state lock again.
            let sock = lock(&self.st).sock.clone();
            if let Some(sock) = sock {
                let retry = !lock(&self.st).unresolved.is_empty();
                if retry {
                    self.resolve_static(false);
                }
                let targets = self.targets();
                for frame in &batch {
                    for (host, port) in &targets {
                        let sent = host.parse::<Ipv4Addr>().map_err(|_| ()).and_then(|ip| {
                            sock.send_to(frame, SocketAddr::new(IpAddr::V4(ip), *port))
                                .map_err(|_| ())
                        });
                        let mut st = lock(&self.st);
                        if sent.is_ok() {
                            st.sent += 1;
                        } else {
                            st.dropped += 1;
                        }
                    }
                }
            }
            let frames: Vec<&[u8]> = batch.iter().map(|f| f.as_slice()).collect();
            self.push_frames(&frames, None);
        }
    }

    /// The router's TCP listen port: the requested one, then any free port.
    /// A busy port is a notice, not an error.
    fn bind_tcp(&self, cfg: &ForwarderConfig) -> (Option<Arc<TcpListener>>, Option<Addr>, String, String) {
        let requested = cfg.tcp_listen_port;
        if requested == 0 {
            return (None, None, String::new(), String::new());
        }
        let mut error = String::new();
        for (port, fallback) in [(requested, false), (0, true)] {
            match Self::open_tcp(&cfg.tcp_listen_host, port) {
                Ok(listener) => {
                    let bound = listener
                        .local_addr()
                        .map(|a| (a.ip().to_string(), a.port()))
                        .unwrap_or((cfg.tcp_listen_host.clone(), port));
                    let mut note = String::new();
                    if fallback {
                        note = format!("TCP port {requested} was busy, routing on {}:{}", bound.0, bound.1);
                        (self.logger)("warning", &format!("MAVLink routing: {note}"));
                    }
                    return (Some(Arc::new(listener)), Some(bound), note, String::new());
                }
                Err(err) => {
                    error = format!("cannot listen on {}:{} ({})", cfg.tcp_listen_host, port, strerror(&err));
                }
            }
        }
        (None, None, String::new(), error)
    }

    fn open_tcp(host: &str, port: u16) -> std::io::Result<TcpListener> {
        let ip: Ipv4Addr = host.parse().or_else(|_| {
            (host, port)
                .to_socket_addrs()?
                .find_map(|a| if let IpAddr::V4(v4) = a.ip() { Some(v4) } else { None })
                .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidInput, "no IPv4 address"))
        })?;
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        socket.set_reuse_address(true)?;
        socket.bind(&SocketAddr::new(IpAddr::V4(ip), port).into())?;
        socket.listen(TCP_BACKLOG)?;
        socket.set_nonblocking(true)?;
        Ok(socket.into())
    }

    /// Hands one frame to every TCP station except the one it came from.
    fn push_frame(&self, frame: &[u8], skip: Option<&Arc<TcpPeer>>) {
        self.push_frames(&[frame], skip);
    }

    /// The bounded queues are append only and never block, so the 50 Hz
    /// vehicle stream and the UDP receive path cannot be stalled by a
    /// station that stopped draining.
    fn push_frames(&self, frames: &[&[u8]], skip: Option<&Arc<TcpPeer>>) {
        let peers = lock(&self.st).tcp_peers.clone();
        for peer in peers {
            if skip.is_some_and(|s| Arc::ptr_eq(s, &peer)) {
                continue;
            }
            for frame in frames {
                peer.enqueue(frame);
            }
            peer.wake.notify_one();
        }
    }

    /// Accepts stations on the port the operator opened, one thread pair per
    /// connection. The listener is nonblocking and this polls, so `stop`
    /// never waits on `accept`.
    fn accept_loop(self: &Arc<Self>) {
        let mut complained = false;
        while !self.stopping.load(Ordering::SeqCst) && self.accept_running.load(Ordering::SeqCst) {
            let listener = lock(&self.st).tcp_listener.clone();
            let Some(listener) = listener else { break };
            match listener.accept() {
                Ok((stream, from)) => {
                    complained = false;
                    self.take_client(stream, from);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if err.kind() != ErrorKind::WouldBlock => {
                    // A refused or aborted connection does not close the
                    // listener: one line about the first failure is all the
                    // operator needs, not one per poll.
                    if !complained {
                        complained = true;
                        (self.logger)(
                            "warning",
                            &format!("MAVLink routing: accept failed ({})", strerror(&err)),
                        );
                    }
                    std::thread::sleep(DRAIN);
                }
                Err(_) => {}
            }
            self.prune_threads();
            std::thread::sleep(ACCEPT_POLL);
        }
    }

    fn take_client(self: &Arc<Self>, stream: TcpStream, from: SocketAddr) {
        // A Windows accept inherits the listener's nonblocking mode; the
        // client threads want timeouts, not polls.
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(DRAIN));
        let _ = stream.set_write_timeout(Some(TCP_WRITE_TIMEOUT));
        let addr = (from.ip().to_string(), from.port());
        let Some((peer, reader, writer)) = self.split_stream(stream, addr, false) else {
            return;
        };
        lock(&self.st).tcp_peers.push(Arc::clone(&peer));
        let reader = {
            let me = Arc::clone(self);
            let for_reader = Arc::clone(&peer);
            std::thread::Builder::new()
                .name(format!("mav-router-rx-{}", peer.id))
                .spawn(move || me.peer_reader(&for_reader, reader))
        };
        let writer = {
            let me = Arc::clone(self);
            let for_writer = Arc::clone(&peer);
            std::thread::Builder::new()
                .name(format!("mav-router-tx-{}", peer.id))
                .spawn(move || me.peer_writer(for_writer, writer))
        };
        let handles = lock(&self.threads);
        match (reader, writer) {
            (Ok(rx), Ok(tx)) => {
                let mut handles = handles;
                handles.push(rx);
                handles.push(tx);
            }
            (Ok(handle), Err(_)) | (Err(_), Ok(handle)) => {
                // Half the connection's threads exist: tear it down and wait
                // for the survivor, so it cannot outlive `stop`.
                drop(handles);
                peer.teardown();
                let _ = handle.join();
                lock(&self.st).tcp_peers.retain(|p| !Arc::ptr_eq(p, &peer));
            }
            (Err(_), Err(_)) => {
                drop(handles);
                peer.teardown();
                lock(&self.st).tcp_peers.retain(|p| !Arc::ptr_eq(p, &peer));
            }
        }
    }

    /// Splits one accepted or dialed socket into the reader's half, the
    /// writer's half and the shutdown handle the peer keeps. None when the
    /// process is out of file descriptors: the connection is dropped, the
    /// rest of the router is not.
    fn split_stream(
        &self,
        stream: TcpStream,
        addr: Addr,
        dialled: bool,
    ) -> Option<(Arc<TcpPeer>, TcpStream, TcpStream)> {
        let reader = stream.try_clone().ok()?;
        let writer = stream.try_clone().ok()?;
        let peer = Arc::new(TcpPeer {
            id: self.next_peer.fetch_add(1, Ordering::SeqCst),
            addr,
            dialled,
            out: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            gone: AtomicBool::new(false),
            warned: AtomicBool::new(false),
            shutdown: Mutex::new(Some(stream)),
        });
        Some((peer, reader, writer))
    }

    /// Reads one station's byte stream until it ends. The framing buffer is
    /// capped like the UDP ones, so garbage without end cannot grow it.
    fn peer_reader(&self, peer: &Arc<TcpPeer>, mut stream: TcpStream) {
        let mut chunk = vec![0u8; TCP_CHUNK];
        let mut pending: Vec<u8> = Vec::new();
        while !peer.gone.load(Ordering::SeqCst) && !self.stopping.load(Ordering::SeqCst) {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    pending.extend_from_slice(&chunk[..n]);
                    for frame in take_frames(&mut pending) {
                        self.station_frame(peer, &frame);
                    }
                }
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        peer.teardown();
        lock(&self.st).tcp_peers.retain(|p| !Arc::ptr_eq(p, peer));
    }

    /// Drains one station's queue to its socket; the queue is bounded and
    /// the write is timed, so a station that stops draining is dropped
    /// instead of holding the frame or the others.
    fn peer_writer(&self, peer: Arc<TcpPeer>, mut stream: TcpStream) {
        while !peer.gone.load(Ordering::SeqCst) && !self.stopping.load(Ordering::SeqCst) {
            let frames: Vec<Vec<u8>> = {
                let mut out = lock(&peer.out);
                if out.is_empty() {
                    let (guard, _) = peer.wake.wait_timeout(out, DRAIN).unwrap_or_else(|e| e.into_inner());
                    drop(guard);
                    continue;
                }
                out.drain(..).collect()
            };
            let mut sent = 0u64;
            let mut failed = false;
            for frame in &frames {
                match stream.write_all(frame) {
                    Ok(()) => sent += 1,
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
            lock(&self.st).tcp_sent += sent;
            if failed {
                peer.teardown();
                break;
            }
        }
        peer.teardown();
    }

    /// One whole frame from a TCP station: routed to the other stations, and
    /// put on the vehicle's uplink only when the operator allowed commanding.
    /// A TCP connection was opened deliberately, so the UDP rule that only
    /// a configured endpoint may command does not apply to it.
    fn station_frame(&self, peer: &Arc<TcpPeer>, frame: &[u8]) {
        lock(&self.st).tcp_received += 1;
        if frame_source_system(frame) == CORVUS_SYSTEM_ID {
            self.note_sysid_conflict();
            return;
        }
        self.push_frame(frame, Some(peer));
        if !self.allow_commands.load(Ordering::SeqCst) {
            lock(&self.st).tcp_refused += 1;
            if !peer.warned.swap(true, Ordering::SeqCst) {
                (self.logger)(
                    "warning",
                    &format!(
                        "refusing to forward commands from {}. Commanding from other stations is off. Turn it on if this station should command the aircraft.",
                        text(&peer.addr)
                    ),
                );
            }
            return;
        }
        if let Some(inject) = self.inject.as_ref() {
            if inject(frame) {
                lock(&self.st).injected += 1;
            }
        }
    }

    /// Dials one configured `tcp:` endpoint and serves it until it dies, then
    /// again: a station that closed is re-dialed, a name that came back is
    /// re-resolved, and one that is down is retried with the bridge's backoff.
    fn dial_loop(self: &Arc<Self>, target: Addr) {
        let mut attempt: i64 = 0;
        while !self.stopping.load(Ordering::SeqCst) && self.dial_running.load(Ordering::SeqCst) {
            attempt += 1;
            match self.dial(&target) {
                Ok(stream) => {
                    (self.logger)(
                        "info",
                        &format!(
                            "MAVLink routing: connected to tcp {}{}",
                            text(&target),
                            if attempt > 1 { " again" } else { "" }
                        ),
                    );
                    attempt = 0;
                    self.serve_outbound(stream, target.clone());
                    if self.stopping.load(Ordering::SeqCst) || !self.dial_running.load(Ordering::SeqCst) {
                        break;
                    }
                    (self.logger)(
                        "warning",
                        &format!("connection to tcp {} lost, reconnecting", text(&target)),
                    );
                }
                Err(err) => {
                    if attempt == 1 {
                        (self.logger)(
                            "warning",
                            &format!("cannot connect to tcp {} ({}), retrying", text(&target), strerror(&err)),
                        );
                    }
                }
            }
            self.prune_threads();
            let delay = crate::bridge::reconnect_delay(attempt.max(1), crate::bridge::jitter_unit());
            self.sleep_stopping(delay);
        }
    }

    /// One dial attempt: resolved afresh every time, and bounded so a dead
    /// host cannot hold `stop` for minutes.
    fn dial(&self, target: &Addr) -> std::io::Result<TcpStream> {
        let addr = (target.0.as_str(), target.1)
            .to_socket_addrs()?
            .find(|a| a.is_ipv4())
            .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidInput, "no IPv4 address"))?;
        if self.is_own_tcp_route(&addr) {
            self.note_tcp_route(target);
            return Err(std::io::Error::new(
                ErrorKind::ConnectionRefused,
                "that is this router's own TCP port",
            ));
        }
        let stream = TcpStream::connect_timeout(&addr, TCP_CONNECT_TIMEOUT)?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(DRAIN));
        let _ = stream.set_write_timeout(Some(TCP_WRITE_TIMEOUT));
        Ok(stream)
    }

    /// Would `addr` be this router's own listening port? A forwarder that
    /// dialed itself would read its own mirror back and hand it around.
    fn is_own_tcp_route(&self, addr: &SocketAddr) -> bool {
        let Some((host, port)) = lock(&self.st).tcp_bound.clone() else {
            return false;
        };
        if port != addr.port() {
            return false;
        }
        let peer = addr.ip().to_string();
        if peer == host {
            return true;
        }
        host == "0.0.0.0" && addr.ip().is_loopback()
    }

    fn note_tcp_route(&self, target: &Addr) {
        {
            let mut st = lock(&self.st);
            if st.tcp_loop_blocked.as_ref() == Some(target) {
                return;
            }
            st.tcp_loop_blocked = Some(target.clone());
        }
        (self.logger)(
            "warning",
            &format!(
                "not routing through tcp {}: that is this router's own TCP port, so every frame would come straight back",
                text(target)
            ),
        );
    }

    /// Serves one dialed endpoint: the writer on its own thread, the reading
    /// inline, because this thread has nothing else to do until it ends.
    fn serve_outbound(self: &Arc<Self>, stream: TcpStream, target: Addr) {
        let Some((peer, reader, writer)) = self.split_stream(stream, target, true) else {
            return;
        };
        lock(&self.st).tcp_peers.push(Arc::clone(&peer));
        let for_writer = Arc::clone(&peer);
        let spawn = {
            let me = Arc::clone(self);
            std::thread::Builder::new()
                .name(format!("mav-router-tx-{}", peer.id))
                .spawn(move || me.peer_writer(for_writer, writer))
        };
        match spawn {
            Ok(handle) => {
                lock(&self.threads).push(handle);
            }
            Err(_) => {
                peer.teardown();
                lock(&self.st).tcp_peers.retain(|p| !Arc::ptr_eq(p, &peer));
                return;
            }
        }
        self.peer_reader(&peer, reader);
    }

    /// Sleep that returns early when the router is stopping.
    fn sleep_stopping(&self, seconds: f64) {
        let mut slept = 0.0;
        while slept < seconds && !self.stopping.load(Ordering::SeqCst) && self.dial_running.load(Ordering::SeqCst) {
            let chunk = (seconds - slept).min(0.1);
            std::thread::sleep(Duration::from_secs_f64(chunk));
            slept += chunk;
        }
    }

    /// Forgets the station threads that already ended, so a station that
    /// reconnects all day does not grow the join list.
    fn prune_threads(&self) {
        lock(&self.threads).retain(|handle| !handle.is_finished());
    }

    fn rx_loop(&self) {
        let mut buf = vec![0u8; 65535];
        while !self.stopping.load(Ordering::SeqCst) && self.rx_running.load(Ordering::SeqCst) {
            let Some(sock) = lock(&self.st).sock.clone() else { break };
            let (len, from) = match sock.recv_from(&mut buf) {
                Ok(got) => got,
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
                Err(_) => {
                    if self.stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
            };
            if len == 0 {
                continue;
            }
            let addr: Addr = (from.ip().to_string(), from.port());
            self.take_datagram(&addr, &buf[..len]);
        }
    }

    fn take_datagram(&self, addr: &Addr, data: &[u8]) {
        if lock(&self.st).bound.as_ref() == Some(addr) {
            return;
        }
        if self.is_vehicle_link(addr) {
            self.note_loop(addr);
            return;
        }
        lock(&self.st).received += 1;
        let frames: Vec<Vec<u8>> = {
            let mut rx = lock(&self.rx_buf);
            let mut buffered = rx.get(addr).cloned().unwrap_or_default();
            buffered.extend_from_slice(data);
            let (frames, remainder) = split_frames(&buffered);
            let frames: Vec<Vec<u8>> = frames.into_iter().map(<[u8]>::to_vec).collect();
            if !remainder.is_empty() && remainder.len() < MAX_FRAME {
                rx.insert(addr.clone(), remainder.to_vec());
            } else {
                rx.remove(addr);
            }
            frames
        };
        if lock(&self.rx_buf).len() > MAX_RX_BUFFERS {
            self.drop_stale_rx_buffers();
        }
        if frames.is_empty() {
            return;
        }
        let allow_commands = self.allow_commands.load(Ordering::SeqCst);
        let now = self.clock.monotonic();
        let may_command = {
            let mut st = lock(&self.st);
            match st.peers.iter_mut().find(|(a, _)| a == addr) {
                Some(entry) => entry.1 = now,
                None => st.peers.push((addr.clone(), now)),
            }
            allow_commands && st.resolved.contains(addr)
        };
        if allow_commands && !may_command {
            self.note_command_refused(addr);
        }
        for frame in &frames {
            if frame_source_system(frame) == CORVUS_SYSTEM_ID {
                self.note_sysid_conflict();
                continue;
            }
            self.push_frame(frame, None);
            let Some(inject) = (if may_command { self.inject.as_ref() } else { None }) else {
                continue;
            };
            if inject(frame) {
                lock(&self.st).injected += 1;
            }
        }
    }

    fn drop_stale_rx_buffers(&self) {
        let now = self.clock.monotonic();
        let peer_ttl_s = self.cfg_snapshot().peer_ttl_s;
        let live: Vec<Addr> = lock(&self.st)
            .peers
            .iter()
            .filter(|(_, seen)| now - seen <= peer_ttl_s)
            .map(|(a, _)| a.clone())
            .collect();
        lock(&self.rx_buf).retain(|a, _| live.contains(a));
    }

    fn note_command_refused(&self, addr: &Addr) {
        let first = {
            let mut st = lock(&self.st);
            st.refused += 1;
            let first = !st.refused_peers.contains(addr);
            if first {
                if st.refused_peers.len() >= MAX_REFUSED_PEERS {
                    st.refused_peers.pop_front();
                }
                st.refused_peers.push_back(addr.clone());
            }
            first
        };
        if !first {
            return;
        }
        let static_eps = lock(&self.static_eps).clone();
        let configured = if static_eps.is_empty() {
            "none".to_string()
        } else {
            static_eps.iter().map(text).collect::<Vec<_>>().join(", ")
        };
        (self.logger)(
            "warning",
            &format!(
                "refusing to forward commands from {}:{}. Commanding is allowed only from the configured endpoints ({configured}). Add it to the forwarding endpoint list if this station should be able to command the aircraft.",
                addr.0, addr.1
            ),
        );
    }

    fn note_sysid_conflict(&self) {
        {
            let mut st = lock(&self.st);
            if st.sysid_conflict {
                return;
            }
            st.sysid_conflict = true;
        }
        (self.logger)(
            "warning",
            &format!(
                "the other station is transmitting as MAVLink system {CORVUS_SYSTEM_ID}, the same id Corvus uses. Give it its own (QGroundControl: Application Settings \u{2192} MAVLink \u{2192} Ground Station system ID)"
            ),
        );
    }
}

/// Whole frames off one station's byte stream, keeping what is left: the same
/// resync as the UDP path, with the buffer dropped once it holds more than a
/// frame's worth of nothing, so a peer that sends garbage without end cannot
/// grow it.
fn take_frames(pending: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let (frames, rest) = split_frames(pending);
    let keep = rest.len() < MAX_FRAME;
    let consumed = pending.len() - rest.len();
    let frames: Vec<Vec<u8>> = frames.into_iter().map(<[u8]>::to_vec).collect();
    if keep {
        pending.drain(..consumed);
    } else {
        pending.clear();
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len() / 2)
            .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn a_bare_endpoint_is_udp_and_the_prefixes_pick_the_transport() {
        let udp = |h: &str, p: u16| Some((TargetTransport::Udp, h.to_string(), p));
        let tcp = |h: &str, p: u16| Some((TargetTransport::Tcp, h.to_string(), p));
        // A bare string is exactly what parse_endpoint always answered.
        assert_eq!(parse_target("host", 14550), udp("host", 14550));
        assert_eq!(parse_target("host:1", 14550), udp("host", 1));
        assert_eq!(parse_target("  h : 12 ", 14550), udp("h ", 12));
        assert_eq!(parse_target("a:b:5", 14550), udp("a:b", 5));
        assert_eq!(parse_target(":123", 14550), udp(":123", 14550));
        assert_eq!(parse_target("::1", 14550), udp(":", 1));
        assert_eq!(parse_target("", 14550), None);
        assert_eq!(parse_target("host:65536", 14550), None);
        // The prefixes name the transport; the default port applies to both.
        assert_eq!(parse_target("udp:host", 14550), udp("host", 14550));
        assert_eq!(parse_target("udp:1.2.3.4:14560", 14550), udp("1.2.3.4", 14560));
        assert_eq!(parse_target("tcp:host", 14550), tcp("host", 14550));
        assert_eq!(parse_target("tcp:1.2.3.4:14560", 14550), tcp("1.2.3.4", 14560));
        assert_eq!(parse_target(" tcp:1.2.3.4 ", 14550), tcp("1.2.3.4", 14550));
        // The prefix rescues neither an empty rest nor a bad port.
        assert_eq!(parse_target("tcp:", 14550), None);
        assert_eq!(parse_target("tcp:host:x", 14550), None);
        assert_eq!(parse_target("tcp:host:0", 14550), None);
        assert_eq!(parse_target("udp:", 14550), None);
        assert_eq!(parse_target("udp:host:99999", 14550), None);
    }

    #[test]
    fn a_stations_stream_is_framed_across_chunks_and_cannot_grow() {
        let whole = hex("fd0300000101010000000102030000");
        let mut pending = Vec::new();
        pending.extend_from_slice(&whole[..5]);
        assert!(take_frames(&mut pending).is_empty(), "half a frame is no frame");
        pending.extend_from_slice(&whole[5..]);
        assert_eq!(take_frames(&mut pending), vec![whole], "the two halves are one");
        assert!(pending.is_empty());

        // Garbage between frames is skipped, a partial tail is kept.
        let one = hex("fe050301010001020304050000");
        pending.extend_from_slice(&hex("00aa"));
        pending.extend_from_slice(&one);
        pending.extend_from_slice(&hex("fd03"));
        assert_eq!(take_frames(&mut pending), vec![one]);
        assert_eq!(pending, hex("fd03"));

        // More than a frame's worth of nothing is dropped: a peer that sends
        // garbage without end cannot grow the buffer.
        pending.clear();
        pending.extend_from_slice(&[0u8; MAX_FRAME + 1][..]);
        assert!(take_frames(&mut pending).is_empty());
        assert!(pending.is_empty());
    }

    #[test]
    fn a_station_queue_drops_the_oldest_at_its_bound() {
        let peer = TcpPeer {
            id: 1,
            addr: ("127.0.0.1".into(), 14550),
            dialled: false,
            out: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            gone: AtomicBool::new(false),
            warned: AtomicBool::new(false),
            shutdown: Mutex::new(None),
        };
        let pushed = MAX_TCP_QUEUE + 10;
        for i in 0..pushed {
            peer.enqueue(&[i as u8; 4]);
        }
        let out = lock(&peer.out);
        assert_eq!(out.len(), MAX_TCP_QUEUE, "the queue holds its bound");
        assert_eq!(
            out.front().map(|f| f.as_slice()),
            Some([(pushed - MAX_TCP_QUEUE) as u8; 4].as_slice()),
            "the oldest of the overflow is dropped"
        );
        assert_eq!(
            out.back().map(|f| f.as_slice()),
            Some([(pushed - 1) as u8; 4].as_slice()),
            "the newest frames survive"
        );
        drop(out);
        peer.teardown();
        assert!(peer.gone.load(Ordering::SeqCst));
    }

    #[test]
    fn the_stations_refused_are_not_remembered_without_end() {
        let said = Arc::new(AtomicU64::new(0));
        let count = Arc::clone(&said);
        let logger: Logger = Arc::new(move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let fwd = Forwarder::new(ForwarderConfig::default(), None, None, logger);
        let before = said.load(Ordering::SeqCst);
        for port in 1..=1000 {
            fwd.inner.note_command_refused(&("192.0.2.1".into(), port));
            fwd.inner.note_command_refused(&("192.0.2.1".into(), port));
        }
        assert_eq!(said.load(Ordering::SeqCst) - before, 1000, "each is said once");
        let status = fwd.status();
        assert_eq!(status["commands_refused"], 2000);
        let from = status["commands_refused_from"].as_array().unwrap();
        assert_eq!(from.len(), 256);
        assert_eq!(
            (&from[0], &from[255]),
            (&json!("192.0.2.1:745"), &json!("192.0.2.1:1000"))
        );
    }
}
