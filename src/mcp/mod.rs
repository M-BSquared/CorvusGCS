//! This window's half of the MCP server (`python/src/js/mcp.js`).
//!
//! The server runs in the backend, but some of its jobs need a person:
//!
//! * ASKING. A tool the operator set to "ask first" waits for an answer. The
//!   question arrives on the `mcp` event topic and is a dialog here: what the
//!   AI client wants, in its own words, Allow or Refuse. It closes by itself
//!   when the backend gives up waiting, or when another window answered.
//! * THE INDICATOR. While an AI client is connected and may change something,
//!   a pill sits on the map saying so, stronger while the client flies the
//!   vehicle directly. Its Stop takes every permission that changes anything
//!   away at once and puts a vehicle under direct control in hold.
//! * THE LINE. What the server says it did goes to the notification board
//!   when it refused something.
//!
//! PLUGIN TOOLS (`mcpTools`). Every 10 s, and at once when they change, this
//! window tells the backend it is open and which tools its plugins offer; a
//! `call` event addressed to this window is handed to the plugin
//! (`take_calls`) and its answer goes back through `reply`.

pub mod drawings;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2, Rect, Vec2};
use serde_json::{json, Value};

use crate::home::flight::INSET;
use crate::map::rail;
use crate::net::http::{self, Server};
use crate::net::stream::Stream;
use crate::ui::kit::{self, Button, Variant};
use crate::ui::modal::{self, Size};
use crate::ui::style::{self, Weight};
use crate::ui::tip::HoverTr;

/// How far under one pill on the map the next one sits.
pub const PILL_STEP: f32 = 44.0;
const HEARTBEAT: Duration = Duration::from_secs(10);

/// Keeps a pill of `size` whose corner is `at` inside `host`.
fn clamp_into(at: Pos2, size: Vec2, host: Rect) -> Pos2 {
    Pos2::new(
        at.x.min(host.right() - size.x).max(host.left()),
        at.y.min(host.bottom() - size.y).max(host.top()),
    )
}

/// What the pill says.
#[derive(Debug, Clone, PartialEq)]
pub struct Badge {
    pub level: &'static str,
    pub text: String,
}

/// `badgeState`: what the pill says for a status, or None for no pill.
pub fn badge_state(s: &Value) -> Option<Badge> {
    let chat = |k: &str| s.get("assistant").and_then(|a| a.get(k)) == Some(&Value::Bool(true));
    let server = s.get("enabled") == Some(&Value::Bool(true));
    if !server && !chat("on") {
        return None;
    }
    if let Some(c) = s.get("control").filter(|c| c.is_object()) {
        let what = if c.get("kind").and_then(Value::as_str) == Some("manual") {
            "sticks"
        } else {
            "velocity"
        };
        return Some(Badge {
            level: "control",
            text: format!("AI client flying ({what})"),
        });
    }
    if s.get("pending")
        .and_then(Value::as_array)
        .is_some_and(|p| !p.is_empty())
    {
        return Some(Badge {
            level: "ask",
            text: "AI client is asking".into(),
        });
    }
    let client = server && s.get("active") == Some(&Value::Bool(true)) && s.get("writes") == Some(&Value::Bool(true));
    let chatting = chat("on") && chat("active") && chat("writes");
    (client || chatting).then(|| Badge {
        level: "on",
        text: "AI client connected".into(),
    })
}

/// How long a question has to stand before a yes counts.
const READ_TIME: Duration = Duration::from_millis(600);

/// Whether a request is asked in the middle of the screen. Only what is named
/// here goes to the corner, so a permission added later does not by itself.
fn is_important(permission: &str, tool: &str) -> bool {
    match permission {
        "mission" => tool == "start_mission",
        "params_write" | "tak_send" | "tak_setup" | "geofence" | "camera" | "connections" => false,
        "telemetry" | "params_read" | "logs" | "settings_read" | "tak_read" => false,
        "logs_download" | "logs_write" | "settings" | "maps" | "map" | "pages" | "planner" => false,
        _ => true,
    }
}

