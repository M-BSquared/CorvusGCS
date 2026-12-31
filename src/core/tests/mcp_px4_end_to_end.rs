//! An AI client over real HTTP against the whole core and a scripted PX4 over
//! real UDP: every built in MCP tool is called through `POST /mcp`, and what
//! the vehicle received on the wire is what PX4 expects (the mode triple, the
//! AMSL takeoff altitude, the byte exact INT32 parameter, the command list of
//! the capabilities). A plugin tool goes out to a window and its answer comes
//! back to the client.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use corvus_core::link::plain::connection::{open, Options};
use corvus_core::link::plain::defs::Wire;
use corvus_core::link::plain::{Message, Value};
use corvus_core::mcp::McpService;
use corvus_core::{CoreBuilder, Http, HttpInfo, HttpOptions, Options as CoreOptions, VehicleModule, VehicleService};
use serde_json::{json, Value as Json};

const HOME_AMSL_M: f64 = 560.0;

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[path = "support/px4_rules.rs"]
mod px4_rules;

/// One received message the test looks at: its name and its numeric fields.
#[derive(Clone, Debug)]
struct Seen {
    name: String,
    fields: Vec<(String, f64)>,
    text: String,
}

impl Seen {
    fn f(&self, key: &str) -> f64 {
        self.fields.iter().find(|(k, _)| k == key).map_or(f64::NAN, |(_, v)| *v)
    }

    /// What PX4 v1.18.0 would turn this down for, if it would.
    fn breaks_a_rule(&self) -> Option<String> {
        use px4_rules::Place;
        let mission = self.name == "MISSION_ITEM_INT";
        if !mission && self.name != "COMMAND_LONG" && self.name != "COMMAND_INT" {
            return None;
        }
        // An item in MAV_FRAME_MISSION names no place.
        let degrees = self.name == "COMMAND_INT" || (mission && self.f("frame") != 2.0);
        let place = if degrees { Place::Degrees } else { Place::Plain };
        let last = if self.name == "COMMAND_LONG" {
            ["param5", "param6", "param7"]
        } else {
            ["x", "y", "z"]
        };
        let mut params = [f64::NAN; 7];
        for (slot, key) in ["param1", "param2", "param3", "param4"].iter().chain(&last).enumerate() {
            params[slot] = self.f(key);
        }
        let command = self.f("command") as i64;
        let bad = px4_rules::refused_param(command, &params, mission, place)?;
        Some(format!("{} {command}: parameter {bad} of {params:?}", self.name))
    }
}

struct Vehicle {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// name, MAV_PARAM_TYPE, the four bytes of the float field
    params: Arc<Mutex<Vec<(String, i64, u32)>>>,
    /// What PX4 v1.18.0 would have refused. Every test ends with it empty.
    broken: Arc<Mutex<Vec<String>>>,
}

fn int(v: i64) -> Value {
    Value::Int(i128::from(v))
}

fn param_value(name: &str, ty: i64, bits: u32, index: i64, count: i64) -> Message {
    let mut id = name.as_bytes().to_vec();
    id.resize(16, 0);
    Message::named("PARAM_VALUE", Wire::V2)
        .unwrap()
        .with("param_id", Value::Bytes(id))
        .with("param_value", Value::Float(f64::from(f32::from_bits(bits))))
        .with("param_type", int(ty))
        .with("param_count", int(count))
        .with("param_index", int(index))
}

impl Vehicle {
    fn start(port: u16) -> Vehicle {
        Vehicle::with(port, 12)
    }

    /// `autopilot` is the MAV_AUTOPILOT: 12 for PX4, 3 for ArduPilot.
    fn with(port: u16, autopilot: i64) -> Vehicle {
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        // PX4 carries an INT32 as its own bytes in the float field.
        let params = Arc::new(Mutex::new(vec![
            ("COM_RC_IN_MODE".to_string(), 6, 1u32),
            ("MPC_XY_VEL_MAX".to_string(), 9, 12.0f32.to_bits()),
            ("NAV_DLL_ACT".to_string(), 6, 0u32),
            ("SYS_AUTOSTART".to_string(), 6, 4001u32),
        ]));
        let (s, log, table) = (Arc::clone(&stop), Arc::clone(&seen), Arc::clone(&params));
        let broken = Arc::new(Mutex::new(Vec::new()));
        let rules = Arc::clone(&broken);
        let thread = std::thread::spawn(move || {
            let opts = Options {
                source_system: 1,
                source_component: 1,
                input: false,
                ..Options::default()
            };
            let conn = open(&format!("udpout:127.0.0.1:{port}"), &opts).unwrap();
            let mut last = Instant::now() - Duration::from_secs(1);
            let (mut armed, mut custom_mode, mut total, mut airborne) = (false, 196_608i64, 0i64, false);
            let ack = |command: i64, result: i64| {
                Message::named("COMMAND_ACK", Wire::V2)
                    .unwrap()
                    .with("command", int(command))
                    .with("result", int(result))
            };
            let mission_ack = |kind: f64| {
                Message::named("MISSION_ACK", Wire::V2)
                    .unwrap()
                    .with("mission_type", int(kind as i64))
                    .with("target_system", int(254))
                    .with("target_component", int(190))
                    .with("type", int(0))
            };
            let request = |seq: i64, kind: f64| {
                Message::named("MISSION_REQUEST_INT", Wire::V2)
                    .unwrap()
                    .with("mission_type", int(kind as i64))
                    .with("target_system", int(254))
                    .with("target_component", int(190))
                    .with("seq", int(seq))
            };
            while !s.load(Ordering::SeqCst) {
                if last.elapsed() >= Duration::from_millis(200) {
                    last = Instant::now();
                    let base = if armed { 81 | 128 } else { 81 };
                    let _ = conn.send(
                        &Message::named("HEARTBEAT", Wire::V2)
                            .unwrap()
                            .with("type", int(2))
                            .with("autopilot", int(autopilot))
                            .with("base_mode", int(base))
                            .with("custom_mode", int(custom_mode))
                            .with("system_status", int(if armed { 4 } else { 3 }))
                            .with("mavlink_version", int(3)),
                    );
                    let _ = conn.send(
                        &Message::named("GLOBAL_POSITION_INT", Wire::V2)
                            .unwrap()
                            .with("lat", int(480_795_000))
                            .with("lon", int(116_385_000))
                            .with(
                                "alt",
                                int((HOME_AMSL_M * 1000.0) as i64 + if airborne { 25_000 } else { 0 }),
                            )
                            .with("relative_alt", int(if airborne { 25_000 } else { 0 }))
                            .with("hdg", int(9_000)),
                    );
                    let _ = conn.send(
                        &Message::named("HOME_POSITION", Wire::V2)
                            .unwrap()
                            .with("latitude", int(480_795_000))
                            .with("longitude", int(116_385_000))
                            .with("altitude", int((HOME_AMSL_M * 1000.0) as i64)),
                    );
                    let _ = conn.send(
                        &Message::named("GPS_RAW_INT", Wire::V2)
                            .unwrap()
                            .with("fix_type", int(3))
                            .with("lat", int(480_795_000))
                            .with("lon", int(116_385_000))
                            .with("alt", int((HOME_AMSL_M * 1000.0) as i64))
                            .with("satellites_visible", int(14)),
                    );
                    let _ = conn.send(
                        &Message::named("EXTENDED_SYS_STATE", Wire::V2)
                            .unwrap()
                            .with("landed_state", int(if airborne { 2 } else { 1 })),
                    );
                }
                let Ok(frames) = conn.recv(Duration::from_millis(20)) else {
                    break;
                };
                for r in frames {
                    let Ok(msg) = r.message else { continue };
                    let name = msg.name();
                    if name == "HEARTBEAT" {
                        continue;
                    }
                    let fields: Vec<(String, f64)> = msg
                        .def()
                        .fields
                        .iter()
                        .filter_map(|f| Some((f.name.to_string(), msg.get(f.name)?.as_f64()?)))
                        .collect();
                    let text = msg.get("param_id").and_then(Value::as_text).unwrap_or_default();
                    let seen = Seen {
                        name: name.to_string(),
                        fields,
                        text,
                    };
                    log.lock().unwrap().push(seen.clone());
                    if let Some(why) = seen.breaks_a_rule() {
                        rules.lock().unwrap().push(why);
                    }
                    match name {
                        "COMMAND_LONG" | "COMMAND_INT" => {
                            let command = seen.f("command") as i64;
                            match command {
                                400 => armed = seen.f("param1") == 1.0,
                                176 => {
                                    custom_mode = ((seen.f("param2") as i64) << 16) | ((seen.f("param3") as i64) << 24)
                                }
                                22 => {
                                    custom_mode = (4 << 16) | (2 << 24);
                                    airborne = true;
                                }
                                21 => custom_mode = (4 << 16) | (6 << 24),
                                20 => custom_mode = (4 << 16) | (5 << 24),
                                192 => custom_mode = (4 << 16) | (3 << 24),
                                241 if seen.f("param1") == 1.0 => {
                                    let _ = conn.send(
                                        &Message::named("STATUSTEXT", Wire::V2)
                                            .unwrap()
                                            .with("severity", int(6))
                                            .with("text", Value::Bytes("[cal] calibration started: 2 gyro".into())),
                                    );
                                }
                                _ => {}
                            }
                            if (command == 512 && seen.f("param1") == 148.0) || command == 520 {
                                let _ = conn.send(
                                    &Message::named("AUTOPILOT_VERSION", Wire::V2)
                                        .unwrap()
                                        .with("capabilities", int(1 | 2 | 8 | 32 | 128 | 256 | 512 | 8192))
                                        .with("flight_sw_version", int((1 << 24) | (16 << 16) | 255)),
                                );
                            }
                            // PX4 answers a command it does not know with UNSUPPORTED.
                            let motor = if autopilot == 3 { 209 } else { 310 };
                            let known = [
                                400, 176, 22, 21, 20, 192, 512, 520, 300, 179, 178, 195, 34, 189, 187, 203, 206, 211,
                                224, 1000, 3000, 511, 519, 2500, 2800, 245, 246, 252, motor, 241,
                            ];
                            let _ = conn.send(&ack(command, if known.contains(&command) { 0 } else { 3 }));
                        }
                        // PX4's shell: the banner, what is typed comes back, then the answer.
                        "SERIAL_CONTROL" => {
                            let count = seen.f("count") as usize;
                            let typed: Vec<u8> = match msg.get("data") {
                                Some(Value::Array(a)) => {
                                    a.iter().take(count).map(|v| v.as_i64().unwrap_or(0) as u8).collect()
                                }
                                _ => Vec::new(),
                            };
                            let line = String::from_utf8_lossy(&typed).trim().to_string();
                            if line.is_empty() || line == "\u{3}" {
                                continue;
                            }
                            let answer = match line.as_str() {
                                "ver sw" => "PX4 version: 1.16.0\r\n".to_string(),
                                other => format!("nsh: {other}: command not found\r\n"),
                            };
                            let text = format!("\r\nNuttShell (NSH)\r\nnsh> {line}\r\n{answer}nsh> ");
                            for part in text.as_bytes().chunks(70) {
                                let mut data = part.to_vec();
                                data.resize(70, 0);
                                let _ = conn.send(
                                    &Message::named("SERIAL_CONTROL", Wire::V2)
                                        .unwrap()
                                        .with("device", int(10))
                                        .with("flags", int(1))
                                        .with("count", int(part.len() as i64))
                                        .with("data", Value::Array(data.iter().map(|b| int(i64::from(*b))).collect())),
                                );
                            }
                        }
                        "PARAM_REQUEST_LIST" => {
                            let t = table.lock().unwrap().clone();
                            for (i, (n, ty, bits)) in t.iter().enumerate() {
                                let _ = conn.send(&param_value(n, *ty, *bits, i as i64, t.len() as i64));
                            }
                        }
                        "PARAM_REQUEST_READ" => {
                            let t = table.lock().unwrap().clone();
                            if let Some((i, (n, ty, bits))) = t.iter().enumerate().find(|(_, p)| p.0 == seen.text) {
                                let _ = conn.send(&param_value(n, *ty, *bits, i as i64, t.len() as i64));
                            }
                        }
                        "PARAM_SET" => {
                            // The four bytes as they travelled: a float read back would quiet a signalling NaN pattern.
                            let mut four = [0u8; 4];
                            for (d, s) in four.iter_mut().zip(r.frame.payload.iter()) {
                                *d = *s;
                            }
                            let bits = u32::from_le_bytes(four);
                            let mut t = table.lock().unwrap();
                            let count = t.len() as i64;
                            if let Some((i, p)) = t.iter_mut().enumerate().find(|(_, p)| p.0 == seen.text) {
                                // PX4 keeps its own type and takes the bytes as they came.
                                p.2 = bits;
                                let _ = conn.send(&param_value(&p.0, p.1, p.2, i as i64, count));
                            }
                        }
                        "MISSION_COUNT" => {
                            total = seen.f("count") as i64;
                            let _ = conn.send(&if total == 0 {
                                mission_ack(seen.f("mission_type"))
                            } else {
                                request(0, seen.f("mission_type"))
                            });
                        }
                        "MISSION_ITEM_INT" => {
                            let seq = seen.f("seq") as i64;
                            let _ = conn.send(&if seq + 1 < total {
                                request(seq + 1, seen.f("mission_type"))
                            } else {
                                mission_ack(seen.f("mission_type"))
                            });
                        }
                        "MISSION_CLEAR_ALL" => {
                            total = 0;
                            let _ = conn.send(&mission_ack(seen.f("mission_type")));
                        }
                        "MISSION_REQUEST_LIST" => {
                            let _ = conn.send(
                                &Message::named("MISSION_COUNT", Wire::V2)
                                    .unwrap()
                                    .with("target_system", int(254))
                                    .with("target_component", int(190))
                                    .with("count", int(0)),
                            );
                        }
                        _ => {}
                    }
                }
            }
        });
        Vehicle {
            stop,
            thread: Some(thread),
            seen,
            params,
            broken,
        }
    }

