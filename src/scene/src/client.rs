//! What happens around the window while a scene stands: a program that speaks
//! MCP to the station, as an AI client does, and what the station is told over
//! its own API. The client is a script in the place of a language model; the
//! tools it calls and what they do are the station's own.
//!
//! `backstage` is a list with the seconds each part is due:
//!
//! ```json
//! [{"at": 9, "post": "/api/mcp/settings", "body": {"preset": "vehicle"}},
//!  {"at": 20, "tool": "plan_survey", "args": {"spacing_m": 20}}]
//! ```

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// The station's key for this one run, set in its environment.
pub const KEY: &str = "corvus-scene-backstage-only";
/// A tool that waits for the operator answers after 45 s at the latest.
const PATIENCE: Duration = Duration::from_secs(60);

pub struct Backstage {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Backstage {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// One request; the status, the session the answer names and its body.
fn ask(
    port: u16,
    path: &str,
    headers: &[(&str, &str)],
    body: &Value,
    stop: &AtomicBool,
) -> Result<(u16, Option<String>, String), String> {
    let text = |e: std::io::Error| format!("{path}: {e}");
    let mut conn = TcpStream::connect(("127.0.0.1", port)).map_err(text)?;
    conn.set_read_timeout(Some(Duration::from_millis(250))).map_err(text)?;
    let body = body.to_string();
    let extra: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    conn.write_all(
        format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .map_err(text)?;
    let (mut raw, mut part, end) = (Vec::new(), [0u8; 8192], Instant::now() + PATIENCE);
    loop {
        match conn.read(&mut part) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&part[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                if stop.load(Ordering::SeqCst) || Instant::now() > end {
                    return Err(format!("{path}: no answer"));
                }
            }
            Err(e) => return Err(text(e)),
        }
    }
    let mut r = BufReader::new(&raw[..]);
    let mut line = String::new();
    r.read_line(&mut line).map_err(text)?;
    let status = line.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut session = None;
    loop {
        line.clear();
        if r.read_line(&mut line).map_err(text)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("mcp-session-id") {
                session = Some(v.trim().to_string());
            }
        }
    }
    let mut rest = Vec::new();
    r.read_to_end(&mut rest).map_err(text)?;
    Ok((status, session, String::from_utf8_lossy(&rest).into_owned()))
}

struct Client {
    port: u16,
    token: PathBuf,
    session: Option<(String, String)>,
    next: i64,
}

impl Client {
    fn call(&mut self, name: &str, args: &Value, stop: &AtomicBool) -> Result<String, String> {
        if self.session.is_none() {
            let token = std::fs::read_to_string(&self.token).map_err(|e| format!("the token: {e}"))?;
            let bearer = format!("Bearer {}", token.trim());
            let hello = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "Demo client", "version": "1"}}});
            let (status, session, body) = ask(self.port, "/mcp", &[("Authorization", &bearer)], &hello, stop)?;
            let session = session.ok_or(format!("no session ({status}): {body}"))?;
            let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
            let headers = [("Authorization", bearer.as_str()), ("Mcp-Session-Id", session.as_str())];
            ask(self.port, "/mcp", &headers, &ready, stop)?;
            self.session = Some((bearer, session));
        }
        let (bearer, session) = self.session.clone().unwrap_or_default();
        self.next += 1;
        let call = json!({"jsonrpc": "2.0", "id": self.next, "method": "tools/call",
                          "params": {"name": name, "arguments": args}});
        let headers = [("Authorization", bearer.as_str()), ("Mcp-Session-Id", session.as_str())];
        let (status, _, body) = ask(self.port, "/mcp", &headers, &call, stop)?;
        if status != 200 || body.contains("\"isError\":true") || body.contains("\"error\":{") {
            return Err(format!("{status} {body}"));
        }
        Ok(body)
    }
}

/// Does what `list` names, each at its time from now. What fails is said on
/// the terminal: the picture shows what is left of it.
pub fn start(list: &[Value], port: u16, token: PathBuf) -> Backstage {
    let mut list = list.to_vec();
    list.sort_by(|a, b| {
        a["at"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&b["at"].as_f64().unwrap_or(0.0))
    });
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::spawn(move || {
        let begun = Instant::now();
        let mut client = Client {
            port,
            token,
            session: None,
            next: 0,
        };
        for step in &list {
            let due = Duration::from_secs_f64(step["at"].as_f64().unwrap_or(0.0).max(0.0));
            while begun.elapsed() < due {
                if flag.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let done = if let Some(path) = step["post"].as_str() {
                match ask(port, path, &[("X-Corvus-Key", KEY)], &step["body"], &flag) {
                    Ok((200, _, body)) => Ok(body),
                    Ok((status, _, body)) => Err(format!("{status} {body}")),
                    Err(e) => Err(e),
                }
            } else {
                client.call(step["tool"].as_str().unwrap_or(""), &step["args"], &flag)
            };
            if let (Err(e), false) = (done, flag.load(Ordering::SeqCst)) {
                let what = step["post"].as_str().or(step["tool"].as_str()).unwrap_or("?");
                eprintln!("backstage, {what}: {}", e.chars().take(600).collect::<String>());
            }
        }
    });
    Backstage {
        stop,
        thread: Some(thread),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn a_client_signs_in_once_and_then_calls() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut heard = Vec::new();
            for _ in 0..4 {
                let (mut c, _) = listener.accept().unwrap();
                let mut r = BufReader::new(c.try_clone().unwrap());
                let (mut length, mut head) = (0, String::new());
                loop {
                    let mut l = String::new();
                    r.read_line(&mut l).unwrap();
                    if l.trim().is_empty() {
                        break;
                    }
                    if let Some(n) = l.strip_prefix("Content-Length: ") {
                        length = n.trim().parse().unwrap();
                    }
                    head += &l;
                }
                let mut body = vec![0; length];
                r.read_exact(&mut body).unwrap();
                heard.push(head + &String::from_utf8(body).unwrap());
                c.write_all(b"HTTP/1.1 200 OK\r\nMcp-Session-Id: s1\r\nConnection: close\r\n\r\n{\"result\":{}}")
                    .unwrap();
            }
            heard
        });
        let token = std::env::temp_dir().join(format!("corvus-scene-token-{}", std::process::id()));
        std::fs::write(&token, "abc\n").unwrap();
        let mut c = Client {
            port,
            token: token.clone(),
            session: None,
            next: 0,
        };
        let stop = AtomicBool::new(false);
        c.call("one", &json!({}), &stop).unwrap();
        c.call("two", &json!({"a": 1}), &stop).unwrap();
        let heard = server.join().unwrap();
        assert!(heard[0].contains("initialize") && heard[0].contains("Bearer abc"));
        assert!(
            heard[2].contains("\"one\"") && heard[3].contains("\"two\"") && heard[3].contains("Mcp-Session-Id: s1")
        );
        let _ = std::fs::remove_file(token);
    }
}