/// A request waiting for an answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub id: String,
    pub client: String,
    pub what: String,
    pub permission: String,
    /// What a yes that holds for longer takes in; empty when it cannot hold.
    pub covers: String,
    /// The section a yes opens, and the permissions that takes in.
    pub section: Option<(String, Vec<String>)>,
    /// When it refuses itself.
    pub deadline: Instant,
    /// It moves the vehicle or runs something: see `is_important`.
    pub important: bool,
}

impl Question {
    pub fn from_event(e: &Value, now: Instant) -> Option<Question> {
        let id = e.get("id").and_then(Value::as_str).filter(|i| !i.is_empty())?;
        let s = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("");
        let what = if s("summary").is_empty() {
            s("tool")
        } else {
            s("summary")
        };
        let perm = if s("permission_label").is_empty() {
            s("permission")
        } else {
            s("permission_label")
        };
        let secs = e.get("expires_in_s").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
        let section = e.get("section").and_then(|x| {
            let opens = x.get("opens").and_then(Value::as_array).into_iter().flatten();
            let opens = opens.filter_map(Value::as_str).map(str::to_string).collect();
            Some((x.get("label")?.as_str()?.to_string(), opens))
        });
        Some(Question {
            id: id.to_string(),
            client: if s("client").is_empty() {
                "An AI client".into()
            } else {
                s("client").into()
            },
            what: what.to_string(),
            permission: perm.to_string(),
            covers: if e.get("remember") == Some(&Value::Bool(true)) {
                s("covers").to_string()
            } else {
                String::new()
            },
            // A day at most: a Duration cannot hold every number.
            deadline: now + Duration::from_secs_f64(secs.min(86_400.0)),
            // a yes to a section is a yes to more than what is asked for
            important: section.is_some() || is_important(s("permission"), s("tool")),
            section,
        })
    }

    /// "Refused by itself in 12 s."
    pub fn left_text(&self, now: Instant) -> String {
        let s = self.deadline.saturating_duration_since(now).as_secs_f64().round() as u64;
        format!("Refused by itself in {s} s.")
    }

    pub fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }
}

/// What the operator pressed, in the order of the buttons.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Reply {
    Refuse,
    Once,
    Session,
    Always,
}

impl Reply {
    fn body(self, id: &str) -> Value {
        let mut out = json!({"id": id, "allow": self != Reply::Refuse});
        match self {
            Reply::Session => out["remember"] = "session".into(),
            Reply::Always => out["remember"] = "always".into(),
            Reply::Refuse | Reply::Once => {}
        }
        out
    }
}

#[derive(Default)]
struct Shared {
    /// This window's id: a call is for it only when it names it.
    window: String,
    calls: Vec<(String, String, String, Value)>,
    status: Value,
    questions: Vec<Question>,
    notes: Vec<(String, String)>,
    /// A client changed a setting.
    settings: bool,
}

/// The MCP half of the window.
pub struct Mcp {
    server: Server,
    shared: Arc<Mutex<Shared>>,
    stream: Option<Stream>,
    window: String,
    tools: Vec<Value>,
    last_beat: Option<Instant>,
    stopping: bool,
    /// The question on the screen and since when.
    shown: Option<(String, Instant)>,
    stop_answer: Option<crate::net::bg::Pending<Result<Value, String>>>,
    errors: Vec<String>,
    /// Where the operator dragged the pill, from the map's top left corner.
    placed: Option<Vec2>,
}