    /// What arrived since the last call, without the streams nobody asked about.
    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    fn param_bits(&self, name: &str) -> u32 {
        self.params
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.0 == name)
            .map_or(0, |p| p.2)
    }
}

impl Drop for Vehicle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if !std::thread::panicking() {
            let broken = self.broken.lock().unwrap();
            assert!(broken.is_empty(), "PX4 v1.18.0 refuses:\n{}", broken.join("\n"));
        }
    }
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

/// The key of each core started here, by its address.
static KEYS: std::sync::Mutex<Vec<(SocketAddr, String)>> = std::sync::Mutex::new(Vec::new());

fn remember_key(core: &corvus_core::Core, addr: SocketAddr) {
    let key = core.service::<corvus_core::ApiKey>().unwrap().secret().to_string();
    let mut keys = KEYS.lock().unwrap();
    keys.retain(|(a, _)| *a != addr);
    keys.push((addr, key));
}

/// One HTTP request: `(status, headers lowercased, body as JSON)`. The routes
/// under `/api` are the window's here, so they get its key; `/mcp` is the AI
/// client's, which has none.
fn http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: Option<&Json>,
) -> (u16, Vec<(String, String)>, Json) {
    let key = KEYS
        .lock()
        .unwrap()
        .iter()
        .find(|(a, _)| *a == addr)
        .map(|(_, k)| k.clone());
    let headers = match key {
        Some(k) if path.starts_with("/api/") => format!("X-Corvus-Key: {k}\r\n{headers}"),
        _ => headers.to_string(),
    };
    http_as_anyone(addr, method, path, &headers, body)
}

/// [`http`] of a program that has no key.
fn http_as_anyone(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: Option<&Json>,
) -> (u16, Vec<(String, String)>, Json) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let payload = body.map(Json::to_string).unwrap_or_default();
    let mut raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{headers}",
        addr.port()
    );
    if body.is_some() {
        raw.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    raw.push_str("\r\n");
    raw.push_str(&payload);
    s.write_all(raw.as_bytes()).unwrap();
    let mut all = Vec::new();
    let _ = s.read_to_end(&mut all);
    let split = all.windows(4).position(|w| w == b"\r\n\r\n").expect("a head");
    let head = String::from_utf8_lossy(&all[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string()))
        .collect();
    let body = serde_json::from_slice(&all[split + 4..]).unwrap_or(Json::Null);
    (status, headers, body)
}

/// The AI client: a session on `/mcp` with the bearer token.
struct Client {
    addr: SocketAddr,
    auth: String,
    next: i64,
}

impl Client {
    fn rpc(&mut self, method: &str, params: Json) -> (u16, Json) {
        self.next += 1;
        let msg = json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params});
        let (status, _, body) = http(self.addr, "POST", "/mcp", &self.auth, Some(&msg));
        (status, body)
    }

    /// `tools/call`: `(is an error, the tool's answer)`.
    fn call(&mut self, name: &str, args: Json) -> (bool, Json) {
        let (status, body) = self.rpc("tools/call", json!({"name": name, "arguments": args}));
        assert_eq!(status, 200, "{name}: {body}");
        let result = &body["result"];
        assert!(result.is_object(), "{name}: {body}");
        let text = result["content"][0]["text"].as_str().unwrap_or("");
        let value = serde_json::from_str(text).unwrap_or_else(|_| json!(text));
        (result["isError"] == true, value)
    }

    fn ok(&mut self, name: &str, args: Json) -> Json {
        let (is_error, value) = self.call(name, args.clone());
        assert!(!is_error, "{name} {args} was refused: {value}");
        value
    }

    fn refused(&mut self, name: &str, args: Json) -> String {
        let (is_error, value) = self.call(name, args.clone());
        assert!(is_error, "{name} {args} should have been refused: {value}");
        value.as_str().unwrap_or("").to_string()
    }
}

fn commands(seen: &[Seen]) -> Vec<&Seen> {
    seen.iter()
        .filter(|s| s.name == "COMMAND_LONG" || s.name == "COMMAND_INT")
        .collect()
}

fn command(seen: &[Seen], id: i64) -> Seen {
    commands(seen)
        .into_iter()
        .find(|s| s.f("command") as i64 == id)
        .unwrap_or_else(|| panic!("MAV_CMD {id} did not reach the vehicle: {:?}", commands(seen)))
        .clone()
}

