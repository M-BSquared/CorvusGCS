//! A script in the place of a language model, for the pictures with AI Chat: the
//! scene's `script` names the tools it asks for one after another
//! (`{"tool": ..., "args": {...}}`) and what it says at the end
//! (`{"say": ...}`). The tools are the station's own, what they do is real.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Value};

pub const PORT: u16 = 8979;

pub struct Model {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Model {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn start(script: Vec<Value>) -> Result<Model, String> {
    let listener = TcpListener::bind(("127.0.0.1", PORT)).map_err(|e| format!("port {PORT}: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::spawn(move || {
        while !flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((c, _)) => {
                    let _ = answer(c, &script);
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    });
    Ok(Model {
        stop,
        thread: Some(thread),
    })
}

fn call(name: &str, args: Value) -> Value {
    json!({"choices": [{"finish_reason": "tool_calls", "message": {"role": "assistant", "content": "",
        "tool_calls": [{"id": name, "type": "function",
            "function": {"name": name, "arguments": args.to_string()}}]}}]})
}

/// The step after the tools that were answered already.
fn reply(asked: &Value, script: &[Value]) -> Value {
    let answers = asked["messages"].as_array().into_iter().flatten();
    let done = answers.filter(|m| m["role"] == "tool").count();
    let step = script.get(done).unwrap_or(&Value::Null);
    match step["tool"].as_str() {
        Some(name) => call(name, step["args"].clone()),
        None => json!({"choices": [{"finish_reason": "stop",
            "message": {"role": "assistant", "content": step["say"].as_str().unwrap_or("Done.")}}]}),
    }
}

fn answer(conn: TcpStream, script: &[Value]) -> std::io::Result<()> {
    conn.set_nonblocking(false)?;
    conn.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut r = BufReader::new(conn.try_clone()?);
    let (mut first, mut length) = (String::new(), 0usize);
    r.read_line(&mut first)?;
    loop {
        let mut l = String::new();
        if r.read_line(&mut l)? == 0 || l.trim().is_empty() {
            break;
        }
        if let Some(n) = l.to_ascii_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length.min(8 << 20)];
    r.read_exact(&mut body)?;
    let out = if first.starts_with("GET") {
        json!({"data": [{"id": "local-model"}]})
    } else {
        reply(&serde_json::from_slice(&body).unwrap_or(Value::Null), script)
    }
    .to_string();
    let mut conn = conn;
    conn.write_all(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
            out.len()
        )
        .as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_goes_on_with_every_answer() {
        let script = [json!({"tool": "a", "args": {"x": 1}}), json!({"say": "Both."})];
        let first = reply(&json!({"messages": [{"role": "user"}]}), &script);
        assert_eq!(first["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "a");
        let last = reply(&json!({"messages": [{"role": "user"}, {"role": "tool"}]}), &script);
        assert_eq!(last["choices"][0]["message"]["content"], "Both.");
    }
}