fn take_event(shared: &Mutex<Shared>, e: &Value) {
    let Ok(mut g) = shared.lock() else { return };
    match e.get("type").and_then(Value::as_str) {
        Some("status") => {
            g.status = e.clone();
            let now = Instant::now();
            let pending: Vec<Question> = e
                .get("pending")
                .and_then(Value::as_array)
                .map(|l| l.iter().filter_map(|q| Question::from_event(q, now)).collect())
                .unwrap_or_default();
            for q in pending {
                if !g.questions.iter().any(|k| k.id == q.id) {
                    g.questions.push(q);
                }
            }
        }
        Some("confirm") => {
            if let Some(q) = Question::from_event(e, Instant::now()) {
                if !g.questions.iter().any(|k| k.id == q.id) {
                    g.questions.push(q);
                }
            }
        }
        Some("confirm_done") => {
            if let Some(id) = e.get("id").and_then(Value::as_str) {
                g.questions.retain(|q| q.id != id);
            }
        }
        Some("call") => {
            let for_us = e.get("window").and_then(Value::as_str) == Some(g.window.as_str());
            let text = |k: &str| e.get(k).and_then(Value::as_str).map(str::to_string);
            if let (true, Some(id), Some(plugin), Some(tool)) = (for_us, text("id"), text("plugin"), text("tool")) {
                g.calls
                    .push((id, plugin, tool, e.get("args").cloned().unwrap_or_else(|| json!({}))));
            }
        }
        Some("log") => {
            let text = e.get("text").and_then(Value::as_str).unwrap_or("");
            // A warning, never a critical: a refused call is news, not an
            // emergency that pins itself over the panel.
            if e.get("notify").and_then(Value::as_bool) == Some(true) && !text.is_empty() {
                g.notes.push(("warning".into(), text.to_string()));
            }
        }
        Some("settings") => g.settings = true,
        // What the client itself has to tell the operator.
        Some("say") => {
            let text = e.get("text").and_then(Value::as_str).unwrap_or("");
            let level = e.get("level").and_then(Value::as_str);
            let level = level.filter(|l| ["warning", "critical"].contains(l)).unwrap_or("info");
            if !text.is_empty() {
                g.notes.push((level.into(), format!("AI: {text}")));
            }
        }
        _ => {}
    }
}

impl Mcp {
    pub fn start(server: Server, ctx: &egui::Context) -> Mcp {
        let window = format!("n{:x}", std::process::id() as u64 * 7919 + 13);
        let shared: Arc<Mutex<Shared>> = Arc::new(Mutex::new(Shared {
            window: window.clone(),
            ..Default::default()
        }));
        let (s, c) = (shared.clone(), ctx.clone());
        let stream = Stream::start(server.clone(), "/api/events?topics=mcp".into(), move |ev| {
            if ev.name == "mcp" {
                if let Ok(v) = serde_json::from_str::<Value>(&ev.data) {
                    take_event(&s, &v);
                    c.request_repaint();
                }
            }
        });
        let (s, srv, c) = (shared.clone(), server.clone(), ctx.clone());
        std::thread::spawn(move || {
            if let Ok(d) = http::get_json(&srv, "/api/mcp") {
                if let Some(st) = d.get("status") {
                    let mut e = st.clone();
                    if let Some(o) = e.as_object_mut() {
                        o.insert("type".into(), json!("status"));
                    }
                    take_event(&s, &e);
                }
            }
            c.request_repaint();
        });
        Mcp {
            server,
            shared,
            stream: Some(stream),
            window,
            tools: Vec::new(),
            last_beat: None,
            stopping: false,
            shown: None,
            stop_answer: None,
            errors: Vec::new(),
            placed: None,
        }
    }

    pub fn badge(&self) -> Option<Badge> {
        self.shared.lock().ok().and_then(|g| badge_state(&g.status))
    }

    /// The plugins' tools as they stand now. A change is announced at once.
    pub fn set_tools(&mut self, tools: Vec<Value>) {
        if tools != self.tools {
            self.tools = tools;
            self.last_beat = None;
        }
    }

    /// The calls an AI client made for this window: `(id, plugin, tool, args)`.
    pub fn take_calls(&mut self) -> Vec<(String, String, String, Value)> {
        self.shared
            .lock()
            .map(|mut g| std::mem::take(&mut g.calls))
            .unwrap_or_default()
    }

    /// A plugin's answer to a call.
    pub fn reply(&self, id: &str, result: Result<Value, String>) {
        let (server, id) = (self.server.clone(), id.to_string());
        std::thread::spawn(move || {
            let body = match result {
                Ok(v) => json!({"id": id, "ok": true, "result": v, "error": null}),
                Err(e) => json!({"id": id, "ok": false, "result": null, "error": e}),
            };
            let _ = http::post_json(&server, "/api/mcp/result", &body);
        });
    }