#[test]
fn an_mcp_client_flies_a_px4_over_http() {
    let port = free_port();
    let dir = std::env::temp_dir().join(format!("corvus-mcp-px4-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        json!({"mavlink_connection": format!("udp:127.0.0.1:{port}"), "tlog_dir": dir.join("tlogs")}).to_string(),
    )
    .unwrap();
    let core = CoreBuilder::new(CoreOptions::in_dir(&dir))
        .module(VehicleModule::new())
        .module(corvus_core::PluginsModule::new())
        .module(corvus_core::McpModule::new())
        .module(corvus_core::SetupSchemasModule::new())
        .module(Http::new(HttpOptions {
            port: 0,
            ..HttpOptions::default()
        }))
        .build()
        .unwrap();
    core.start().unwrap();
    let addr = core.service::<HttpInfo>().unwrap().addr().unwrap();
    remember_key(&core, addr);
    core.service::<VehicleService>().unwrap().active().bridge.start();
    let vehicle = Vehicle::start(port);
    wait_for("the vehicle", Duration::from_secs(15), || {
        core.store().get("connected").is_some_and(|v| v == true)
    });

    // ---- the gate: off by default, then the token --------------------------
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    let (status, _, body) = http(addr, "POST", "/mcp", "", Some(&ping));
    assert_eq!(status, 403, "MCP is off until the operator switches it on: {body}");
    let (status, _, card) = http(addr, "GET", "/api/mcp", "", None);
    assert_eq!(status, 200);
    let token = card["token"].as_str().unwrap().to_string();
    assert!(token.len() >= 32, "a real token");
    let (status, _, body) = http(addr, "POST", "/api/mcp/settings", "", Some(&json!({"enabled": true})));
    assert_eq!(status, 200, "{body}");
    let (status, _, _) = http(addr, "POST", "/mcp", "", Some(&ping));
    assert_eq!(status, 401, "no token, no answer");
    let (status, _, _) = http(addr, "POST", "/mcp", "Authorization: Bearer wrong\r\n", Some(&ping));
    assert_eq!(status, 401);

    let auth = format!("Authorization: Bearer {token}\r\n");
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "test client", "version": "1"}}});
    let (status, headers, body) = http(addr, "POST", "/mcp", &auth, Some(&init));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["serverInfo"]["version"], corvus_core::version::version());
    let session = headers
        .iter()
        .find(|(k, _)| k == "mcp-session-id")
        .map(|(_, v)| v.clone())
        .expect("a session id");
    let mut ai = Client {
        addr,
        auth: format!("{auth}Mcp-Session-Id: {session}\r\n"),
        next: 1,
    };

    // ---- with the defaults an agent reads and changes nothing --------------
    let listed = |ai: &mut Client| -> Vec<String> {
        let (_, body) = ai.rpc("tools/list", json!({}));
        body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    };
    let mut names = listed(&mut ai);
    for later in ["wait_for", "draw_on_map"] {
        assert!(
            names.iter().any(|n| n == later),
            "reading and drawing need no switch: {later}"
        );
    }
    for closed in ["orbit", "set_geofence", "take_photo", "fly_pattern"] {
        assert!(
            !names.iter().any(|n| n == closed),
            "{closed} is off until it is allowed"
        );
    }
    names.retain(|n| !corvus_core::mcp::tools::is_extension(n));
    assert_eq!(
        names,
        [
            "get_vehicle_state",
            "list_vehicles",
            "get_capabilities",
            "list_flight_modes",
            "download_mission",
            "list_parameters",
            "get_parameters",
            "download_parameters"
        ]
    );
    let why = ai.refused("arm", json!({}));
    assert!(why.contains("not allowed"), "{why}");
    assert!(commands(&vehicle.take()).iter().all(|c| c.f("command") != 400.0));

    let state = ai.ok("get_vehicle_state", json!({}));
    assert_eq!(state["connected"], true, "{state}");
    assert_eq!(state["armed"], false);
    let caps = ai.ok("get_capabilities", json!({}));
    assert_eq!(
        (caps["stack"].as_str(), caps["velocity_mode"].as_str()),
        (Some("px4"), Some("OFFBOARD"))
    );
    assert_eq!(caps["takeoff_frame"], "amsl", "{caps}");
    let offered: Vec<String> = caps["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    assert!(
        offered.contains(&"DO_ORBIT".to_string()) && !offered.contains(&"DO_SET_SERVO".to_string()),
        "{offered:?}"
    );
    let modes = ai.ok("list_flight_modes", json!({}));
    let modes: Vec<&str> = modes.as_array().unwrap().iter().filter_map(Json::as_str).collect();
    assert!(modes.contains(&"POSCTL") && modes.contains(&"OFFBOARD"), "{modes:?}");
    let fleet = ai.ok("list_vehicles", json!({}));
    assert_eq!(fleet["vehicles"][0]["id"], "main:1");

    // ---- parameters: read, type exact --------------------------------------
    let (is_error, hint) = ai.call("list_parameters", json!({}));
    if is_error {
        assert!(hint.as_str().unwrap().contains("download_parameters"), "{hint}");
        ai.ok("download_parameters", json!({}));
    }
    wait_for("the parameters", Duration::from_secs(15), || {
        !ai.call("list_parameters", json!({})).0
    });
    let all = ai.ok("list_parameters", json!({}));
    assert_eq!(all["count"], 4, "{all}");
    let got = ai.ok(
        "get_parameters",
        json!({"names": ["COM_RC_IN_MODE", "SYS_AUTOSTART", "MPC_XY_VEL_MAX", "NOPE"]}),
    );
    let value = |name: &str| {
        got["params"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .cloned()
            .unwrap()
    };
    assert_eq!(
        value("SYS_AUTOSTART")["value"].as_f64(),
        Some(4001.0),
        "an INT32 is read from its bytes: {got}"
    );
    assert_eq!(value("COM_RC_IN_MODE")["value"].as_f64(), Some(1.0));
    assert_eq!(value("MPC_XY_VEL_MAX")["value"].as_f64(), Some(12.0));
    assert_eq!(got["missing"], json!(["NOPE"]));
    let mpc = ai.ok("list_parameters", json!({"prefix": "mpc_"}));
    assert_eq!(mpc["count"], 1);

    // ---- everything that changes the vehicle, allowed without a question ---
    let all_on = json!({
        "permissions": {"params_write": true, "mission": true, "arm": true, "flight": true, "goto": true,
                        "control": true, "command": true, "plugins": true},
        "confirm": {"params_write": false, "mission": false, "arm": false, "flight": false, "control": false,
                    "command": false},
    });
    let (status, _, body) = http(addr, "POST", "/api/mcp/settings", "", Some(&all_on));
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        listed(&mut ai).len(),
        corvus_core::mcp::tools::builtin()
            .iter()
            .filter(
                |t| corvus_core::mcp::settings::permission(t.permission).is_some_and(|p| p.default_on)
                    || !corvus_core::mcp::settings::EXTENSIONS.contains(&t.permission)
            )
            .count(),
        "every built in tool the switches above open is listed"
    );

    // ---- parameters: write --------------------------------------------------
    vehicle.take();
    ai.ok("set_parameter", json!({"name": "COM_RC_IN_MODE", "value": 4}));
    assert_eq!(
        vehicle.param_bits("COM_RC_IN_MODE"),
        4,
        "the INT32 went out as its bytes, not as 4.0"
    );
    let set = vehicle
        .take()
        .into_iter()
        .find(|s| s.name == "PARAM_SET")
        .expect("a PARAM_SET");
    assert_eq!(set.f("param_type"), 6.0, "written with the type PX4 reported");
    ai.ok("set_parameter", json!({"name": "MPC_XY_VEL_MAX", "value": 8.5}));
    assert_eq!(vehicle.param_bits("MPC_XY_VEL_MAX"), 8.5f32.to_bits());
    let back = ai.ok("get_parameters", json!({"names": ["COM_RC_IN_MODE", "MPC_XY_VEL_MAX"]}));
    assert_eq!(back["params"][0]["value"].as_f64(), Some(4.0), "{back}");
    assert_eq!(back["params"][1]["value"].as_f64(), Some(8.5));
    // A negative INT32 is a NaN pattern in the float field: its bytes survive, and a pattern a float
    // cannot carry unchanged (a signalling NaN) is refused instead of written wrong.
    ai.ok("set_parameter", json!({"name": "NAV_DLL_ACT", "value": -1}));
    assert_eq!(
        vehicle.param_bits("NAV_DLL_ACT") as i32,
        -1,
        "INT32 -1 went out byte exact"
    );
    for v in [-5_000_000, 2_140_000_000] {
        let why = ai.refused("set_parameter", json!({"name": "NAV_DLL_ACT", "value": v}));
        assert!(why.contains("cannot be sent exactly"), "{why}");
        assert_eq!(
            vehicle.param_bits("NAV_DLL_ACT") as i32,
            -1,
            "and the value on the vehicle stays"
        );
    }
    let why = ai.refused("set_parameter", json!({"name": "ARMING_CHECK", "value": 0}));
    assert!(why.contains("not a parameter the connected firmware reported"), "{why}");
    let (is_error, why) = ai.call("set_parameter", json!({"name": "COM_RC_IN_MODE", "value": 1.5}));
    assert!(is_error, "a fraction is no INT32: {why}");
    assert_eq!(vehicle.param_bits("COM_RC_IN_MODE"), 4, "and nothing was written");
    assert!(vehicle
        .take()
        .iter()
        .all(|s| s.name != "PARAM_SET" || s.text != "ARMING_CHECK"));

    // ---- flight commands ------------------------------------------------------
    ai.ok("set_flight_mode", json!({"mode": "POSCTL"}));
    let mode = command(&vehicle.take(), 176);
    assert_eq!(
        (mode.f("param1") as i64 & 1, mode.f("param2"), mode.f("param3")),
        (1, 3.0, 0.0),
        "POSCTL is main mode 3, custom mode flag set"
    );
    let why = ai.refused("set_flight_mode", json!({"mode": "GUIDED"}));
    assert!(!why.is_empty(), "an ArduPilot mode is refused on PX4");
    assert!(
        commands(&vehicle.take()).iter().all(|c| c.f("command") != 176.0),
        "and never sent"
    );

    ai.ok("arm", json!({}));
    assert_eq!(command(&vehicle.take(), 400).f("param1"), 1.0);
    wait_for("armed", Duration::from_secs(5), || {
        ai.ok("get_vehicle_state", json!({}))["armed"] == true
    });
    ai.ok("disarm", json!({}));
    assert_eq!(command(&vehicle.take(), 400).f("param1"), 0.0);
    wait_for("disarmed", Duration::from_secs(5), || {
        ai.ok("get_vehicle_state", json!({}))["armed"] == false
    });

    // On the ground one point is a mission of a takeoff and a waypoint, started: PX4 arms on MISSION_START.
    ai.ok("fly_to", json!({"points": [{"lat": 48.081, "lon": 11.641, "alt": 30}]}));
    let seen = vehicle.take();
    let sent: Vec<f64> = seen
        .iter()
        .filter(|s| s.name == "MISSION_ITEM_INT")
        .map(|s| s.f("command"))
        .collect();
    assert_eq!(sent, [22.0, 16.0], "from the ground: take off, then the point");
    let start = command(&seen, 300);
    assert_eq!((start.f("param1"), start.f("param2")), (0.0, 1.0));

    ai.ok("takeoff", json!({"altitude": 25}));
    let seen = vehicle.take();
    let order: Vec<i64> = commands(&seen)
        .iter()
        .map(|c| c.f("command") as i64)
        .filter(|c| [22, 400].contains(c))
        .collect();
    assert_eq!(order, [22, 400], "PX4: the takeoff command, then arm");
    let takeoff = command(&seen, 22);
    assert!(
        (takeoff.f("param7") - (HOME_AMSL_M + 25.0)).abs() < 0.5,
        "param7 is AMSL on PX4: {}",
        takeoff.f("param7")
    );

    ai.ok("hold", json!({}));
    let hold = command(&vehicle.take(), 176);
    assert_eq!((hold.f("param2"), hold.f("param3")), (4.0, 3.0), "AUTO LOITER");
    ai.ok("land", json!({}));
    let seen = vehicle.take();
    assert!(
        commands(&seen)
            .iter()
            .any(|c| c.f("command") == 21.0 || (c.f("command") == 176.0 && c.f("param3") == 6.0)),
        "{:?}",
        commands(&seen)
    );
    ai.ok("return_to_launch", json!({}));
    let seen = vehicle.take();
    assert!(
        commands(&seen)
            .iter()
            .any(|c| c.f("command") == 20.0 || (c.f("command") == 176.0 && c.f("param3") == 5.0)),
        "{:?}",
        commands(&seen)
    );

    ai.ok("set_home", json!({"lat": 48.08, "lon": 11.64}));
    let home = command(&vehicle.take(), 179);
    assert_eq!(home.f("param1"), 0.0, "the given position, not the current one");
    let (lat, lon) = if home.name == "COMMAND_INT" {
        (home.f("x") / 1e7, home.f("y") / 1e7)
    } else {
        (home.f("param5"), home.f("param6"))
    };
    assert!((lat - 48.08).abs() < 1e-5 && (lon - 11.64).abs() < 1e-5, "{home:?}");

    wait_for("airborne", Duration::from_secs(5), || {
        ai.ok("get_vehicle_state", json!({}))["altitude_agl"]
            .as_f64()
            .unwrap_or(0.0)
            > 20.0
    });
    ai.ok("fly_to", json!({"points": [{"lat": 48.081, "lon": 11.641, "alt": 30}]}));
    let go = command(&vehicle.take(), 192);
    assert_eq!(go.name, "COMMAND_INT", "a position travels as integers");
    assert!(
        (go.f("x") / 1e7 - 48.081).abs() < 1e-6 && (go.f("y") / 1e7 - 11.641).abs() < 1e-6,
        "{go:?}"
    );
    let amsl = if go.f("frame") == 0.0 || go.f("frame") == 5.0 {
        go.f("z")
    } else {
        go.f("z") + HOME_AMSL_M
    };
    assert!(
        (amsl - (HOME_AMSL_M + 30.0)).abs() < 0.5,
        "30 m above home, whatever the frame: {go:?}"
    );

    // ---- send_command: the list of the capabilities and nothing else --------
    ai.ok(
        "send_command",
        json!({"command": "DO_CHANGE_SPEED", "params": [1, 7.5, -1]}),
    );
    let speed = command(&vehicle.take(), 178);
    assert_eq!(
        (speed.f("param1"), speed.f("param2"), speed.f("param3")),
        (1.0, 7.5, -1.0)
    );
    ai.ok(
        "send_command",
        json!({"command": "MAV_CMD_DO_ORBIT", "params": [20, 2], "lat": 48.08, "lon": 11.64, "alt": 40}),
    );
    for name in ["DO_AUX_FUNCTION", "MAV_CMD_DO_AUX_FUNCTION", "do_aux_function", "218"] {
        let why = ai.refused("send_command", json!({"command": name, "params": [153, 2]}));
        assert!(why.contains("not available here"), "{name}: {why}");
    }
    let orbit = command(&vehicle.take(), 34);
    assert_eq!((orbit.f("param1"), orbit.f("param2")), (20.0, 2.0), "{orbit:?}");
    for forbidden in [
        "COMPONENT_ARM_DISARM",
        "NAV_TAKEOFF",
        "DO_SET_MODE",
        "DO_FLIGHTTERMINATION",
        "PREFLIGHT_CALIBRATION",
        "PREFLIGHT_REBOOT_SHUTDOWN",
        "DO_MOTOR_TEST",
        "ACTUATOR_TEST",
        "DO_SET_SERVO",
        "DO_SET_PARAMETER",
        "PREFLIGHT_STORAGE",
    ] {
        let why = ai.refused("send_command", json!({"command": forbidden, "params": [1]}));
        assert!(!why.is_empty());
    }
    let why = ai.refused("send_command", json!({"command": 400, "params": [1, 21196]}));
    assert!(!why.is_empty(), "a number gets no further than a name");
    ai.refused("send_command", json!({"command": "NOT_A_COMMAND"}));
    assert!(
        commands(&vehicle.take()).is_empty(),
        "none of the refused commands reached the vehicle"
    );

    // ---- missions ---------------------------------------------------------------
    let plan = json!({"name": "Circuit", "speed": 5, "items": [
        {"type": "takeoff", "lat": 48.0795, "lon": 11.6385, "alt": 20},
        {"type": "waypoint", "lat": 48.081, "lon": 11.641, "alt": 30},
        {"type": "land", "lat": 48.0795, "lon": 11.6385}
    ]});
    let up = ai.ok("upload_mission", json!({"plan": plan}));
    let seen = vehicle.take();
    let items: Vec<&Seen> = seen.iter().filter(|s| s.name == "MISSION_ITEM_INT").collect();
    assert_eq!(up["items"].as_u64(), Some(items.len() as u64), "{up}");
    let sent: Vec<f64> = items.iter().map(|s| s.f("command")).collect();
    assert_eq!(
        sent,
        [178.0, 22.0, 16.0, 21.0],
        "PX4: no home item in front; the plan speed, then the route"
    );
    assert!(
        commands(&seen).iter().all(|c| c.f("command") != 300.0),
        "start false does not start"
    );
    ai.ok("start_mission", json!({"items": items.len()}));
    let start = command(&vehicle.take(), 300);
    assert_eq!(
        (start.f("param1"), start.f("param2")),
        (0.0, (items.len() - 1) as f64),
        "first and last item"
    );
    ai.ok("download_mission", json!({}));
    ai.ok("clear_mission", json!({}));
    assert!(vehicle
        .take()
        .iter()
        .any(|s| s.name == "MISSION_CLEAR_ALL" || (s.name == "MISSION_COUNT" && s.f("count") == 0.0)));

    // ---- direct control -------------------------------------------------------------
    // PX4 enters OFFBOARD only while setpoints already stream, so the stream leads and the mode follows.
    ai.ok(
        "set_velocity",
        json!({"vx": 1.5, "vy": 0, "vz": -0.5, "duration_s": 1.5}),
    );
    wait_for("the velocity stream", Duration::from_secs(3), || {
        vehicle
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.name == "SET_POSITION_TARGET_LOCAL_NED")
            .count()
            >= 3
    });
    ai.ok("set_flight_mode", json!({"mode": "OFFBOARD"}));
    wait_for("hold after the stream", Duration::from_secs(5), || {
        commands(&vehicle.seen.lock().unwrap())
            .iter()
            .any(|c| c.f("command") == 176.0 && c.f("param2") == 4.0 && c.f("param3") == 3.0)
    });
    let seen = vehicle.take();
    let offboard = commands(&seen)
        .into_iter()
        .find(|c| c.f("command") == 176.0)
        .unwrap()
        .clone();
    assert_eq!(offboard.f("param2"), 6.0, "OFFBOARD is main mode 6");
    let first_setpoint = seen
        .iter()
        .position(|s| s.name == "SET_POSITION_TARGET_LOCAL_NED")
        .unwrap();
    let mode_at = seen
        .iter()
        .position(|s| s.name == "COMMAND_LONG" && s.f("command") == 176.0)
        .unwrap();
    assert!(
        first_setpoint < mode_at,
        "PX4 refuses OFFBOARD without a setpoint stream, so the setpoints lead"
    );
    let sp = &seen[first_setpoint];
    assert_eq!((sp.f("vx"), sp.f("vz"), sp.f("coordinate_frame")), (1.5, -0.5, 1.0));
    assert_eq!(sp.f("type_mask") as i64 & 0b111_000, 0, "velocity is not masked out");

    // Sent while the hold that ended the velocity stream is still being confirmed, which takes
    // this PX4 1.16 half a second: the sticks are still fed for all of their own, shorter time.
    ai.ok(
        "manual_control",
        json!({"x": 0.5, "y": 0, "z": 0.5, "r": 0, "duration_s": 0.4}),
    );
    wait_for("the stick stream", Duration::from_secs(3), || {
        vehicle
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.name == "MANUAL_CONTROL")
            .count()
            >= 2
    });
    let stick = vehicle
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.name == "MANUAL_CONTROL")
        .cloned()
        .unwrap();
    assert_eq!((stick.f("x"), stick.f("z")), (500.0, 500.0));
    let stopped = ai.ok("stop_control", json!({}));
    assert_eq!(stopped["ok"], true);
    let why = ai.refused("set_velocity", json!({"vx": 1, "duration_s": 60}));
    assert!(why.contains("duration_s"), "{why}");
    vehicle.take();

    // ---- one vehicle unless the operator opens the fleet ---------------------------------
    let why = ai.refused("arm", json!({"vehicle": "main:1"}));
    assert!(why.contains("Leave vehicle out"), "{why}");

    // ---- a confirmation: asked in a window, answered by the operator ---------------------
    let svc = core.service::<McpService>().unwrap();
    let events: Arc<Mutex<Vec<Json>>> = Arc::default();
    let sink = Arc::clone(&events);
    svc.add_listener(Arc::new(move |e: &Json| sink.lock().unwrap().push(e.clone())));
    http(
        addr,
        "POST",
        "/api/mcp/settings",
        "",
        Some(&json!({"confirm": {"arm": true}})),
    );
    let why = ai.refused("arm", json!({}));
    assert!(why.contains("no Corvus window is open"), "{why}");
    let tools = json!([{"plugin": "schwalby", "plugin_name": "Schwalby", "name": "press_button", "title": "Press a button",
        "description": "Presses one of the operator's buttons.",
        "input_schema": {"type": "object", "properties": {"label": {"type": "string"}}, "required": ["label"]}}]);
    let (status, _, body) = http(
        addr,
        "POST",
        "/api/mcp/window",
        "",
        Some(&json!({"id": "w1", "tools": tools})),
    );
    assert_eq!((status, &body["tools"]), (200, &json!(1)), "{body}");
    for (allow, armed) in [(false, false), (true, true)] {
        events.lock().unwrap().clear();
        let ev = Arc::clone(&events);
        let operator = std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                let id = ev
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|e| e["type"] == "confirm")
                    .map(|e| e["id"].clone());
                if let Some(id) = id {
                    return http(
                        addr,
                        "POST",
                        "/api/mcp/confirm",
                        "",
                        Some(&json!({"id": id, "allow": allow})),
                    )
                    .0;
                }
                assert!(Instant::now() < end, "no question reached the window");
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let (is_error, answer) = ai.call("arm", json!({}));
        assert_eq!(operator.join().unwrap(), 200);
        assert_eq!(is_error, !allow, "{answer}");
        assert_eq!(commands(&vehicle.take()).iter().any(|c| c.f("command") == 400.0), armed);
    }
    http(
        addr,
        "POST",
        "/api/mcp/settings",
        "",
        Some(&json!({"confirm": {"arm": false}})),
    );
    ai.ok("disarm", json!({}));

    // ---- a plugin tool: out to the window, back to the client -------------------------------
    let names = listed(&mut ai);
    assert!(names.contains(&"schwalby_press_button".to_string()), "{names:?}");
    for (ok, result) in [(true, json!({"pressed": "Lights"})), (false, json!(null))] {
        events.lock().unwrap().clear();
        let ev = Arc::clone(&events);
        let window = std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                let call = ev.lock().unwrap().iter().find(|e| e["type"] == "call").cloned();
                if let Some(call) = call {
                    let body =
                        json!({"id": call["id"], "ok": ok, "result": result, "error": "No button has that label."});
                    http(addr, "POST", "/api/mcp/result", "", Some(&body));
                    return call;
                }
                assert!(Instant::now() < end, "no call reached the window");
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let (is_error, answer) = ai.call("schwalby_press_button", json!({"label": "Lights"}));
        let call = window.join().unwrap();
        assert_eq!(
            (call["window"].as_str(), call["plugin"].as_str(), call["tool"].as_str()),
            (Some("w1"), Some("schwalby"), Some("press_button"))
        );
        assert_eq!(call["args"], json!({"label": "Lights"}));
        assert_eq!(is_error, !ok);
        if ok {
            assert_eq!(answer, json!({"pressed": "Lights"}));
        } else {
            assert_eq!(answer, json!("No button has that label."));
        }
    }
    http(
        addr,
        "POST",
        "/api/mcp/settings",
        "",
        Some(&json!({"plugins": {"schwalby": false}})),
    );
    assert!(
        !listed(&mut ai).contains(&"schwalby_press_button".to_string()),
        "the plugin's own switch hides its tools"
    );
    let why = ai.refused("schwalby_press_button", json!({"label": "Lights"}));
    assert!(why.contains("not allowed"), "{why}");

    // ---- Stop takes every permission that changes anything away ------------------------------
    vehicle.take();
    let (status, _, _) = http(addr, "POST", "/api/mcp/stop", "", Some(&json!({})));
    assert_eq!(status, 200);
    let mut left = listed(&mut ai);
    left.retain(|n| !corvus_core::mcp::tools::is_extension(n));
    assert_eq!(left.len(), 8);
    ai.refused("arm", json!({}));
    ai.refused("send_command", json!({"command": "DO_CHANGE_SPEED", "params": [1, 5]}));
    assert!(commands(&vehicle.take())
        .iter()
        .all(|c| ![400.0, 178.0].contains(&c.f("command"))));

    let began = Instant::now();
    core.stop();
    assert!(
        began.elapsed() < Duration::from_secs(8),
        "stop joined everything: {:?}",
        began.elapsed()
    );
    drop(vehicle);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A core with the map drawings, a scripted PX4 on it, and the AI Chat's way in.
