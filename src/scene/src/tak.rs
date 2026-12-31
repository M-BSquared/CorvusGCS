//! The other end of a TAK connection: a small server on this computer only,
//! which tells the station about the people and marks of a scene. Nothing of
//! it is ever sent to a network.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

pub const PORT: u16 = 18087;
const AGAIN: Duration = Duration::from_secs(5);

pub struct Tak {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Tak {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn plain(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// One thing on the map as TAK writes it. Without times it is as new as it arrives.
fn event(i: usize, v: &Value) -> String {
    let text = |k: &str, d: &str| plain(v[k].as_str().unwrap_or(d));
    let n = |k: &str| v[k].as_f64().unwrap_or(0.0);
    let kind = text("type", "a-f-G-U-C");
    let points = v["points"].as_array().cloned().unwrap_or_default();
    let (lat, lon) = match points.first() {
        Some(p) => (p[0].as_f64().unwrap_or(0.0), p[1].as_f64().unwrap_or(0.0)),
        None => (n("lat"), n("lon")),
    };
    let mut detail = format!("<contact callsign=\"{}\"/>", text("callsign", ""));
    if v["team"].is_string() {
        detail += &format!(
            "<__group name=\"{}\" role=\"{}\"/><status battery=\"{}\"/><track course=\"{}\" speed=\"{}\"/>",
            text("team", ""),
            text("role", "Team Member"),
            v["battery"].as_f64().unwrap_or(80.0),
            n("course"),
            n("speed")
        );
    }
    if n("radius_m") > 0.0 {
        let r = n("radius_m");
        detail += &format!(
            "<shape><ellipse major=\"{r}\" minor=\"{r}\" angle=\"360\"/></shape><strokeColor value=\"-48571\"/>"
        );
    }
    for (j, p) in points.iter().enumerate() {
        detail += &format!(
            "<link uid=\"scene-{i}-{j}\" type=\"b-m-p-c\" point=\"{},{}\" relation=\"c\"/>",
            p[0], p[1]
        );
    }
    if v["remarks"].is_string() {
        detail += &format!("<remarks>{}</remarks>", text("remarks", ""));
    }
    format!(
        "<event version=\"2.0\" uid=\"scene-{i}\" type=\"{kind}\" how=\"m-g\">\
         <point lat=\"{lat}\" lon=\"{lon}\" hae=\"550\" ce=\"5\" le=\"5\"/><detail>{detail}</detail></event>\n"
    )
}

/// Tells every station that connects about `list`, again and again.
pub fn start(list: &[Value]) -> Result<Tak, String> {
    let listener = TcpListener::bind(("127.0.0.1", PORT)).map_err(|e| format!("port {PORT}: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let all: String = list.iter().enumerate().map(|(i, v)| event(i, v)).collect();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::spawn(move || {
        let mut stations: Vec<TcpStream> = Vec::new();
        let mut told = Instant::now();
        while !flag.load(Ordering::SeqCst) {
            if let Ok((mut c, _)) = listener.accept() {
                let ready = c
                    .set_nonblocking(false)
                    .and_then(|()| c.set_write_timeout(Some(Duration::from_secs(1))));
                if ready.is_ok() && c.write_all(all.as_bytes()).is_ok() {
                    stations.push(c);
                }
            }
            if told.elapsed() >= AGAIN {
                told = Instant::now();
                stations.retain_mut(|c| c.write_all(all.as_bytes()).is_ok());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    Ok(Tak {
        stop,
        thread: Some(thread),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_contact_and_a_route_are_written() {
        let c = event(
            1,
            &json!({"callsign": "A & B", "lat": 48.0, "lon": 11.0, "team": "Cyan"}),
        );
        assert!(c.contains("callsign=\"A &amp; B\"") && c.contains("lat=\"48\"") && c.contains("name=\"Cyan\""));
        let r = event(
            2,
            &json!({"type": "b-m-r", "callsign": "R", "points": [[48.1, 11.1], [48.2, 11.2]]}),
        );
        assert!(r.contains("point=\"48.2,11.2\"") && r.contains("<point lat=\"48.1\""));
    }
}
