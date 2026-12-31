//! A small HTTP/1.1 client for the Corvus server.
//!
//! The server is `http.server` on the same machine or on the local network,
//! plain HTTP with one request per connection. That is a few dozen lines
//! over a `TcpStream`, and owning them gives the one thing an off-the-shelf
//! client makes awkward: a read timeout per read on a stream that never ends
//! (SSE), so a reader thread notices a stop request within a fraction of a
//! second instead of blocking until the server says something.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// The longest line of a response head or a chunk header, the most header
/// lines, and the most a body read into memory may hold: an answer past these
/// is an error, never an allocation without end.
const LINE_MAX: u64 = 16 * 1024;
const HEADERS_MAX: usize = 200;
pub const BODY_MAX: u64 = 256 * 1024 * 1024;

/// `read_line` that gives up on a line longer than `LINE_MAX`.
pub fn read_line_capped<R: BufRead>(reader: &mut R, line: &mut String) -> io::Result<usize> {
    let n = reader.by_ref().take(LINE_MAX).read_line(line)?;
    if n as u64 >= LINE_MAX && !line.ends_with('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a line of the response is too long",
        ));
    }
    Ok(n)
}

/// The header that carries the key of a Corvus server.
pub const KEY_HEADER: &str = "X-Corvus-Key";

/// What lets a client change things on a Corvus server. It is handed only to
/// the window and its plugins, inside [`Server`], and never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Key(String);

impl Key {
    /// `None` for text that could not stand in a header line.
    pub fn new(text: &str) -> Option<Key> {
        let text = text.trim();
        (!text.is_empty() && text.bytes().all(|b| b.is_ascii_graphic())).then(|| Key(text.to_string()))
    }
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(..)")
    }
}

/// Where the server is: `http://host:port`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub key: Option<Key>,
    /// The vehicle a page was opened for: what it asks of a vehicle goes to
    /// this one, whichever is flown when the request arrives.
    pub vehicle: Option<String>,
}