struct Station {
    core: corvus_core::Core,
    addr: SocketAddr,
    vehicle: Vehicle,
    dir: std::path::PathBuf,
}

impl Station {
    fn start(tag: &str) -> Station {
        Station::with(tag, 12)
    }

    fn with(tag: &str, autopilot: i64) -> Station {
        let port = free_port();
        let dir = std::env::temp_dir().join(format!("corvus-mcp-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            json!({"mavlink_connection": format!("udp:127.0.0.1:{port}"), "tlog_dir": dir.join("tlogs"),
                   "log_download_dir": dir.join("flightlogs")})
            .to_string(),
        )
        .unwrap();
        let core = CoreBuilder::new(CoreOptions::in_dir(&dir))
            .module(VehicleModule::new())
            .module(corvus_core::LogsModule::new())
            .module(corvus_core::PluginsModule::new())
            .module(corvus_core::McpModule::new())
            .module(corvus_core::DrawingsModule::new())
            .module(corvus_core::PlannerModule::new())
            .module(corvus_core::SetupSchemasModule::new())
            .module(Http::new(HttpOptions {
                port: 0,
                ..HttpOptions::default()
            }))
            .build()
            .unwrap();
        core.start().unwrap();
        let addr = core.service::<HttpInfo>().unwrap().addr().unwrap();
        remember_key(&core, addr);
        core.service::<VehicleService>().unwrap().active().bridge.start();
        let vehicle = Vehicle::with(port, autopilot);
        wait_for("the vehicle", Duration::from_secs(15), || {
            core.store().get("connected").is_some_and(|v| v == true)
        });
        wait_for("the position", Duration::from_secs(5), || {
            core.store().get("position").is_some_and(|v| v[1] != 0.0)
        });
        Station {
            core,
            addr,
            vehicle,
            dir,
        }
    }

    /// Signs in with `token`, as AI Chat does.
    fn sign_in(&self, token: &str) -> Client {
        let auth = format!("Authorization: Bearer {token}\r\n");
        let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "Corvus AI Chat"}}});
        let (status, headers, body) = http(self.addr, "POST", "/mcp", &auth, Some(&init));
        assert_eq!(status, 200, "{body}");
        let session = headers.iter().find(|(k, _)| k == "mcp-session-id").unwrap().1.clone();
        Client {
            addr: self.addr,
            auth: format!("{auth}Mcp-Session-Id: {session}\r\n"),
            next: 1,
        }
    }

    fn chat_token(&self) -> String {
        let (_, _, card) = http(self.addr, "GET", "/api/mcp", "", None);
        card["assistant"]["token"].as_str().unwrap().to_string()
    }

    fn set(&self, patch: Json) {
        let (status, _, body) = http(self.addr, "POST", "/api/mcp/settings", "", Some(&patch));
        assert_eq!(status, 200, "{body}");
    }
}