    /// Whether a client changed a setting since this was last asked.
    pub fn take_settings_changed(&self) -> bool {
        self.shared.lock().is_ok_and(|mut g| std::mem::take(&mut g.settings))
    }

    /// What the server refused, for the board.
    pub fn take_notes(&mut self) -> Vec<(String, String)> {
        let mut out = self
            .shared
            .lock()
            .map(|mut g| std::mem::take(&mut g.notes))
            .unwrap_or_default();
        out.extend(
            std::mem::take(&mut self.errors)
                .into_iter()
                .map(|e| ("critical".to_string(), e)),
        );
        out
    }

    fn answer(&self, id: &str, reply: Reply) {
        let (server, id) = (self.server.clone(), id.to_string());
        std::thread::spawn(move || {
            let _ = http::post_json(&server, "/api/mcp/confirm", &reply.body(&id));
        });
    }

    /// One step: the heartbeat, the dialog, the pill.
    /// `bar` is where the flight bar ends on the map, to the right and below.
    /// Returns whether the pill sits under the bar, where the next one would.
    pub fn show(&mut self, ctx: &egui::Context, host: Option<Rect>, bar: Vec2) -> bool {
        let now = Instant::now();
        let enabled = self
            .shared
            .lock()
            .map(|g| {
                g.status.get("enabled") == Some(&Value::Bool(true))
                    || g.status.pointer("/assistant/on") == Some(&Value::Bool(true))
            })
            .unwrap_or(false);
        if enabled && self.last_beat.is_none_or(|t| now.duration_since(t) >= HEARTBEAT) {
            self.last_beat = Some(now);
            let (server, id, tools) = (self.server.clone(), self.window.clone(), self.tools.clone());
            std::thread::spawn(move || {
                let _ = http::post_json(&server, "/api/mcp/window", &json!({"id": id, "tools": tools}));
            });
        }
        if let Some(r) = self.stop_answer.as_ref().and_then(crate::net::bg::Pending::take) {
            self.stop_answer = None;
            self.stopping = false;
            match r {
                Ok(v) => {
                    if let (Some(st), Ok(mut g)) = (v.get("status"), self.shared.lock()) {
                        g.status = st.clone();
                    }
                }
                Err(e) => self.errors.push(format!("Stop failed: {e}")),
            }
        }
        // The oldest question; one at a time.
        let question = {
            let Ok(mut g) = self.shared.lock() else { return false };
            g.questions.retain(|q| !q.expired(now));
            g.questions.first().cloned()
        };
        if let Some(q) = question {
            self.ask(ctx, &q, now);
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        match (self.badge(), host) {
            (Some(b), Some(host)) => self.pill(ctx, host, bar, &b),
            _ => false,
        }
    }

    fn ask(&mut self, ctx: &egui::Context, q: &Question, now: Instant) {
        let mut hit = None;
        let how = modal::Ask {
            important: q.important,
            // only an answer, or the backend giving up, closes it
            closable: false,
        };
        let size = if q.section.is_some() { Size::Md } else { Size::Row };
        modal::ask(ctx, "mcp-ask", size, "AI client request", how, |ui, x, y, w| {
            let mut y = y;
            let who = kit::wrapped(ui, &format!("{} asks to:", q.client), 12.0, style::text_2(), w);
            ui.painter().galley(Pos2::new(x, y), who.clone(), style::text_2());
            y += who.size().y + 8.0;
            let what = kit::wrapped_weight(ui, &q.what, 14.0, Weight::W600, style::text_1(), w, 1.4);
            ui.painter().galley(Pos2::new(x, y), what.clone(), style::text_1());
            y += what.size().y + 8.0;
            let why = match &q.section {
                Some((section, _)) => format!("Section: {section}. Nothing is sent until you allow it."),
                None => format!("Permission: {}. Nothing is sent until you allow it.", q.permission),
            };
            let why = kit::wrapped(ui, &why, 12.0, style::text_2(), w);
            ui.painter().galley(Pos2::new(x, y), why.clone(), style::text_2());
            y += why.size().y + 8.0;
            let left = kit::wrapped(ui, &q.left_text(now), 12.0, style::text_2(), w);
            ui.painter().galley(Pos2::new(x, y), left.clone(), style::text_2());
            y += left.size().y + 8.0;
            if !q.covers.is_empty() {
                // what else a longer yes lets through stands above the buttons that give it
                ui.painter().hline(x..=x + w, y + 6.0, (1.0, style::border_soft()));
                y += 16.0;
                // one short line; what it lets through shows under the pointer
                let all = match &q.section {
                    Some((_, opens)) if !opens.is_empty() => {
                        let names: Vec<_> = opens.iter().map(|p| crate::i18n::tr(p)).collect();
                        names.join(", ")
                    }
                    Some((section, _)) => section.clone(),
                    None => crate::i18n::tr(&q.permission).to_string(),
                };
                let text = crate::i18n::tr_fmt("Without asking again: all of {permission}", &[("permission", &all)]);
                let line = kit::wrapped(ui, &text, 12.0, style::text_2(), w);
                ui.painter().galley(Pos2::new(x, y), line.clone(), style::text_2());
                let over = Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, line.size().y));
                ui.interact(over, ui.scope_id().with("mcpcovers"), egui::Sense::hover())
                    .on_hover_tr(&q.covers);
                y += line.size().y + 10.0;
            }
            // one row: no, the two longer answers where they are offered, yes
            let mut buttons = vec![Button::new("Refuse", Variant::Secondary).small()];
            let mut replies = vec![Reply::Refuse];
            let by_section = q.section.is_some() && !q.covers.is_empty();
            if by_section {
                buttons.push(
                    Button::new("This time", Variant::Secondary)
                        .small()
                        .key(egui::Key::O, "O")
                        .title("Only this one request"),
                );
                replies.push(Reply::Once);
            } else if !q.covers.is_empty() {
                buttons.push(
                    Button::new("Session", Variant::Secondary)
                        .small()
                        .key(egui::Key::S, "S")
                        .title("Until this program signs off, for AI Chat until Corvus closes"),
                );
                replies.push(Reply::Session);
            }
            if !q.covers.is_empty() {
                buttons.push(
                    Button::new("Always", Variant::Secondary)
                        .small()
                        .key(egui::Key::A, "A")
                        .title("Until you take it back in Settings, Connections, MCP or press Stop on the map"),
                );
                replies.push(Reply::Always);
            }
            if by_section {
                buttons.push(
                    Button::new("Allow section", Variant::Primary)
                        .small()
                        .title("Until this program signs off, for AI Chat until Corvus closes"),
                );
                replies.push(Reply::Session);
            } else {
                buttons.push(Button::new("Allow", Variant::Primary).small());
                replies.push(Reply::Once);
            }
            let (h, bottom) = modal::actions(ui, x, y + 8.0, w, buttons);
            hit = h.and_then(|i| replies.get(i).copied());
            bottom
        });
        if self.shown.as_ref().is_none_or(|(id, _)| *id != q.id) {
            self.shown = Some((q.id.clone(), now));
        }
        // The next question comes up under the pointer: the second press of a
        // double click on Allow would answer it unread.
        let unread = self.shown.as_ref().is_some_and(|(_, at)| now - *at < READ_TIME);
        if let Some(reply) = hit.filter(|r| !unread || matches!(r, Reply::Refuse)) {
            self.answer(&q.id, reply);
            if let Ok(mut g) = self.shared.lock() {
                g.questions.retain(|k| k.id != q.id);
            }
        }
    }

    /// `.mcp-badge`: a pill at the top of the map with a dot, the words and
    /// Stop. It can be dragged out of the way.
    fn pill(&mut self, ctx: &egui::Context, host: Rect, bar: Vec2, b: &Badge) -> bool {
        let id = egui::Id::NULL.with("mcp-badge");
        let mut under_bar = false;
        egui::Area::new(id)
            .order(egui::Order::Middle)
            .fixed_pos(host.min)
            .show(ctx, |ui| {
                let g = style::galley(ui, &b.text, 12.0, Weight::W600, style::text_1(), 0.0);
                let stop = Button::new("Stop", Variant::Danger)
                    .icon("octagon-x")
                    .small()
                    .round()
                    .enabled(!self.stopping);
                let (sw, sh) = (stop.width(ui), stop.height());
                let w = 12.0 + 8.0 + 8.0 + g.size().x + 8.0 + sw + 4.0;
                let h = sh + 8.0;
                let size = Vec2::new(w, h);
                // At the very top between the flight bar and the map's own buttons
                // where the pill fits there, else under the bar.
                let left = host.left() + bar.x + 4.0;
                let right = host.right() - rail::top_reserve() - 4.0 - w;
                let clear = left <= right;
                let middle = host.center().x - w / 2.0;
                let home = if clear {
                    Pos2::new(middle.clamp(left, right), host.top() + INSET)
                } else {
                    Pos2::new(middle, host.top() + bar.y + 6.0)
                };
                let at = clamp_into(self.placed.map_or(home, |p| host.min + p), size, host);
                let drag = ui
                    .interact(Rect::from_min_size(at, size), ui.scope_id().with("mcpdrag"), egui::Sense::click_and_drag())
                    .on_hover_cursor(egui::CursorIcon::Grab);
                let at = if drag.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    let at = clamp_into(at + drag.drag_delta(), size, host);
                    self.placed = Some(at - host.min);
                    ui.ctx().request_repaint();
                    at
                } else {
                    at
                };
                under_bar = !clear && self.placed.is_none();
                let r = Rect::from_min_size(at, size);
                let painter = ui.painter().clone();
                let border = if b.level == "control" { style::critical() } else { style::warning() };
                painter.add(crate::ui::card::sheet("mcp-banner", r, 255, style::glass(0.8), border));
                let t = ui.input(|i| i.time) as f32;
                let pulse = if b.level == "on" { 1.0 } else { 0.675 + 0.325 * (t * std::f32::consts::TAU).cos() };
                let dot = if b.level == "control" { style::critical() } else { style::warning() };
                painter.circle_filled(Pos2::new(r.left() + 12.0 + 4.0, r.center().y), 4.0, dot.gamma_multiply(pulse));
                if b.level != "on" {
                    ui.ctx().request_repaint();
                }
                painter.galley(Pos2::new(r.left() + 12.0 + 8.0 + 8.0, r.center().y - g.size().y / 2.0), g, style::text_1());
                let sr = Rect::from_min_size(Pos2::new(r.right() - 4.0 - sw, r.center().y - sh / 2.0), Vec2::new(sw, sh));
                if stop.title("Take every permission that changes the vehicle away from the AI client, and hold a vehicle it flies directly")
                    .show(ui, sr, "mcpstop")
                {
                    self.stopping = true;
                    let s = self.server.clone();
                    self.stop_answer = Some(crate::net::bg::Pending::spawn(ui.ctx(), move || {
                        http::post_json(&s, "/api/mcp/stop", &json!({}))
                    }));
                }
            });
        under_bar
    }

    pub fn shut_down(&mut self) {
        if let Some(mut s) = self.stream.take() {
            s.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dragged_pill_stays_on_the_map() {
        let host = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(400.0, 300.0));
        let size = Vec2::new(200.0, 36.0);
        assert_eq!(clamp_into(Pos2::new(-50.0, 900.0), size, host), Pos2::new(10.0, 284.0));
        assert_eq!(clamp_into(Pos2::new(900.0, 0.0), size, host), Pos2::new(210.0, 20.0));
    }

    #[test]
    fn the_pill_is_dragged_by_its_words() {
        let ctx = egui::Context::default();
        let mut mcp = Mcp::start(Server::local(1), &ctx);
        let host = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        let badge = Badge {
            level: "ask",
            text: "AI client is asking".into(),
        };
        let frame = |mcp: &mut Mcp, bar: Vec2, badge: &Badge, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(host),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                mcp.pill(ui.ctx(), host, bar, badge);
            });
            out.textures_delta.clear();
        };
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // on the words, left of Stop
        let from = Pos2::new(370.0, INSET + 16.0);
        let to = from + Vec2::new(-120.0, 200.0);
        frame(&mut mcp, Vec2::ZERO, &badge, vec![]);
        frame(&mut mcp, Vec2::ZERO, &badge, vec![egui::Event::PointerMoved(from)]);
        frame(&mut mcp, Vec2::ZERO, &badge, vec![press(from, true)]);
        frame(&mut mcp, Vec2::ZERO, &badge, vec![egui::Event::PointerMoved(to)]);
        frame(&mut mcp, Vec2::ZERO, &badge, vec![press(to, false)]);
        frame(&mut mcp, Vec2::ZERO, &badge, vec![]);
        let placed = mcp.placed.expect("dragged");
        // A wider flight bar and longer words leave the pill where it was put.
        let flying = Badge {
            level: "control",
            text: "AI client flying (velocity)".into(),
        };
        frame(&mut mcp, Vec2::new(700.0, 90.0), &flying, vec![]);
        assert_eq!(mcp.placed, Some(placed));
        mcp.shut_down();
    }

    #[test]
    fn the_pill_follows_what_the_client_may_do() {
        assert_eq!(
            badge_state(&json!({"enabled": false, "active": true, "writes": true})),
            None
        );
        assert_eq!(
            badge_state(&json!({"enabled": true, "active": true, "writes": false})),
            None
        );
        assert_eq!(
            badge_state(&json!({"enabled": true, "active": true, "writes": true})),
            Some(Badge {
                level: "on",
                text: "AI client connected".into()
            })
        );
        assert_eq!(
            badge_state(&json!({"enabled": true, "pending": [{"id": "a"}]})),
            Some(Badge {
                level: "ask",
                text: "AI client is asking".into()
            })
        );
        assert_eq!(
            badge_state(&json!({"enabled": true, "control": {"kind": "manual"}, "pending": [{"id": "a"}]})),
            Some(Badge {
                level: "control",
                text: "AI client flying (sticks)".into()
            })
        );
        assert_eq!(
            badge_state(&json!({"enabled": true, "control": {"kind": "velocity"}})).map(|b| b.text),
            Some("AI client flying (velocity)".to_string())
        );
    }

    #[test]
    fn the_pill_follows_the_chat_while_the_server_is_off() {
        let chat = |active: bool, writes: bool| json!({"enabled": false, "active": active, "writes": false, "assistant": {"on": true, "active": active, "writes": writes}});
        assert_eq!(badge_state(&chat(false, true)), None);
        assert_eq!(badge_state(&chat(true, false)), None);
        assert_eq!(badge_state(&chat(true, true)).map(|b| b.level), Some("on"));
        let left = json!({"enabled": false, "active": true, "writes": true, "assistant": {"on": true, "active": false, "writes": true}});
        assert_eq!(badge_state(&left), None, "a client of the server that was switched off");
        let asks = json!({"enabled": false, "assistant": {"on": true}, "pending": [{"id": "a"}]});
        assert_eq!(badge_state(&asks).map(|b| b.level), Some("ask"));
    }

    #[test]
    fn what_the_client_says_reaches_the_board() {
        let shared = Mutex::new(Shared::default());
        take_event(
            &shared,
            &json!({"type": "say", "text": "Look left", "level": "critical"}),
        );
        take_event(&shared, &json!({"type": "say", "text": "Done", "level": "odd"}));
        let g = shared.lock().expect("shared");
        assert_eq!(
            g.notes,
            vec![
                ("critical".to_string(), "AI: Look left".to_string()),
                ("info".to_string(), "AI: Done".to_string())
            ]
        );
    }

    #[test]
    fn a_question_says_who_what_and_how_long() {
        let now = Instant::now();
        let q = Question::from_event(
            &json!({"id": "c1", "client": "OpenCode", "summary": "Arm the vehicle", "tool": "arm", "permission": "arm", "permission_label": "Arm and disarm", "expires_in_s": 30}),
            now,
        )
        .expect("a question");
        assert_eq!(
            (q.client.as_str(), q.what.as_str(), q.permission.as_str()),
            ("OpenCode", "Arm the vehicle", "Arm and disarm")
        );
        assert_eq!(q.left_text(now), "Refused by itself in 30 s.");
        assert!(!q.expired(now) && q.expired(now + Duration::from_secs(31)));
        let bare =
            Question::from_event(&json!({"id": "c2", "tool": "land", "permission": "land"}), now).expect("a question");
        assert_eq!(
            (bare.client.as_str(), bare.what.as_str(), bare.permission.as_str()),
            ("An AI client", "land", "land")
        );
        assert!(Question::from_event(&json!({"tool": "x"}), now).is_none());
        let endless = Question::from_event(&json!({"id": "c3", "expires_in_s": 1e300}), now).expect("a question");
        assert!(!endless.expired(now), "a time no clock can hold is a long one");
    }

    #[test]
    fn what_moves_the_vehicle_is_asked_in_the_middle() {
        for (permission, tool) in [
            ("flight", "takeoff"),
            ("flight", "land"),
            ("arm", "arm"),
            ("mission", "start_mission"),
        ] {
            assert!(is_important(permission, tool), "{tool}");
        }
        assert!(!is_important("mission", "upload_mission"));
        assert!(!is_important("params_write", "set_parameter"));
        assert!(is_important("something_new", "x"), "unknown stays in the middle");
    }

    #[test]
    fn a_question_by_section_says_what_a_yes_opens() {
        let e = json!({"id": "c1", "tool": "plan_mission", "permission": "planner",
                       "section": {"label": "Mission planner", "opens": ["Plan in the mission planner"]}});
        let q = Question::from_event(&e, Instant::now()).expect("a question");
        let (label, opens) = q.section.expect("a section");
        assert_eq!((label.as_str(), opens.len()), ("Mission planner", 1));
        assert!(q.important, "it is read before it opens more than was asked for");
    }

    #[test]
    fn an_answer_says_how_long_it_holds() {
        let e =
            json!({"id": "c1", "tool": "arm", "permission": "arm", "covers": "Disarming in the air stops the motors."});
        let now = Instant::now();
        assert_eq!(Question::from_event(&e, now).map(|q| q.covers), Some(String::new()));
        let mut held = e.clone();
        held["remember"] = json!(true);
        let q = Question::from_event(&held, now).expect("a question");
        assert_eq!(q.covers, "Disarming in the air stops the motors.");
        assert_eq!(Reply::Once.body("c1"), json!({"id": "c1", "allow": true}));
        assert_eq!(Reply::Refuse.body("c1"), json!({"id": "c1", "allow": false}));
        assert_eq!(
            Reply::Always.body("c1"),
            json!({"id": "c1", "allow": true, "remember": "always"})
        );
        assert_eq!(
            Reply::Session.body("c1"),
            json!({"id": "c1", "allow": true, "remember": "session"})
        );
    }

    #[test]
    fn events_keep_the_status_the_questions_and_the_refusals() {
        let shared = Mutex::new(Shared::default());
        take_event(
            &shared,
            &json!({"type": "status", "enabled": true, "pending": [{"id": "a", "tool": "arm"}]}),
        );
        take_event(&shared, &json!({"type": "confirm", "id": "a", "tool": "arm"}));
        take_event(&shared, &json!({"type": "confirm", "id": "b", "tool": "land"}));
        {
            let g = shared.lock().expect("shared");
            assert_eq!(g.questions.len(), 2, "one question is asked once");
            assert_eq!(g.status["enabled"], true);
        }
        take_event(&shared, &json!({"type": "confirm_done", "id": "a"}));
        take_event(&shared, &json!({"type": "log", "text": "refused arm", "notify": true}));
        take_event(&shared, &json!({"type": "log", "text": "just a line"}));
        let g = shared.lock().expect("shared");
        assert_eq!(g.questions.len(), 1);
        assert_eq!(g.notes, vec![("warning".to_string(), "refused arm".to_string())]);
    }
}