impl Server {
    /// Reads `http://host[:port][/]`. Anything else is an error naming it.
    pub fn parse(url: &str) -> Result<Server, String> {
        let rest = url
            .strip_prefix("http://")
            .ok_or_else(|| format!("{url}: only http:// servers are supported"))?;
        let rest = rest.trim_end_matches('/');
        if rest.is_empty() || rest.contains('/') {
            return Err(format!("{url}: expected http://host:port"));
        }
        let bad_port = |p: &str| format!("{url}: bad port {p:?}");
        let (host, port) = if let Some(inner) = rest.strip_prefix('[') {
            let (h, after) = inner.split_once(']').ok_or_else(|| format!("{url}: unclosed ["))?;
            let port = match after.strip_prefix(':') {
                Some(p) => p.parse::<u16>().map_err(|_| bad_port(p))?,
                None if after.is_empty() => 80,
                None => return Err(format!("{url}: expected http://host:port")),
            };
            (format!("[{h}]"), port)
        } else {
            match rest.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|_| bad_port(p))?),
                None => (rest.to_string(), 80),
            }
        };
        Ok(Server {
            host,
            port,
            key: None,
            vehicle: None,
        })
    }

    /// The header line that goes with every request to this server, or `""`.
    pub fn key_line(&self) -> String {
        self.key
            .as_ref()
            .map_or_else(String::new, |k| format!("{KEY_HEADER}: {}\r\n", k.0))
    }

    /// The server on the loopback interface at `port`.
    pub fn local(port: u16) -> Server {
        Server {
            host: "127.0.0.1".into(),
            port,
            key: None,
            vehicle: None,
        }
    }

    /// The same server for a page about `vehicle` (its fleet key); an empty
    /// key leaves the requests to the vehicle being flown.
    pub fn for_vehicle(&self, vehicle: &str) -> Server {
        Server {
            vehicle: (!vehicle.is_empty()).then(|| vehicle.to_string()),
            ..self.clone()
        }
    }

    /// True when the server runs on this computer: the loopback interface or
    /// `localhost`. A path on its disk is then a path on this one.
    pub fn is_loopback(&self) -> bool {
        let host = self.host.trim_start_matches('[').trim_end_matches(']');
        host.eq_ignore_ascii_case("localhost")
            || host == "::1"
            || host.parse::<std::net::Ipv4Addr>().is_ok_and(|a| a.is_loopback())
    }

    /// `http://host:port`, for showing.
    pub fn url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    fn connect(&self, timeout: Duration) -> io::Result<TcpStream> {
        let mut last = io::Error::new(io::ErrorKind::NotFound, format!("{} did not resolve", self.host));
        let host = self.host.trim_start_matches('[').trim_end_matches(']');
        for addr in (host, self.port).to_socket_addrs()? {
            match TcpStream::connect_timeout(&addr, timeout) {
                Ok(s) => return Ok(s),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

/// A response: status, headers (names lower case) and the body reader.
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn BufRead + Send>,
}

impl Response {
    /// A header by lower case name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// The whole body as text.
    pub fn text(mut self) -> io::Result<String> {
        let mut out = String::new();
        (&mut self.body).take(BODY_MAX).read_to_string(&mut out)?;
        Ok(out)
    }
}

/// Sends one request and reads the response head. `read_timeout` applies to
/// every later read of the body too.
pub fn request(
    server: &Server,
    method: &str,
    path: &str,
    body: Option<&str>,
    accept: &str,
    read_timeout: Duration,
) -> io::Result<Response> {
    let mut stream = server.connect(Duration::from_secs(3))?;
    stream.set_read_timeout(Some(read_timeout))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    stream.set_nodelay(true)?;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nAccept: {accept}\r\nConnection: close\r\n",
        server.host, server.port
    );
    head.push_str(&server.key_line());
    if let Some(b) = body {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if let Some(b) = body {
        stream.write_all(b.as_bytes())?;
    }
    read_response(BufReader::new(stream))
}

/// Parses a response head from `reader` and wraps the body after it.
pub fn read_response<R: BufRead + Send + 'static>(mut reader: R) -> io::Result<Response> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
    let mut line = String::new();
    read_line_capped(&mut reader, &mut line)?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| bad("no HTTP status line"))?;
    let mut headers = Vec::new();
    loop {
        line.clear();
        if read_line_capped(&mut reader, &mut line)? == 0 {
            return Err(bad("connection closed in the response head"));
        }
        if headers.len() >= HEADERS_MAX {
            return Err(bad("too many header lines"));
        }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            break;
        }
        if let Some((n, v)) = l.split_once(':') {
            headers.push((n.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let find = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
    let body: Box<dyn BufRead + Send> = if find("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
    {
        Box::new(BufReader::new(Chunked {
            inner: reader,
            left: 0,
            done: false,
        }))
    } else if let Some(len) = find("content-length").and_then(|v| v.parse::<u64>().ok()) {
        Box::new(reader.take(len))
    } else {
        Box::new(reader)
    };
    Ok(Response { status, headers, body })
}

/// `Transfer-Encoding: chunked`, undone.
struct Chunked<R> {
    inner: R,
    left: usize,
    done: bool,
}

impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let mut size = String::new();
            read_line_capped(&mut self.inner, &mut size)?;
            let size = size.trim().split(';').next().unwrap_or("");
            self.left = usize::from_str_radix(size, 16)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
            if self.left == 0 {
                self.done = true;
                return Ok(0);
            }
        }
        let want = buf.len().min(self.left);
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n;
        if self.left == 0 {
            let mut crlf = String::new();
            read_line_capped(&mut self.inner, &mut crlf)?;
        }
        Ok(n)
    }
}

/// GET a JSON document.
pub fn get_json(server: &Server, path: &str) -> Result<serde_json::Value, String> {
    let r = request(server, "GET", path, None, "application/json", Duration::from_secs(10))
        .map_err(|e| format!("{}{path}: {e}", server.url()))?;
    json_body(server, path, r)
}

/// GET a binary body (a map tile), `None` unless the answer is a 200.
pub fn get_bytes(server: &Server, path: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    let r = request(server, "GET", path, None, "*/*", Duration::from_secs(15)).ok()?;
    if r.status != 200 {
        return None;
    }
    let mut out = Vec::new();
    r.body.take(BODY_MAX).read_to_end(&mut out).ok()?;
    Some(out)
}

/// The routes that talk to a vehicle and take the one meant as `vehicle`.
const VEHICLE_ROUTES: [&str; 9] = [
    "/api/params/",
    "/api/mavlink/",
    "/api/mission/",
    "/api/geofence/",
    "/api/motors/",
    "/api/rc/",
    "/api/calibrate",
    "/api/autotune",
    "/api/first-setup/",
];

/// How long an answer may take. A mission on a slow radio is given up to two
/// minutes by the core, and giving up before it says "failed" about a flight
/// that then starts. A stick frame is worth nothing after a moment.
fn answer_wait(path: &str) -> Duration {
    if path == "/api/mavlink/manual" {
        Duration::from_secs(2)
    } else if VEHICLE_ROUTES.iter().any(|r| path.starts_with(r)) {
        Duration::from_secs(180)
    } else {
        Duration::from_secs(10)
    }
}

/// The body as it is sent: with the page's vehicle where the route takes one.
fn addressed(server: &Server, path: &str, body: &serde_json::Value) -> String {
    let to = server
        .vehicle
        .as_ref()
        .filter(|_| VEHICLE_ROUTES.iter().any(|r| path.starts_with(r)));
    match (to, body.as_object()) {
        (Some(vehicle), Some(fields)) if !fields.contains_key("vehicle") => {
            let mut fields = fields.clone();
            fields.insert("vehicle".into(), serde_json::json!(vehicle));
            serde_json::Value::Object(fields).to_string()
        }
        _ => body.to_string(),
    }
}

/// POST a JSON document and read the JSON answer.
pub fn post_json(server: &Server, path: &str, body: &serde_json::Value) -> Result<serde_json::Value, String> {
    let text = addressed(server, path, body);
    let r = request(server, "POST", path, Some(&text), "application/json", answer_wait(path))
        .map_err(|e| format!("{}{path}: {e}", server.url()))?;
    json_body(server, path, r)
}

/// POST a JSON document and read the JSON answer whatever the status: the
/// body is the thing worth showing when a remote command fails, so an HTTP
/// error does not throw it away. A network error or a body that is not JSON
/// is still an error.
pub fn post_json_any(
    server: &Server,
    path: &str,
    body: &serde_json::Value,
) -> Result<(u16, serde_json::Value), String> {
    let text = body.to_string();
    let r = request(
        server,
        "POST",
        path,
        Some(&text),
        "application/json",
        Duration::from_secs(60),
    )
    .map_err(|e| format!("{}{path}: {e}", server.url()))?;
    let status = r.status;
    let text = r.text().map_err(|e| format!("{}{path}: {e}", server.url()))?;
    serde_json::from_str(&text)
        .map(|v| (status, v))
        .map_err(|_| format!("Invalid response from {path}"))
}

/// GET a JSON document that may take a while to be made (a log read into
/// plots); `wait` bounds each read.
pub fn get_json_wait(server: &Server, path: &str, wait: Duration) -> Result<serde_json::Value, String> {
    let r = request(server, "GET", path, None, "application/json", wait)
        .map_err(|e| format!("{}{path}: {e}", server.url()))?;
    json_body(server, path, r)
}

/// `encodeURIComponent`: everything but letters, digits and `-_.!~*'()` as
/// percent escapes of its UTF-8 bytes.
pub fn encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// POST raw bytes (a file) and read the JSON answer; `wait` bounds each read,
/// for a conversion the backend does before it answers.
pub fn post_bytes(server: &Server, path: &str, body: &[u8], wait: Duration) -> Result<serde_json::Value, String> {
    let fail = |e: io::Error| format!("{}{path}: {e}", server.url());
    let mut stream = server.connect(Duration::from_secs(3)).map_err(fail)?;
    stream.set_read_timeout(Some(wait)).map_err(fail)?;
    stream.set_write_timeout(Some(Duration::from_secs(60))).map_err(fail)?;
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {}:{}\r\nAccept: application/json\r\nConnection: close\r\n{}Content-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
        server.host,
        server.port,
        server.key_line(),
        body.len()
    );
    stream.write_all(head.as_bytes()).map_err(fail)?;
    stream.write_all(body).map_err(fail)?;
    let r = read_response(BufReader::new(stream)).map_err(fail)?;
    json_body(server, path, r)
}