impl Drop for Station {
    fn drop(&mut self) {
        self.core.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn all_allowed() -> Json {
    let ids = [
        "params_write",
        "mission",
        "arm",
        "flight",
        "goto",
        "control",
        "command",
        "geofence",
        "camera",
    ];
    let on: serde_json::Map<String, Json> = ids.iter().map(|i| (i.to_string(), json!(true))).collect();
    let quiet: serde_json::Map<String, Json> = ids.iter().map(|i| (i.to_string(), json!(false))).collect();
    json!({"permissions": on, "confirm": quiet})
}

#[test]
fn the_chat_signs_in_by_itself_and_is_asked_for_what_is_not_allowed() {
    let st = Station::start("chat");
    let mut chat = st.sign_in(&st.chat_token());
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    let (status, _, _) = http(st.addr, "POST", "/mcp", "Authorization: Bearer nope\r\n", Some(&ping));
    assert_eq!(status, 403, "the server for other programs stays off");
    assert_eq!(chat.ok("get_vehicle_state", json!({}))["connected"], true);
    let (_, body) = chat.rpc("tools/list", json!({}));
    let offered = body["result"]["tools"].as_array().unwrap().len();
    assert_eq!(
        offered,
        corvus_core::mcp::tools::builtin().len(),
        "everything is offered, what is off is asked for"
    );

    // With no window to ask in, nothing goes out.
    let why = chat.refused("arm", json!({}));
    assert!(why.contains("no Corvus window is open"), "{why}");
    assert!(commands(&st.vehicle.take()).iter().all(|c| c.f("command") != 400.0));

    // With one, the operator's answer decides.
    let svc = st.core.service::<McpService>().unwrap();
    for (allow, reached) in [(false, 0), (true, 1)] {
        svc.window_heartbeat(&json!("w1"), &json!([])).unwrap();
        st.vehicle.take();
        let mut c = Client {
            addr: st.addr,
            auth: chat.auth.clone(),
            next: 50,
        };
        let t = std::thread::spawn(move || c.call("arm", json!({})));
        wait_for("the question", Duration::from_secs(5), || {
            !svc.status()["pending"].as_array().unwrap().is_empty()
        });
        let q = svc.status()["pending"][0].clone();
        assert_eq!(
            (q["client"].as_str(), q["summary"].as_str()),
            (Some("Corvus AI Chat"), Some("arm"))
        );
        svc.answer(&q["id"], &json!(allow));
        let (is_error, _) = t.join().unwrap();
        assert_eq!(is_error, !allow);
        let arms = commands(&st.vehicle.take())
            .iter()
            .filter(|c| c.f("command") == 400.0)
            .count();
        assert_eq!(arms, reached);
    }

    // The sessions of the two sides are not interchangeable.
    st.set(json!({"enabled": true}));
    let (_, _, card) = http(st.addr, "GET", "/api/mcp", "", None);
    let session = chat.auth.split("Mcp-Session-Id: ").nth(1).unwrap();
    let mixed = format!(
        "Authorization: Bearer {}\r\nMcp-Session-Id: {session}",
        card["token"].as_str().unwrap()
    );
    let (status, _, _) = http(st.addr, "POST", "/mcp", &mixed, Some(&ping));
    assert_eq!(status, 404, "another program cannot borrow the chat's session");
    let mut other = st.sign_in(card["token"].as_str().unwrap());
    let why = other.refused("arm", json!({}));
    assert!(why.contains("not allowed"), "asking is the chat's alone: {why}");
    st.set(json!({"enabled": false}));
    assert_eq!(chat.ok("get_vehicle_state", json!({}))["connected"], true);

    // Stop takes the asking away, and switching the chat off shuts it out.
    let (status, _, _) = http(st.addr, "POST", "/api/mcp/stop", "", Some(&json!({})));
    assert_eq!(status, 200);
    let why = chat.refused("arm", json!({}));
    assert!(why.contains("not allowed"), "{why}");
    assert_eq!(
        chat.ok("get_vehicle_state", json!({}))["connected"],
        true,
        "reading stays"
    );
    st.set(json!({"assistant": false}));
    let (status, _, _) = http(st.addr, "POST", "/mcp", &chat.auth, Some(&ping));
    assert_eq!(status, 403);
}

#[test]
fn an_agent_that_sends_requests_does_not_get_past_the_switches() {
    let st = Station::start("agent");
    st.vehicle.take();
    for (method, path, body) in [
        ("GET", "/api/mcp", None),
        (
            "POST",
            "/api/mcp/settings",
            Some(json!({"enabled": true, "permissions": {"arm": true}})),
        ),
        ("POST", "/api/mcp/token", Some(json!({}))),
        ("POST", "/api/mcp/confirm", Some(json!({"id": "x", "allow": true}))),
        ("POST", "/api/mcp/window", Some(json!({"id": "w", "tools": []}))),
        ("POST", "/api/mavlink/arm", Some(json!({"arm": true}))),
        ("POST", "/api/mavlink/takeoff", Some(json!({"altitude": 10}))),
    ] {
        let (status, _, answer) = http_as_anyone(st.addr, method, path, "", body.as_ref());
        assert_eq!(status, 401, "{path}: {answer}");
        assert!(
            answer.get("token").is_none() && answer.get("assistant").is_none(),
            "{answer}"
        );
    }
    let (_, _, card) = http(st.addr, "GET", "/api/mcp", "", None);
    assert_eq!(card["settings"]["enabled"], false);
    assert_eq!(card["settings"]["permissions"]["arm"], false);
    std::thread::sleep(Duration::from_millis(300));
    let seen = st.vehicle.take();
    assert!(commands(&seen).iter().all(|c| c.f("command") != 400.0), "nothing armed");
}

#[test]
fn closing_does_not_wait_for_an_unanswered_question() {
    let st = Station::start("closing");
    let chat = st.sign_in(&st.chat_token());
    let svc = st.core.service::<McpService>().unwrap();
    svc.window_heartbeat(&json!("w1"), &json!([])).unwrap();
    let mut c = Client {
        addr: st.addr,
        auth: chat.auth.clone(),
        next: 9,
    };
    let t = std::thread::spawn(move || {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.call("arm", json!({}))));
    });
    wait_for("the question", Duration::from_secs(5), || {
        !svc.status()["pending"].as_array().unwrap().is_empty()
    });
    let started = Instant::now();
    st.core.stop();
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    let _ = t.join();
}

#[test]
fn a_question_goes_with_the_chat_that_asked_it() {
    let st = Station::start("gone");
    let chat = st.sign_in(&st.chat_token());
    let svc = st.core.service::<McpService>().unwrap();
    svc.window_heartbeat(&json!("w1"), &json!([])).unwrap();
    let mut c = Client {
        addr: st.addr,
        auth: chat.auth.clone(),
        next: 9,
    };
    let t = std::thread::spawn(move || c.call("arm", json!({})));
    wait_for("the question", Duration::from_secs(5), || {
        !svc.status()["pending"].as_array().unwrap().is_empty()
    });
    let id = svc.status()["pending"][0]["id"].clone();
    // Stop in the chat ends the session while the dialog is still open.
    let (status, _, _) = http(st.addr, "DELETE", "/mcp", &chat.auth, None);
    assert_eq!(status, 200);
    assert!(!svc.answer(&id, &json!(true)), "Allow comes too late");
    let (is_error, why) = t.join().unwrap();
    assert!(is_error, "{why}");
    assert!(commands(&st.vehicle.take()).iter().all(|c| c.f("command") != 400.0));
}

#[test]
fn the_chat_draws_measures_and_shows() {
    let st = Station::start("draw");
    let mut ai = st.sign_in(&st.chat_token());
    let ids = ai.ok(
        "draw_on_map",
        json!({"shapes": [
            {"kind": "arrow", "id": "way", "points": [{"from": "vehicle"}, {"from": "vehicle", "forward_m": 200}], "color": "red"},
            {"kind": "circle", "from": "home", "radius_m": 50, "text": "Keep out"},
            {"kind": "marker", "lat": 48.08, "lon": 11.64, "icon": "flag"}
        ]}),
    );
    assert_eq!(ids["ids"].as_array().unwrap().len(), 3);
    let drawn = ai.ok("list_drawings", json!({}));
    let way = &drawn["shapes"][0];
    assert_eq!(way["color"], "#FF5A52");
    let (a, b) = (&way["points"][0], &way["points"][1]);
    assert!((a["lat"].as_f64().unwrap() - 48.0795).abs() < 1e-6);
    assert!(
        b["lon"].as_f64().unwrap() > 11.640 && (b["lat"].as_f64().unwrap() - 48.0795).abs() < 1e-4,
        "the nose points east: {b}"
    );
    let m = ai.ok(
        "measure",
        json!({"points": [{"from": "vehicle"}, {"from": "vehicle", "north_m": 100}]}),
    );
    assert!((m["total_m"].as_f64().unwrap() - 100.0).abs() < 0.5, "{m}");
    let p = ai.ok(
        "resolve_place",
        json!({"place": {"from": "home", "bearing_deg": 90, "distance_m": 500}}),
    );
    assert!(
        (p["from_vehicle"]["distance_m"].as_f64().unwrap() - 500.0).abs() < 1.0,
        "{p}"
    );
    ai.ok("show_on_map", json!({"ids": ["way"]}));
    ai.refused("show_on_map", json!({"ids": ["nope"]}));
    ai.ok(
        "show_on_map",
        json!({"points": [{"lat": -33.86, "lon": 151.21}], "zoom": 11, "open": true}),
    );
    ai.refused("show_on_map", json!({"points": [{"lat": 1, "lon": 1}], "zoom": 99}));
    let why = ai.refused("open_page", json!({"page": "settings"}));
    assert!(why.contains("No Corvus window"), "{why}");
    ai.refused(
        "draw_on_map",
        json!({"shapes": [{"kind": "line", "points": [{"from": "moon"}]}]}),
    );
    assert_eq!(ai.ok("remove_drawings", json!({"ids": ["way"]}))["removed"], 1);
    assert_eq!(ai.ok("remove_drawings", json!({"all": true}))["removed"], 2);
    let said: Arc<Mutex<Vec<Json>>> = Arc::default();
    let sink = said.clone();
    st.core
        .service::<McpService>()
        .unwrap()
        .add_listener(Arc::new(move |e: &Json| sink.lock().unwrap().push(e.clone())));
    ai.ok("notify_operator", json!({"text": "Look left", "level": "warning"}));
    assert!(said
        .lock()
        .unwrap()
        .contains(&json!({"type": "say", "text": "Look left", "level": "warning"})));
    let seen = st.vehicle.take();
    assert!(
        commands(&seen)
            .iter()
            .all(|c| ![192.0, 16.0, 300.0].contains(&c.f("command")))
            && seen.iter().all(|s| s.name != "MISSION_ITEM_INT"),
        "a drawing never reaches the vehicle"
    );
}

#[test]
fn the_chat_steers_relative_to_the_vehicle() {
    let st = Station::start("steer");
    st.set(all_allowed());
    let mut ai = st.sign_in(&st.chat_token());
    let why = ai.refused("move_by", json!({"north_m": 10}));
    assert!(why.contains("not flying"), "{why}");
    ai.refused("orbit", json!({"center": {"from": "vehicle"}, "radius_m": 20}));
    let seen = st.vehicle.take();
    assert!(
        commands(&seen)
            .iter()
            .all(|c| ![34.0, 192.0, 400.0].contains(&c.f("command"))),
        "a move on the ground starts nothing"
    );
    ai.ok("takeoff", json!({"altitude": 25}));
    let up = ai.ok("wait_for", json!({"until": "airborne", "timeout_s": 10}));
    assert_eq!(up["reached"], true, "{up}");
    let late = ai.ok("wait_for", json!({"until": "altitude", "altitude": 90, "timeout_s": 1}));
    assert_eq!(late["reached"], false, "{late}");
    wait_for("the height", Duration::from_secs(5), || {
        ai.ok("get_vehicle_state", json!({}))["altitude_agl"].as_f64().unwrap() > 20.0
    });
    st.vehicle.take();

    let moved = ai.ok("move_by", json!({"forward_m": 40, "up_m": 5}));
    let go = command(&st.vehicle.take(), 192);
    assert!((go.f("y") / 1e7 - moved["lon"].as_f64().unwrap()).abs() < 1e-6);
    assert!(go.f("y") / 1e7 > 11.6389, "forward is east: {go:?}");
    assert!((go.f("z") - (HOME_AMSL_M + 30.0)).abs() < 0.6, "{go:?}");

    ai.ok("change_altitude", json!({"altitude": 40}));
    assert!((command(&st.vehicle.take(), 192).f("z") - (HOME_AMSL_M + 40.0)).abs() < 0.6);
    ai.refused("change_altitude", json!({"altitude": 4000}));
    st.vehicle.take();

    ai.ok("set_speed", json!({"speed": 6}));
    let speed = command(&st.vehicle.take(), 178);
    assert_eq!((speed.f("param1"), speed.f("param2")), (1.0, 6.0));

    ai.ok("set_heading", json!({"heading": 270}));
    let turn = command(&st.vehicle.take(), 192);
    assert!(
        (turn.f("param4") + std::f64::consts::FRAC_PI_2).abs() < 1e-3,
        "west, in radians: {turn:?}"
    );
    assert!((turn.f("x") / 1e7 - 48.0795).abs() < 1e-6, "and it stays where it is");
    ai.ok("face_place", json!({"place": {"from": "vehicle", "north_m": 100}}));
    assert!(command(&st.vehicle.take(), 192).f("param4").abs() < 1e-3);

    ai.ok("orbit", json!({"center": {"from": "vehicle", "north_m": 30}, "radius_m": 30, "speed": 3, "clockwise": false, "turns": 2}));
    let orbit = command(&st.vehicle.take(), 34);
    assert_eq!((orbit.f("param1"), orbit.f("param2")), (-30.0, 3.0));
    assert!((orbit.f("param4") - 2.0 * std::f64::consts::TAU).abs() < 1e-3);

    ai.ok("look_at", json!({"place": {"lat": 48.08, "lon": 11.64}}));
    let roi = command(&st.vehicle.take(), 195);
    assert!((roi.f("x") / 1e7 - 48.08).abs() < 1e-6, "{roi:?}");
    ai.call("stop_looking", json!({}));
    ai.ok("take_photo", json!({}));
    assert_eq!(command(&st.vehicle.take(), 203).f("param5"), 1.0);
    ai.ok("set_photo_distance", json!({"distance_m": 15}));
    assert_eq!(command(&st.vehicle.take(), 206).f("param1"), 15.0);
    ai.ok("point_gimbal", json!({"pitch_deg": -90, "yaw_frame": "north"}));
    let g = command(&st.vehicle.take(), 1000);
    assert_eq!((g.f("param1"), g.f("param5")), (-90.0, 28.0));
    ai.refused("point_gimbal", json!({"pitch_deg": -120}));
    ai.ok("set_mission_item", json!({"item": 3}));
    assert_eq!(command(&st.vehicle.take(), 224).f("param1"), 3.0);
    ai.ok("resume_mission", json!({}));
    let mode = command(&st.vehicle.take(), 176);
    assert_eq!((mode.f("param2"), mode.f("param3")), (4.0, 4.0), "AUTO MISSION");
}