fn json_body(server: &Server, path: &str, r: Response) -> Result<serde_json::Value, String> {
    let status = r.status;
    let text = r.text().map_err(|e| format!("{}{path}: {e}", server.url()))?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| format!("Invalid response from {path}"))?;
    if !(200..300).contains(&status) {
        let said = value.get("error").and_then(|e| e.as_str()).map(str::to_string);
        return Err(said.unwrap_or_else(|| format!("Request failed ({status})")));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_names_its_vehicle_and_waits_as_long_as_the_core_may_take() {
        let server = Server::local(1).for_vehicle("main:1");
        let sent = |path: &str, body: serde_json::Value| -> serde_json::Value {
            serde_json::from_str(&addressed(&server, path, &body)).unwrap()
        };
        let write = serde_json::json!({"name": "A", "value": 1});
        assert_eq!(sent("/api/params/set", write.clone())["vehicle"], "main:1");
        assert_eq!(
            sent("/api/config", write.clone()),
            write,
            "a station setting has no vehicle"
        );
        let named = serde_json::json!({"vehicle": "main:2"});
        assert_eq!(sent("/api/mavlink/arm", named.clone()), named);
        assert_eq!(
            addressed(&server.for_vehicle(""), "/api/params/set", &write),
            write.to_string()
        );
        // An upload is given up to 120 s, and the start of the mission follows it.
        assert!(answer_wait("/api/mission/upload") > Duration::from_secs(150));
        assert!(answer_wait("/api/mavlink/manual") < Duration::from_secs(5));
    }

    fn parse(raw: &'static str) -> Response {
        read_response(BufReader::new(raw.as_bytes())).unwrap()
    }

    #[test]
    fn post_bytes_sends_api_key_header_and_raw_body() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw_bytes = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                raw_bytes.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    if raw_bytes.len() >= pos + 4 + 8 {
                        break;
                    }
                }
            }
            let raw = String::from_utf8_lossy(&raw_bytes).to_string();
            let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
            stream.write_all(resp.as_bytes()).unwrap();
            raw
        });
        let mut server = Server::local(port);
        server.key = Key::new("dem-secret-key");
        let got = post_bytes(&server, "/api/dem/import?crs=auto", b"TIFFDATA", Duration::from_secs(2)).unwrap();
        assert_eq!(got["ok"], true);
        let req = handle.join().unwrap();
        assert!(req.contains("X-Corvus-Key: dem-secret-key\r\n"), "{req}");
        assert!(req.contains("Content-Type: application/octet-stream\r\n"), "{req}");
        assert!(req.ends_with("\r\n\r\nTIFFDATA"), "{req}");
    }

    #[test]
    fn the_key_goes_with_the_request_and_is_never_shown() {
        let mut server = Server::local(1);
        assert_eq!(server.key_line(), "");
        server.key = Key::new(" s3cret-key ");
        assert_eq!(server.key_line(), "X-Corvus-Key: s3cret-key\r\n");
        assert!(!format!("{server:?}").contains("s3cret"));
        for bad in ["", "  ", "a b", "a\r\nHost: x", "k\u{e4}"] {
            assert!(Key::new(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn loopback_hosts_are_this_computer() {
        for url in [
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://LOCALHOST",
            "http://[::1]:9",
            "http://127.0.1.1:80",
        ] {
            assert!(Server::parse(url).unwrap().is_loopback(), "{url}");
        }
        for url in [
            "http://192.168.1.20:8080",
            "http://gcs.local",
            "http://0.0.0.0:80",
            "http://[fe80::1]:9",
        ] {
            assert!(!Server::parse(url).unwrap().is_loopback(), "{url}");
        }
    }

    #[test]
    fn a_head_line_without_an_end_is_refused() {
        let long = format!("HTTP/1.1 200 OK\r\nX-Long: {}\r\n\r\n", "a".repeat(40_000));
        let e = read_response(BufReader::new(std::io::Cursor::new(long.into_bytes())))
            .err()
            .unwrap();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn too_many_header_lines_are_refused() {
        let many = format!("HTTP/1.1 200 OK\r\n{}\r\n", "X-A: b\r\n".repeat(HEADERS_MAX + 5));
        let e = read_response(BufReader::new(std::io::Cursor::new(many.into_bytes())))
            .err()
            .unwrap();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_line_at_the_limit_with_its_end_is_read() {
        let ok = format!("HTTP/1.1 200 OK\r\nX-Long: {}\r\n\r\nbody", "a".repeat(1000));
        let r = read_response(BufReader::new(std::io::Cursor::new(ok.into_bytes()))).unwrap();
        assert_eq!(r.header("x-long").map(str::len), Some(1000));
    }

    #[test]
    fn server_urls() {
        assert_eq!(Server::parse("http://127.0.0.1:8080").unwrap(), Server::local(8080));
        assert_eq!(
            Server::parse("http://gcs.local/").unwrap(),
            Server {
                host: "gcs.local".into(),
                port: 80,
                key: None,
                vehicle: None,
            }
        );
        assert_eq!(
            Server::parse("http://[::1]:9").unwrap(),
            Server {
                host: "[::1]".into(),
                port: 9,
                key: None,
                vehicle: None,
            }
        );
        assert_eq!(
            Server::parse("http://[::1]").unwrap(),
            Server {
                host: "[::1]".into(),
                port: 80,
                key: None,
                vehicle: None,
            }
        );
        assert!(Server::parse("https://x:1").is_err());
        assert!(Server::parse("http://x:1/api").is_err());
        assert!(Server::parse("http://x:port").is_err());
    }

    #[test]
    fn a_body_with_a_length_stops_there() {
        let r = parse("HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}tail");
        assert_eq!(r.status, 200);
        assert_eq!(r.header("content-type"), Some("application/json"));
        assert_eq!(r.text().unwrap(), "{}");
    }

    #[test]
    fn a_chunked_body_is_put_back_together() {
        let r =
            parse("HTTP/1.1 404 Not Found\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x=1\r\nde\r\n0\r\n\r\n");
        assert_eq!(r.status, 404);
        assert_eq!(r.text().unwrap(), "abcde");
    }

    #[test]
    fn without_a_length_the_body_runs_to_the_end() {
        let r = parse("HTTP/1.0 200 OK\r\nContent-Type: text/event-stream\r\n\r\nevent: ping\ndata: {}\n\n");
        assert_eq!(r.text().unwrap(), "event: ping\ndata: {}\n\n");
    }

    #[test]
    fn a_post_carries_its_json_and_a_refusal_carries_its_reason() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Server::local(listener.local_addr().unwrap().port());
        let t = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for answer in [
                "HTTP/1.0 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}",
                "HTTP/1.0 400 Bad Request\r\nContent-Length: 18\r\n\r\n{\"error\":\"no fix\"}",
            ] {
                let (mut s, _) = listener.accept().unwrap();
                // Head and body may come in two reads.
                let mut got = Vec::new();
                let mut buf = [0u8; 2048];
                while !got.ends_with(b"}") {
                    let n = s.read(&mut buf).unwrap();
                    got.extend_from_slice(&buf[..n]);
                }
                seen.push(String::from_utf8_lossy(&got).into_owned());
                s.write_all(answer.as_bytes()).unwrap();
            }
            seen
        });
        let ok = post_json(&server, "/api/mavlink/arm", &serde_json::json!({"arm": true})).unwrap();
        assert_eq!(ok["ok"], true);
        let refused = post_json(&server, "/api/mavlink/takeoff", &serde_json::json!({"altitude": 10.0}));
        assert_eq!(refused.unwrap_err(), "no fix");
        let seen = t.join().unwrap();
        assert!(seen[0].starts_with("POST /api/mavlink/arm HTTP/1.1\r\n"));
        assert!(seen[0].contains("Content-Type: application/json\r\n"));
        assert!(seen[0].ends_with("{\"arm\":true}"));
        assert!(seen[1].ends_with("{\"altitude\":10.0}"));
    }

    #[test]
    fn a_truncated_head_is_an_error() {
        assert!(read_response(BufReader::new("HTTP/1.0 200 OK\r\nX: y".as_bytes())).is_err());
        assert!(read_response(BufReader::new("garbage\r\n\r\n".as_bytes())).is_err());
    }
}