#[test]
fn the_chat_plans_patterns_and_flies_drawings() {
    let st = Station::start("pattern");
    st.set(all_allowed());
    let mut ai = st.sign_in(&st.chat_token());
    let area = json!([
        {"from": "home", "north_m": 50, "east_m": 0},
        {"from": "home", "north_m": 250, "east_m": 0},
        {"from": "home", "north_m": 250, "east_m": 100},
        {"from": "home", "north_m": 50, "east_m": 100}
    ]);
    let grid = json!({"pattern": "grid", "points": area, "spacing_m": 25, "altitude": 40, "speed": 5});
    let plan = ai.ok("plan_pattern", grid.clone());
    assert_eq!(plan["points"], 8, "{plan}");
    let seen = st.vehicle.take();
    assert!(
        seen.iter().all(|s| s.name != "MISSION_COUNT"),
        "a preview sends nothing"
    );
    let drawn = ai.ok("list_drawings", json!({}));
    let ids: Vec<&str> = drawn["shapes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["pattern-area", "pattern-path", "pattern-start"]);

    let up = ai.ok("fly_pattern", grid);
    assert_eq!(up["started"], false, "{up}");
    let sent: Vec<f64> = st
        .vehicle
        .take()
        .iter()
        .filter(|s| s.name == "MISSION_ITEM_INT")
        .map(|s| s.f("command"))
        .collect();
    assert_eq!(sent[..2], [178.0, 22.0], "the speed, then the takeoff");
    assert_eq!(sent.len(), 11);
    assert_eq!(sent[10], 20.0, "and home at the end");
    let why = ai.refused(
        "plan_pattern",
        json!({"pattern": "grid", "points": area, "spacing_m": 1, "angle_deg": 90, "altitude": 40}),
    );
    assert!(why.contains("spacing_m"), "{why}");
    ai.ok(
        "plan_pattern",
        json!({"pattern": "spiral", "center": {"from": "home"}, "radius_m": 60, "spacing_m": 20, "altitude": 30}),
    );
    ai.ok(
        "plan_pattern",
        json!({"pattern": "circle", "center": {"from": "home"}, "radius_m": 60, "altitude": 30}),
    );

    ai.ok("draw_on_map", json!({"clear": true, "shapes": [{"kind": "arrow", "id": "leg", "points": [
        {"from": "home", "north_m": 20}, {"from": "home", "north_m": 80}, {"from": "home", "north_m": 80, "east_m": 60}]}]}));
    ai.ok("fly_drawing", json!({"id": "leg", "altitude": 20}));
    let seen = st.vehicle.take();
    let sent: Vec<f64> = seen
        .iter()
        .filter(|s| s.name == "MISSION_ITEM_INT")
        .map(|s| s.f("command"))
        .collect();
    assert_eq!(sent, [22.0, 16.0, 16.0, 16.0]);
    command(&seen, 300);
    ai.refused("fly_drawing", json!({"id": "nope", "altitude": 20}));

    // ---- the geofence and the saved missions ------------------------------
    ai.ok("set_geofence", json!({"points": area}));
    let fence = ai.ok("get_geofence", json!({}));
    assert_eq!(fence["polygon"].as_array().unwrap().len(), 4, "{fence}");
    assert!(st
        .vehicle
        .take()
        .iter()
        .any(|s| s.name == "MISSION_ITEM_INT" && s.f("command") == 5001.0));
    let crossed = json!([{"from": "home"}, {"from": "home", "north_m": 100, "east_m": 100},
                         {"from": "home", "north_m": 100}, {"from": "home", "east_m": 100}]);
    let why = ai.refused("set_geofence", json!({"points": crossed}));
    assert!(why.contains("cross"), "{why}");
    ai.ok("clear_geofence", json!({}));
    let plan = json!({"items": [{"type": "waypoint", "lat": 48.08, "lon": 11.64, "alt": 20}]});
    ai.ok("save_mission", json!({"name": "Field", "plan": plan}));
    let saved = ai.ok("list_saved_missions", json!({}));
    assert!(saved.to_string().contains("Field"), "{saved}");
    assert_eq!(
        ai.ok("get_saved_mission", json!({"name": "Field"}))["plan"]["items"][0]["alt"],
        20.0
    );
}

#[test]
fn the_chat_reads_telemetry_draws_simply_and_plans_in_the_planner() {
    let st = Station::start("simple");
    let mut ai = st.sign_in(&st.chat_token());

    // ---- telemetry ----------------------------------------------------------
    let t = ai.ok("get_telemetry", json!({}));
    assert_eq!(t["armed"], false);
    assert_eq!(t["flying"], false);
    assert!((t["lat"].as_f64().unwrap() - 48.0795).abs() < 1e-6, "{t}");
    assert_eq!(t["distance_from_home_m"], 0.0);
    let t = ai.ok("get_telemetry", json!({"groups": "gps", "seconds": "0.5"}));
    assert_eq!(t["satellites"], 14);
    assert!(t.get("armed").is_none(), "only what was asked for: {t}");
    assert_eq!(t["watched"]["satellites"]["max"], 14.0);
    ai.refused("get_telemetry", json!({"groups": ["weather"]}));

    // ---- drawing, as small models write it ----------------------------------
    let line = ai.ok(
        "draw_line",
        json!({"points": "[[48.08, 11.64], [48.081, 11.64]]", "arrow": "true"}),
    );
    assert!((line["length_m"].as_f64().unwrap() - 111.0).abs() < 1.0, "{line}");
    let area = ai.ok(
        "draw_area",
        json!({"points": ["vehicle", {"north_m": 100}, {"east_m": 100}], "color": "red"}),
    );
    assert!((area["area_m2"].as_f64().unwrap() - 5000.0).abs() < 50.0, "{area}");
    ai.ok(
        "draw_circle",
        json!({"from": "home", "radius_m": 50, "text": "Keep out"}),
    );
    ai.ok(
        "draw_marker",
        json!({"lat": 48.08, "lon": 11.64, "icon": "flag", "id": "goal"}),
    );
    ai.ok(
        "draw_on_map",
        json!({"shapes": {"lat": 48.08, "lon": 11.65, "radius_m": 20}}),
    );
    let kinds: Vec<Json> = ai.ok("list_drawings", json!({}))["shapes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["kind"].clone())
        .collect();
    assert_eq!(kinds, ["arrow", "polygon", "circle", "marker", "circle"]);

    // ---- the planner --------------------------------------------------------
    assert_eq!(ai.ok("get_mission_plan", json!({}))["count"], 0);
    let plan = ai.ok(
        "plan_mission",
        json!({"waypoints": [{"from": "vehicle", "north_m": 200}, {"from": "vehicle", "north_m": 200, "east_m": 100,
               "altitude": 60, "hold_s": 5}], "altitude": 40, "speed": 8}),
    );
    let types: Vec<&str> = plan["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["takeoff", "waypoint", "waypoint", "return"]);
    assert!((plan["items"][1]["from_previous_m"].as_f64().unwrap() - 200.0).abs() < 0.5);
    assert_eq!(plan["items"][2]["altitude"], 60.0);
    assert_eq!(plan["items"][2]["hold_s"], 5.0);
    let plan = ai.ok("edit_mission_item", json!({"item": 2, "altitude": 55, "east_m": 30}));
    assert_eq!(plan["items"][1]["altitude"], 55.0);
    assert!(
        (plan["items"][1]["from_previous_m"].as_f64().unwrap() - 202.2).abs() < 0.5,
        "moved from where it was"
    );
    let plan = ai.ok(
        "plan_mission",
        json!({"waypoints": [{"from": "home", "north_m": -100}], "append": true}),
    );
    let types: Vec<&str> = plan["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        ["takeoff", "waypoint", "waypoint", "waypoint", "return"],
        "before the ending"
    );
    assert_eq!(ai.ok("remove_mission_item", json!({"item": 4}))["count"], 4);
    let plan = ai.ok("edit_mission_item", json!({"item": 3, "move_to": 2}));
    assert_eq!(plan["items"][1]["altitude"], 60.0);
    let why = ai.refused("edit_mission_item", json!({"item": 2, "move_to": 1}));
    assert!(why.contains("stays first"), "{why}");
    let plan = ai.ok("plan_mission", json!({"waypoints": ["home"], "at": 2}));
    assert_eq!(
        plan["items"][1]["altitude"], 30.0,
        "before the point that was the second"
    );
    ai.ok("remove_mission_item", json!({"item": 2}));
    ai.ok("edit_mission_item", json!({"item": 2, "move_to": 3}));
    let plan = ai.ok(
        "set_mission_plan",
        json!({"name": "Field", "start": "home", "aircraft": "multirotor"}),
    );
    assert_eq!(plan["name"], "Field");
    ai.refused("set_mission_plan", json!({"aircraft": "balloon"}));
    ai.refused("edit_mission_item", json!({"item": 9, "altitude": 10}));
    ai.refused(
        "plan_mission",
        json!({"waypoints": [{"lat": 48.0, "lon": 11.0, "type": "teleport"}]}),
    );
    assert_eq!(
        ai.ok("get_mission_plan", json!({}))["count"],
        4,
        "a refusal leaves the plan"
    );
    assert!(
        st.vehicle.take().iter().all(|s| !s.name.starts_with("MISSION_")),
        "planning sends nothing"
    );

    // ---- what the window shows is what is read ------------------------------
    let (_, _, held) = http(st.addr, "GET", "/api/mission/planner", "", None);
    let mut shown = held["plan"].clone();
    shown["items"].as_array_mut().unwrap().remove(1);
    let report = json!({"plan": shown, "seq": held["seq"], "page": false,
                       "checks": {"problems": ["The route comes close to the ground."]}});
    let (_, _, body) = http(st.addr, "POST", "/api/mission/planner/mirror", "", Some(&report));
    assert_eq!(body["taken"], true, "{body}");
    let read = ai.ok("get_mission_plan", json!({}));
    assert_eq!(read["count"], 3);
    assert_eq!(read["problems"][0], "The route comes close to the ground.");
    let plan = ai.ok("edit_mission_item", json!({"item": 2, "altitude": 50}));
    assert!(plan["note"].as_str().unwrap().contains("Settings, Layout"), "{plan}");

    // ---- and it goes to the vehicle only with the operator's yes -------------
    let why = ai.refused("upload_mission_plan", json!({}));
    assert!(why.contains("no Corvus window is open"), "{why}");
    st.set(all_allowed());
    assert_eq!(
        ai.ok("upload_mission_plan", json!({}))["items"],
        4,
        "three points and the speed"
    );
    let seen = st.vehicle.take();
    assert!(seen.iter().any(|s| s.name == "MISSION_ITEM_INT"));
    assert!(
        commands(&seen)
            .iter()
            .all(|c| ![400.0, 300.0].contains(&c.f("command"))),
        "uploading neither arms nor starts"
    );
    let survey = ai.ok(
        "plan_survey",
        json!({"points": [{"from": "home"}, {"from": "home", "north_m": 200}, {"from": "home", "north_m": 200, "east_m": 200}],
               "altitude": 50, "spacing_m": 50}),
    );
    assert!(survey["points"].as_u64().unwrap() > 3, "{survey}");
    let plan = ai.ok("get_mission_plan", json!({}));
    assert_eq!(plan["items"][0]["type"], "takeoff");
    assert_eq!(ai.ok("remove_mission_item", json!({"all": true}))["count"], 0);
    ai.refused("upload_mission_plan", json!({}));

    // ---- what is saved and what is on board, into the planner ---------------
    ai.refused("save_mission", json!({"name": "Empty"}));
    ai.ok("plan_mission", json!({"waypoints": [{"from": "home", "north_m": 50}]}));
    ai.ok("save_mission", json!({"name": "Short"}));
    ai.ok("remove_mission_item", json!({"all": true}));
    assert_eq!(ai.ok("open_mission_plan", json!({"name": "Short"}))["count"], 3);
    ai.ok("remove_mission_item", json!({"item": 1}));
    let plan = ai.ok(
        "plan_mission",
        json!({"waypoints": [{"from": "home", "north_m": 80}], "at": 2}),
    );
    let types: Vec<&str> = plan["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["waypoint", "waypoint", "return"], "no takeoff in the middle");
    let plan = ai.ok(
        "plan_mission",
        json!({"waypoints": [{"from": "home", "north_m": 90}], "append": true, "takeoff": true}),
    );
    assert_eq!(plan["items"][0]["type"], "takeoff", "asked for, it comes first");
    ai.refused("open_mission_plan", json!({"name": "Nowhere"}));
    ai.refused("open_mission_plan", json!({}));
}

#[test]
fn the_chat_finds_compares_and_shows_the_last_flights() {
    let st = Station::start("logs");
    let folder = st.dir.join("flightlogs");
    std::fs::create_dir_all(&folder).unwrap();
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/logs");
    for (from, to) in [
        ("clean_quad.ulg", "log_001_2026-09-10_14-32.ulg"),
        ("failure_failsafe.ulg", "log_002_2026-09-11_10-00.ulg"),
        ("battery_sag.ulg", "log_003_2026-09-12_10-00.ulg"),
    ] {
        std::fs::copy(data.join(from), folder.join(to)).unwrap();
    }
    let mut ai = st.sign_in(&st.chat_token());
    // "take the last flight logs and compare them", nobody asked for anything
    let list = ai.ok("list_flight_logs", json!({"kind": "log"}));
    assert_eq!(list["logs"][0]["file"], "log_003_2026-09-12_10-00.ulg", "{list}");
    let summary = ai.ok("summarize_flight_logs", json!({"kind": "log", "newest": "3"}));
    let mut rows = summary["logs"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 3, "{summary}");
    rows.sort_by_key(|r| std::cmp::Reverse(r["interest"].as_u64()));
    assert_eq!(rows[0]["file"], "log_002_2026-09-11_10-00.ulg", "{summary}");
    let files = json!([rows[0]["file"], rows[1]["file"]]);
    let c = ai.ok("compare_flight_logs", json!({"files": files, "signals": ["altitude"]}));
    assert_eq!(c["logs"].as_array().unwrap().len(), 2);
    let end = ai.ok("find_crash_cause", json!({"file": "latest"}));
    assert_eq!(end["file"], "log_003_2026-09-12_10-00.ulg");

    let svc = st.core.service::<McpService>().unwrap();
    let why = ai.refused("show_flight_logs", json!({"files": files}));
    assert!(why.contains("No Corvus window is open"), "{why}");
    svc.window_heartbeat(&json!("w1"), &json!([])).unwrap();
    assert_eq!(ai.ok("show_flight_logs", json!({"files": files}))["view"], "compare");

    // writing asks, and one answer is enough for the rest of the session
    let make = json!({"name": "Before impact", "signals": ["altitude", "vehicle_local_position/z"],
                      "from": -10, "to": 5, "around": "impact"});
    let mut c = Client {
        addr: st.addr,
        auth: ai.auth.clone(),
        next: 70,
    };
    let t = std::thread::spawn(move || c.call("save_plot_template", make));
    wait_for("the question", Duration::from_secs(5), || {
        !svc.status()["pending"].as_array().unwrap().is_empty()
    });
    let q = svc.status()["pending"][0].clone();
    assert!(q["summary"].as_str().unwrap().contains("Before impact"), "{q}");
    let (status, _, _) = http(
        st.addr,
        "POST",
        "/api/mcp/confirm",
        "",
        Some(&json!({"id": q["id"], "allow": true, "remember": "forever"})),
    );
    assert_eq!(status, 400);
    let (status, _, _) = http(
        st.addr,
        "POST",
        "/api/mcp/confirm",
        "",
        Some(&json!({"id": q["id"], "allow": true, "remember": "session"})),
    );
    assert_eq!(status, 200);
    let (is_error, saved) = t.join().unwrap();
    assert!(!is_error, "{saved}");
    let list = ai.ok("list_plot_templates", json!({}));
    assert_eq!(
        list["templates"][0],
        json!({"name": "Before impact", "signals": ["altitude", "raw:vehicle_local_position/z"],
               "window": {"from": -10.0, "to": 5.0, "around": "impact"}})
    );
    ai.ok(
        "add_log_note",
        json!({"file": files[0], "text": "Look here", "from": 1, "around": "takeoff"}),
    );
    let review = ai.ok("review_flight_log", json!({"file": files[0]}));
    let note = &review["notes"][0];
    let takeoff = review["moments"]["takeoff"].as_f64().unwrap();
    assert!(
        (note["from"].as_f64().unwrap() - takeoff - 1.0).abs() < 1e-6,
        "{review}"
    );
    ai.ok("remove_log_note", json!({"file": files[0], "id": note["id"]}));
    ai.ok("delete_plot_template", json!({"name": "Before impact"}));
    ai.refused("delete_plot_template", json!({"name": "Before impact"}));

    // nothing here can reach an erase
    let (_, body) = ai.rpc("tools/list", json!({}));
    assert!(!body.to_string().contains("erase_"), "no tool erases logs");
}

/// The workbench: a motor, a calibration, the shell, and Stop, which ends what turns.
#[test]
fn the_chat_works_at_the_bench_and_stop_ends_it() {
    let st = Station::start("bench");
    let on = json!({"setup": true, "motors": true, "shell": true, "arm": true});
    let quiet = json!({"setup": false, "motors": false, "shell": false, "arm": false});
    st.set(json!({"permissions": on, "confirm": quiet}));
    let mut ai = st.sign_in(&st.chat_token());
    let spun = |seen: &[Seen]| -> Vec<(i64, f64)> {
        // MAV_CMD_ACTUATOR_TEST: how much, how long, and the output function of the motor.
        let all = commands(seen).into_iter().filter(|c| c.f("command") == 310.0);
        all.map(|c| (c.f("param5") as i64, c.f("param1"))).collect()
    };
    st.vehicle.take();

    // ---- one motor, and the end of it by the client ----
    ai.ok("test_motor", json!({"motor": 2, "throttle_percent": 12, "seconds": 3}));
    let sent = command(&st.vehicle.take(), 310);
    assert!((sent.f("param1") - 0.12).abs() < 1e-6, "{sent:?}");
    assert_eq!((sent.f("param2"), sent.f("param5")), (3.0, 2.0), "{sent:?}");
    ai.refused("test_motor", json!({"motor": 2, "throttle_percent": 120}));
    ai.refused("test_motor", json!({"motor": 2, "seconds": 60}));
    ai.refused("test_motor", json!({}));
    assert!(spun(&st.vehicle.take()).is_empty(), "nothing turned for those");
    ai.ok("test_motor", json!({"stop": true}));
    let stops = spun(&st.vehicle.take());
    assert!(!stops.is_empty() && stops.iter().all(|s| s.1.is_nan()), "{stops:?}");

    // ---- a calibration and what is said about it ----
    ai.refused("calibrate", json!({"type": "motor"}));
    ai.refused("calibrate", json!({}));
    ai.ok("calibrate", json!({"type": "gyro"}));
    command(&st.vehicle.take(), 241);
    wait_for("the words of the autopilot", Duration::from_secs(5), || {
        let page = ai.ok("get_setup_page", json!({"page": "calibration"}));
        assert_eq!(page["calibration"], "gyro");
        page["messages"].to_string().contains("[cal] calibration started")
    });

    // ---- the pages, small enough to read ----
    let motors = ai.ok("get_setup_page", json!({"page": "motors"}));
    assert_eq!(motors["connected"], true, "{motors}");
    let rc = ai.ok("get_setup_page", json!({"page": "rc", "text": "accepted input"}));
    assert_eq!(rc["parameters"][0]["param"], "COM_RC_IN_MODE", "{rc}");
    assert!(rc["parameters"][0]["options"].is_object(), "{rc}");

    // ---- the shell, and not while armed ----
    let out = ai.ok("run_vehicle_shell", json!({"command": "ver sw"}));
    assert_eq!(out["output"], "PX4 version: 1.16.0");
    let out = ai.ok("run_vehicle_shell", json!({"command": "nope"}));
    assert_eq!(out["output"], "nsh: nope: command not found");
    ai.ok("arm", json!({}));
    wait_for("the arming", Duration::from_secs(5), || {
        st.core.store().get("armed").is_some_and(|v| v == true)
    });
    st.vehicle.take();
    assert!(ai
        .refused("run_vehicle_shell", json!({"command": "commander disarm -f"}))
        .contains("armed"));
    ai.refused("test_motor", json!({"motor": 1}));
    ai.refused("calibrate", json!({"type": "gyro"}));
    ai.refused("reboot_vehicle", json!({}));
    let seen = st.vehicle.take();
    assert!(seen.iter().all(|s| s.name != "SERIAL_CONTROL"), "the shell stayed shut");
    assert!(commands(&seen)
        .iter()
        .all(|c| ![310.0, 241.0, 246.0].contains(&c.f("command"))));
    ai.ok("disarm", json!({}));
    wait_for("the disarming", Duration::from_secs(5), || {
        st.core.store().get("armed").is_some_and(|v| v == false)
    });

    // ---- Stop ends the motor and the calibration, and takes the permissions ----
    ai.ok("calibrate", json!({"type": "gyro"}));
    ai.ok("test_motor", json!({"motor": 4, "throttle_percent": 10, "seconds": 9}));
    st.vehicle.take();
    let (status, _, body) = http(st.addr, "POST", "/api/mcp/stop", "", Some(&json!({})));
    assert_eq!(status, 200, "{body}");
    let seen = st.vehicle.take();
    let stops = spun(&seen);
    assert!(stops.iter().all(|s| s.1.is_nan()), "{stops:?}");
    assert_eq!(stops[0].0, 4, "the one that turned comes first: {stops:?}");
    let cancel = command(&seen, 241);
    assert!((1..=7).all(|i| cancel.f(&format!("param{i}")) == 0.0), "{cancel:?}");
    ai.refused("test_motor", json!({"motor": 1}));
    ai.refused("run_vehicle_shell", json!({"command": "ver sw"}));
}

#[test]
fn an_ardupilot_turns_a_motor_its_own_way_and_has_no_shell() {
    let st = Station::with("bench-ap", 3);
    let on = json!({"motors": true, "shell": true});
    st.set(json!({"permissions": on, "confirm": {"motors": false, "shell": true}}));
    let mut ai = st.sign_in(&st.chat_token());
    st.vehicle.take();
    ai.ok("test_motor", json!({"motor": 2, "throttle_percent": 12, "seconds": 3}));
    let sent = command(&st.vehicle.take(), 209);
    let of = |c: &Seen| (c.f("param1"), c.f("param2"), c.f("param3"), c.f("param4"));
    assert_eq!(of(&sent), (2.0, 0.0, 12.0, 3.0), "{sent:?}");
    let why = ai.refused("run_vehicle_shell", json!({"command": "ver sw"}));
    assert!(
        why.contains("ArduPilot has no shell"),
        "refused before anybody is asked: {why}"
    );
    let (status, _, body) = http(st.addr, "POST", "/api/mcp/stop", "", Some(&json!({})));
    assert_eq!(status, 200, "{body}");
    let seen = st.vehicle.take();
    let stop = command(&seen, 209);
    assert_eq!((stop.f("param1"), stop.f("param3")), (2.0, 0.0), "{stop:?}");
    assert!(seen.iter().all(|s| s.name != "SERIAL_CONTROL"));
}

#[test]
fn a_client_sees_the_links_and_does_not_choose_a_vehicle_the_operator_keeps() {
    let st = Station::start("links");
    st.set(json!({"permissions": {"connections": true}, "confirm": {"connections": false}}));
    let mut ai = st.sign_in(&st.chat_token());
    let all = ai.ok("list_connections", json!({}));
    assert_eq!(all["links"][0]["active"], true, "{all}");
    let id = all["vehicles"][0]["id"].as_str().unwrap().to_string();
    ai.ok("select_vehicle", json!({"id": id, "name": "Falcon"}));
    let all = ai.ok("list_connections", json!({}));
    assert_eq!(all["vehicles"][0]["name"], "Falcon", "{all}");
    let why = ai.refused("select_vehicle", json!({"id": id}));
    assert!(why.contains("choose it themselves"), "{why}");
    ai.refused("connect_vehicle", json!({"connection": "nonsense"}));
    let port = free_port();
    ai.ok(
        "connect_vehicle",
        json!({"connection": format!("udp:127.0.0.1:{port}")}),
    );
    let all = ai.ok("list_connections", json!({}));
    let links = all["links"].as_array().unwrap();
    assert_eq!(links.len(), 2, "{all}");
    ai.ok("disconnect_vehicle", json!({"link": links[1]["id"]}));
    assert_eq!(
        ai.ok("list_connections", json!({}))["links"].as_array().unwrap().len(),
        1
    );
    let port = free_port();
    let set = ai.ok(
        "set_forwarding",
        json!({"enabled": true, "host": "127.0.0.1", "port": port, "allow_commands": false}),
    );
    assert_eq!(
        (set["port"].as_u64(), set["allow_commands"].as_bool()),
        (Some(u64::from(port)), Some(false)),
        "{set}"
    );
    ai.ok("set_forwarding", json!({"enabled": false}));
}
