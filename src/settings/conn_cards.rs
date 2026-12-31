//! The Connections pill: the links and vehicles, the saved SSH connections,
//! what Corvus is started with, and the MCP server (`renderVehiclesSection`,
//! `renderSSHSection`, `renderConnectionSection` of `python/src/js/sidenav.js`,
//! `python/src/js/settings-mcp.js`).

use eframe::egui::{self, Pos2, Rect, Stroke, Vec2};
use serde_json::{json, Value};

use super::{model, refused, Dialog, SettingsPage};
use crate::ui::card::{self, Look};
use crate::ui::form::{self, control_h, Form};
use crate::ui::kit::{self, Button, Variant};
use crate::ui::message::Tone;
use crate::ui::pathfield::{Mode, PathField};
use crate::ui::segmented::{self, Opts, Segment};
use crate::ui::style::{self, Weight};

const VEHICLES_HINT: &str = "Forgetting a vehicle takes it off the list and the map until it is heard again. An armed vehicle cannot be forgotten. Rename or recolour one in the Vehicles dialog of the top bar.";
const FLEET_HINT: &str = "One link is one vehicle. A second vehicle needs a radio of its own and a link of its own. Another autopilot heard on a link is ignored.";

const MCP_CHAT_HINT: &str = "The AI Chat plugin uses the station's tools by itself, with no token and while the MCP server is off. The permissions above hold for it too.";
const MCP_CHAT_ASK_HINT: &str = "What is off below is offered to AI Chat all the same, and Corvus asks you each time before anything happens. Off, AI Chat gets only what you switched on. Stop on the map switches this off.";
/// What the operator reads before an AI client may do anything.
const MCP_RISK: &str = "A language model makes mistakes. What you allow here it may do at any moment, also wrongly, up to flying the aircraft. Keep your hands on the controls. You connect an AI client and allow its acts at your own risk.";
const MCP_RISK_SHORT: &str = "A language model makes mistakes. Keep your hands on the controls.";
const MCP_SERVER_HINT: &str = "Lets an AI client such as OpenCode read the vehicle and, as far as you allow it, fly it. Only this computer can connect, and only with its token.";

/// The steps of the slider: what the core calls it, its caption, what it means.
const MCP_STEPS: [(&str, &str, &str); 6] = [
    ("read", "Read only", "The AI client looks, plans and draws on the map. It cannot change anything on the drone, and changes to Corvus itself are asked for."),
    ("every", "Always ask", "Corvus asks you before every single command, even before the AI client only reads something. The strictest step, and the one with the most questions."),
    ("vehicle", "Ask for drone", "Every change to the drone is asked for one by one. For everything else, such as the mission planner or notes on a log, Corvus asks once per section. Reading vehicle data, logs and settings is free."),
    ("sections", "Ask once", "Corvus asks once per section, such as Flight or Mission planner. After your yes the AI client may do everything in that section until it signs off. Reading vehicle data, logs and settings is free."),
    ("all", "Allow all", "Corvus never asks. The AI client may do everything at any moment, up to flying, motors and commands over SSH."),
    ("custom", "Own choice", "You set something yourself under Permissions. A step of the slider replaces it."),
];
const MCP_OWN_ADVICE: &str = "If you use it a lot, make your own choice under Permissions: allow what you need often, and keep being asked for the rest.";
const MCP_ALL_RISK: &str =
    "The AI client may arm, fly, spin motors and run commands over SSH without asking. Stop on the map takes it back.";

/// The levels a permission or a section can have: caption and what it means.
const MCP_LEVELS: [(&str, &str, &str); 4] = [
    ("off", "Off", "The AI client is not even offered it. Only AI Chat may still ask you for it, as long as the switch above is on."),
    ("confirm", "Always ask", "Corvus asks you before every single command."),
    ("section", "Ask once", "Corvus asks the first time. Your yes then holds for everything in the section that is set to Ask once, until the program signs off."),
    ("allow", "Allowed", "The AI client may do it at any moment without asking."),
];

/// What the levels mean, in one line above the sections.
fn mcp_legend(ui: &mut egui::Ui, f: &mut Form) {
    let (mut x, h) = (f.x, 20.0);
    for (id, caption, text) in MCP_LEVELS {
        let g = style::galley(ui, caption, 11.0, Weight::W600, style::text_2(), 0.0);
        let w = g.size().x + 4.0 + 16.0;
        if x > f.x && x + w > f.x + f.w {
            x = f.x;
            f.skip(h);
        }
        ui.painter()
            .galley(Pos2::new(x, f.y + (h - g.size().y) / 2.0), g, style::text_2());
        let at = Pos2::new(x + w - 8.0, f.y + h / 2.0);
        crate::ui::popover::info(ui, at, caption, text, ("mcplegend", id));
        x += w + 16.0;
    }
    f.skip(h);
}

/// What each step is good for, by its name in [`MCP_STEPS`].
const MCP_ADVICE: [(&str, &str); 5] = [
    ("read", "Look at flight data and logs, plan missions"),
    ("every", "Try out a new AI client or model"),
    ("vehicle", "Fly or set up a real drone"),
    ("sections", "Longer work with many commands while you watch"),
    ("all", "Simulation only, never with a real drone"),
];

/// The caption over the slider. Its info icon says which step suits which use.
fn mcp_caption(ui: &mut egui::Ui, f: &mut Form) {
    use crate::i18n::tr;
    let g = style::galley(ui, "Permissions", 12.0, Weight::W400, style::text_1(), 0.0);
    let (w, h) = (g.size().x, 16.0);
    ui.painter()
        .galley(Pos2::new(f.x, f.y + (h - g.size().y) / 2.0), g, style::text_1());
    let name = |id: &str| MCP_STEPS.iter().find(|x| x.0 == id).map_or("", |x| x.1);
    let mut text: Vec<String> = MCP_ADVICE
        .iter()
        .map(|(id, use_)| format!("{}: {}", tr(name(id)), tr(use_)))
        .collect();
    text.push(tr(MCP_OWN_ADVICE).to_string());
    let at = Pos2::new(f.x + w + 14.0, f.y + h / 2.0);
    crate::ui::popover::info(ui, at, "Recommended for", &text.join("\n"), "mcpadvice");
    f.skip(h + 4.0);
}

/// The slider with the words of the step under it. Gives the step it was let go on.
fn mcp_slider(ui: &mut egui::Ui, f: &mut Form, id: &str, preset: &str) -> Option<&'static str> {
    let at = MCP_STEPS.iter().position(|x| x.0 == preset).unwrap_or(0);
    // the last one is where the settings are, never where the slider can be put
    let n = if preset == "custom" {
        MCP_STEPS.len()
    } else {
        MCP_STEPS.len() - 1
    };
    let steps: Vec<String> = MCP_STEPS[..n].iter().map(|x| x.1.to_string()).collect();
    // the captions stand centred under their marks, so the outer ones need room
    let mut inner = Form::new(f.x + 24.0, f.y, f.w - 48.0);
    let hit = form::slider(ui, &mut inner, id, &steps, at);
    // under each caption what its step means, for a look before it is taken
    let thumb = 16.0;
    for (i, (step, caption, text)) in MCP_STEPS[..n].iter().enumerate() {
        let x = inner.x + thumb / 2.0 + (inner.w - thumb) * i as f32 / (n - 1) as f32;
        crate::ui::popover::info(ui, Pos2::new(x, inner.y + 8.0), caption, text, ("mcpstep", id, step));
    }
    f.y = inner.y + 18.0;
    f.skip(6.0);
    let shown = hit.map_or(at, |h| h.0);
    if let Some((name, _, text)) = MCP_STEPS.get(shown) {
        form::note(ui, f, text);
        if *name == "all" {
            f.skip(6.0);
            form::message(ui, f, MCP_ALL_RISK, Tone::Warn);
        }
    }
    let (i, released) = hit?;
    let step = MCP_STEPS.get(i).filter(|x| x.0 != "custom")?;
    released.then_some(step.0)
}

/// The level all of `ids` stand on; `None` where they differ.
fn common_level<'a>(levels: &'a Value, ids: &[&str]) -> Option<&'a str> {
    let first = s(levels, ids.first()?);
    ids.iter().all(|id| s(levels, id) == first).then_some(first)
}

/// One line of the permissions: a caption at `indent` that folds what is under
/// it, and its choices at the right. The label is the words, their size and weight,
/// the indent and what the info icon says (none when empty). Gives the choice pressed.
fn mcp_line(
    ui: &mut egui::Ui,
    f: &mut Form,
    id: &str,
    label: (&str, f32, Weight, f32, &str),
    open: Option<&mut bool>,
    choices: &[&str],
    at: Option<usize>,
) -> Option<usize> {
    let (text, size, weight, indent, info) = label;
    let segs: Vec<Segment> = choices.iter().map(|c| Segment::new(*c)).collect();
    let wide = segmented::width(ui, &segs, &Opts::FILTER);
    let left = f.x + indent + if open.is_some() { 20.0 } else { 0.0 };
    // the choices go under the caption where both do not fit in one line
    let stacked = f.w - indent - 20.0 - wide < 130.0;
    let room = if stacked {
        f.x + f.w - left
    } else {
        f.x + f.w - wide - 12.0 - left
    };
    let room = if info.is_empty() { room } else { room - 22.0 };
    let g = kit::wrapped_weight(ui, text, size, weight, style::text_1(), room, 1.3);
    let strip = 32.0;
    let h = if stacked {
        g.size().y.max(20.0)
    } else {
        g.size().y.max(strip)
    };
    let row = Rect::from_min_size(Pos2::new(f.x + indent, f.y), Vec2::new(left + room - f.x - indent, h));
    if let Some(open) = open {
        let icon = if *open { "chevron-down" } else { "chevron-right" };
        let at = Rect::from_min_size(Pos2::new(row.left(), row.center().y - 7.0), Vec2::splat(14.0));
        crate::ui::icons::paint(ui, icon, at, style::text_3());
        let hit = ui
            .interact(row, ui.scope_id().with(("mcpfold", id)), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if hit.clicked() {
            *open = !*open;
        }
    }
    let ty = row.center().y - g.size().y / 2.0;
    let after = Pos2::new(left + g.size().x + 14.0, row.center().y);
    ui.painter().galley(Pos2::new(left, ty), g, style::text_1());
    if !info.is_empty() {
        crate::ui::popover::info(ui, after, text, info, ("mcpinfo", id));
    }
    let y = if stacked { f.y + h + 2.0 } else { f.y };
    let x = if stacked { left } else { f.x + f.w - wide };
    let (r, hit) = segmented::show(
        ui,
        Pos2::new(x, y),
        &segs,
        at.unwrap_or(usize::MAX),
        &format!("mcplevel {id}"),
        Opts::FILTER,
    );
    f.y = r.bottom().max(f.y + h);
    f.skip(0.0);
    hit.filter(|i| Some(*i) != at)
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn list(v: Option<&Value>, key: &str) -> Vec<Value> {
    v.and_then(|d| d.get(key))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// The commands a permission of the catalog opens.
fn tools_of(p: &Value) -> Vec<&str> {
    let tools = p.get("tools").and_then(Value::as_array).into_iter().flatten();
    tools.filter_map(Value::as_str).collect()
}

/// One section of the permissions: its own line, and under it, once opened, its
/// permissions and their commands. Gives what was changed.
fn mcp_section(ui: &mut egui::Ui, f: &mut Form, sec: &Value, d: &Value, catalog: &[Value]) -> Vec<Value> {
    let mut save = Vec::new();
    let id = s(sec, "id");
    let levels = d.get("levels").unwrap_or(&Value::Null);
    let own = d.pointer("/settings/tools").unwrap_or(&Value::Null);
    let ids: Vec<&str> = sec
        .get("permissions")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let captions = MCP_LEVELS.map(|l| l.1);
    let place = |level: Option<&str>| MCP_LEVELS.iter().position(|l| Some(l.0) == level);
    let fold = |ui: &egui::Ui, name: &str, at_first: bool| {
        let key = egui::Id::unique(("mcp-open", name));
        (key, ui.ctx().data(|m| m.get_temp::<bool>(key)).unwrap_or(at_first))
    };
    // A command set on its own must not hide behind what its permission says.
    let apart = |tools: &[&str]| tools.iter().any(|t| !s(own, t).is_empty());
    let of_section = catalog.iter().filter(|p| ids.contains(&s(p, "id")));
    let mixed = of_section.map(tools_of).any(|t| apart(&t));
    f.skip(6.0);
    ui.painter().hline(
        egui::Rangef::new(f.x, f.x + f.w),
        f.y + 0.5,
        Stroke::new(1.0, style::border_soft()),
    );
    f.skip(7.0);
    let (key, mut open) = fold(ui, id, mixed);
    let label = (s(sec, "label"), 12.0, Weight::W600, 0.0, s(sec, "hint"));
    let at = place(common_level(levels, &ids).filter(|_| !mixed));
    if let Some(i) = mcp_line(ui, f, id, label, Some(&mut open), &captions, at) {
        let to: serde_json::Map<String, Value> = ids.iter().map(|p| (p.to_string(), MCP_LEVELS[i].0.into())).collect();
        save.push(json!({"levels": to}));
    }
    ui.ctx().data_mut(|m| m.insert_temp(key, open));
    if !open {
        return save;
    }
    for p in catalog.iter().filter(|p| ids.contains(&s(p, "id"))) {
        let id = s(p, "id");
        let tools = tools_of(p);
        f.skip(8.0);
        let name = format!("permission {id}");
        let (key, mut open) = fold(ui, &name, apart(&tools));
        let label = (s(p, "label"), 12.0, Weight::W400, 20.0, s(p, "hint"));
        let folds = (!tools.is_empty()).then_some(&mut open);
        if let Some(i) = mcp_line(ui, f, &name, label, folds, &captions, place(Some(s(levels, id)))) {
            save.push(json!({"levels": {id: MCP_LEVELS[i].0}}));
        }
        ui.ctx().data_mut(|m| m.insert_temp(key, open));
        for tool in tools.iter().filter(|_| open) {
            f.skip(4.0);
            let title = d.get("titles").map_or("", |t| s(t, tool));
            let label = (title, 11.0, Weight::W400, 40.0, "");
            // the first choice is the permission's own
            let choices = [
                ("", "As above"),
                ("off", "Off"),
                ("confirm", "Always ask"),
                ("allow", "Allowed"),
            ];
            let at = choices.iter().position(|c| c.0 == s(own, tool));
            if let Some(i) = mcp_line(ui, f, tool, label, None, &choices.map(|c| c.1), at) {
                let to = Some(choices[i].0).filter(|c| !c.is_empty());
                save.push(json!({"tools": {*tool: to}}));
            }
        }
    }
    save
}

/// The link's state colour (`updateLinkRow`): connected is healthy, a link on
/// its way is a warning, anything else is off.
pub(super) fn link_level(status: &str) -> &'static str {
    match status {
        "connected" => "healthy",
        "degraded" | "connecting" | "reconnecting" => "warning",
        _ => "off",
    }
}

impl SettingsPage {
    pub(super) fn connections_tab(&mut self, ui: &mut egui::Ui, f: &mut Form) {
        form::section(ui, f, "Vehicles", |ui, f| {
            self.links_card(ui, f);
            self.vehicles_card(ui, f);
        });
        form::section(ui, f, "SSH Connections", |ui, f| self.ssh_card(ui, f));
        form::section(ui, f, "Connection", |ui, f| {
            form::card(ui, f, "", |ui, f| {
                let mav = self
                    .cfg
                    .get("mavlink_connection")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("\u{2014}")
                    .to_string();
                let port = self
                    .cfg
                    .get("http_port")
                    .filter(|p| !p.is_null())
                    .map_or("\u{2014}".to_string(), |p| p.to_string());
                form::row(ui, f, "MAVLink", &mav, false);
                form::row(ui, f, "HTTP Port", &port, true);
            });
        });
        self.mcp_card(ui, f);
    }

    fn links_card(&mut self, ui: &mut egui::Ui, f: &mut Form) {
        let fleet = self.live(ui.ctx(), "fleet", "/api/fleet", 2.0);
        let links = list(fleet.as_ref(), "links");
        let active = fleet
            .as_ref()
            .and_then(|d| d.get("active_link"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let msg = self.msgs.get("links").cloned();
        let mut remove: Option<String> = None;
        let mut open = false;
        form::card(ui, f, "Links", |ui, f| {
            for (i, l) in links.iter().enumerate() {
                if i > 0 {
                    f.skip(8.0);
                }
                let h = 35.0;
                let r = f.rect(h);
                let on = s(l, "id") == active;
                card::paint(
                    ui.painter(),
                    r,
                    Look::custom(
                        style::glass(0.82),
                        if on { style::accent() } else { style::tint(0.09) },
                        style::RADIUS,
                    ),
                );
                let color = match link_level(s(l, "status")) {
                    "healthy" => style::healthy(),
                    "warning" => style::warning(),
                    _ => style::text_3(),
                };
                kit::dot(
                    ui.painter(),
                    Pos2::new(r.left() + 12.0 + 3.5, r.center().y),
                    color,
                    link_level(s(l, "status")) != "off",
                );
                let label = style::galley(ui, s(l, "label"), 12.0, Weight::W600, style::text_1(), 0.0);
                let lx = r.left() + 12.0 + 7.0 + 8.0;
                ui.painter().galley(
                    Pos2::new(lx, r.center().y - label.size().y / 2.0),
                    label.clone(),
                    style::text_1(),
                );
                let count = if l.get("vehicles").and_then(Value::as_f64).unwrap_or(0.0) > 0.0 {
                    "1 vehicle"
                } else {
                    "No vehicle yet"
                };
                let c = style::galley(ui, count, 11.0, Weight::W400, style::text_3(), 0.0);
                let primary = l.get("primary").and_then(Value::as_bool).unwrap_or(false);
                let right = r.right() - 12.0 - if primary { 0.0 } else { 20.0 + 8.0 };
                ui.painter().galley(
                    Pos2::new(right - c.size().x, r.center().y - c.size().y / 2.0),
                    c.clone(),
                    style::text_3(),
                );
                let conn_x = lx + label.size().x + 8.0;
                let conn = style::galley_mono(ui, s(l, "connection"), 12.0, style::text_2());
                let clip = Rect::from_min_max(
                    Pos2::new(conn_x, r.top()),
                    Pos2::new(right - c.size().x - 8.0, r.bottom()),
                );
                ui.painter_at(clip).galley(
                    Pos2::new(conn_x, r.center().y - conn.size().y / 2.0),
                    conn,
                    style::text_2(),
                );
                if !primary
                    && kit::icon_btn(
                        ui,
                        Rect::from_center_size(Pos2::new(r.right() - 12.0 - 10.0, r.center().y), Vec2::splat(20.0)),
                        "x",
                        "Close this link",
                        false,
                        ("closelink", s(l, "id")),
                    )
                {
                    remove = Some(s(l, "id").to_string());
                }
                f.y = r.bottom();
            }
            if !links.is_empty() {
                f.skip(8.0);
            }
            form::note(ui, f, FLEET_HINT);
            f.skip(8.0);
            let busy = self.is_busy("fleet_add");
            let bw = {
                let b = Button::new("Open link", Variant::Primary).icon("plus").small();
                b.width(ui)
            };
            let y = f.y;
            let r = Rect::from_min_size(Pos2::new(f.x, y), Vec2::new(f.w - bw - 8.0, control_h()));
            let buf = self.texts.entry("fleet_conn").or_default();
            let resp = crate::ui::field::TextField::new(buf)
                .hint("serial:/dev/ttyUSB1:57600 or udpin:0.0.0.0:14560")
                .mono(true)
                .pad(11.0, 11.0)
                .show(ui, r, "fleetconn");
            let b = Button::new("Open link", Variant::Primary)
                .icon("plus")
                .small()
                .enabled(!busy);
            let bh = b.height();
            let go = b.show(
                ui,
                Rect::from_min_size(
                    Pos2::new(r.right() + 8.0, y + (control_h() - bh) / 2.0),
                    Vec2::new(bw, bh),
                ),
                "openlink",
            );
            open = go || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            f.y = y + control_h();
            if let Some((t, tone)) = &msg {
                f.skip(8.0);
                form::message(ui, f, t, *tone);
            }
        });
        if let Some(id) = remove {
            self.hush("links");
            self.act(
                ui.ctx(),
                "fleet_remove",
                &id,
                "/api/fleet/links/remove",
                json!({"id": id}),
            );
        }
        if open {
            let conn = self.text("fleet_conn").trim().to_string();
            if !conn.is_empty() {
                self.hush("links");
                self.act(
                    ui.ctx(),
                    "fleet_add",
                    "",
                    "/api/fleet/links/add",
                    json!({"connection": conn}),
                );
            }
        }
    }

    /// The vehicles the station has heard, one row each: its colour, name,
    /// state and link, and a button to forget it. The Vehicles dialog of the
    /// top bar renames and recolours; this is where one is taken off the list.
    fn vehicles_card(&mut self, ui: &mut egui::Ui, f: &mut Form) {
        let fleet = self.live(ui.ctx(), "fleet", "/api/fleet", 2.0);
        let vehicles = list(fleet.as_ref(), "vehicles");
        let msg = self.msgs.get("vehicles").cloned();
        let mut forget: Option<String> = None;
        form::card(ui, f, "Known vehicles", |ui, f| {
            if vehicles.is_empty() {
                form::desc(ui, f, "No vehicle has been heard yet.");
            }
            for (i, v) in vehicles.iter().enumerate() {
                if i > 0 {
                    f.skip(8.0);
                }
                let r = f.rect(35.0);
                let active = v.get("active").and_then(Value::as_bool).unwrap_or(false);
                let stale = v.get("stale").and_then(Value::as_bool).unwrap_or(false);
                let armed = v.get("armed").and_then(Value::as_bool).unwrap_or(false);
                card::paint(
                    ui.painter(),
                    r,
                    Look::custom(
                        style::glass(0.82),
                        if active { style::accent() } else { style::tint(0.09) },
                        style::RADIUS,
                    ),
                );
                let swatch = crate::fleet::parse_hex(s(v, "color")).unwrap_or_else(style::vehicle);
                ui.painter()
                    .circle_filled(Pos2::new(r.left() + 12.0 + 6.0, r.center().y), 6.0, swatch);
                let name = style::galley(ui, s(v, "name"), 12.0, Weight::W600, style::text_1(), 0.0);
                let lx = r.left() + 12.0 + 12.0 + 8.0;
                ui.painter().galley(
                    Pos2::new(lx, r.center().y - name.size().y / 2.0),
                    name.clone(),
                    style::text_1(),
                );
                let state = if stale {
                    "Lost"
                } else if armed {
                    "Armed"
                } else {
                    "Disarmed"
                };
                let detail = format!("{} \u{b7} {}", crate::i18n::tr(state), s(v, "link_label"));
                let d = style::galley(ui, &detail, 11.0, Weight::W400, style::text_3(), 0.0);
                let right = r.right() - 12.0 - 20.0 - 8.0;
                ui.painter().galley(
                    Pos2::new(right - d.size().x, r.center().y - d.size().y / 2.0),
                    d,
                    style::text_3(),
                );
                if kit::icon_btn(
                    ui,
                    Rect::from_center_size(Pos2::new(r.right() - 12.0 - 10.0, r.center().y), Vec2::splat(20.0)),
                    "x",
                    "Forget this vehicle",
                    false,
                    ("forgetvehicle", s(v, "id")),
                ) {
                    forget = Some(s(v, "id").to_string());
                }
                f.y = r.bottom();
            }
            f.skip(8.0);
            form::note(ui, f, VEHICLES_HINT);
            if let Some((t, tone)) = &msg {
                f.skip(8.0);
                form::message(ui, f, t, *tone);
            }
        });
        if let Some(id) = forget {
            self.hush("vehicles");
            self.act(
                ui.ctx(),
                "vehicle_remove",
                &id,
                "/api/fleet/vehicle/remove",
                json!({"id": id}),
            );
        }
    }

    pub(super) fn fleet_done(&mut self, ctx: &egui::Context, name: &'static str, answer: Result<Value, String>) {
        match refused(&answer, "The link could not be opened.") {
            Some(e) => self.fail(if name == "vehicle_remove" { "vehicles" } else { "links" }, &e),
            None => {
                if name == "fleet_add" {
                    self.texts.remove("fleet_conn");
                }
                self.res.remove("fleet");
                self.get(ctx, "fleet", "/api/fleet");
            }
        }
    }

    fn ssh_card(&mut self, ui: &mut egui::Ui, f: &mut Form) {
        let data = self.want(ui.ctx(), "ssh", "/api/ssh/connections");
        let failed = data.is_none() && self.failed("ssh");
        let conns = list(data.as_ref(), "connections");
        let msg = self.msgs.get("ssh").cloned();
        let mut connect: Option<Value> = None;
        let mut edit: Option<Value> = None;
        let mut remove: Option<String> = None;
        let mut add = false;
        form::card(ui, f, "", |ui, f| {
            if failed {
                form::desc(ui, f, "Could not load SSH connections.");
                return;
            }
            if data.is_none() {
                form::desc(ui, f, "Loading\u{2026}");
                return;
            }
            if conns.is_empty() {
                form::desc(ui, f, "No saved SSH connections. Click + to add one.");
            }
            for (i, c) in conns.iter().enumerate() {
                let line = style::galley(ui, &model::ssh_line(c), 12.0, Weight::W400, style::text_1(), 0.0);
                let top = f.y + 9.0;
                let h = 28.0;
                let name = s(c, "name");
                let mut x = f.x + f.w - 28.0;
                if kit::icon_btn(
                    ui,
                    Rect::from_min_size(Pos2::new(x, top), Vec2::splat(28.0)),
                    "trash-2",
                    &format!("Remove {name}"),
                    false,
                    ("sshrm", i),
                ) {
                    remove = Some(name.to_string());
                }
                x -= 34.0;
                if kit::icon_btn(
                    ui,
                    Rect::from_min_size(Pos2::new(x, top), Vec2::splat(28.0)),
                    "pencil",
                    &format!("Edit {name}"),
                    false,
                    ("sshedit", i),
                ) {
                    edit = Some(c.clone());
                }
                let b = Button::new("CONNECT", Variant::Primary).small();
                let bw = b.width(ui);
                x -= 6.0 + bw;
                let bh = b.height();
                if b.show(
                    ui,
                    Rect::from_min_size(Pos2::new(x, top + (h - bh) / 2.0), Vec2::new(bw, bh)),
                    ("sshconnect", i),
                ) {
                    connect = Some(c.clone());
                }
                let clip = Rect::from_min_max(Pos2::new(f.x, top), Pos2::new(x - 10.0, top + h));
                ui.painter_at(clip)
                    .galley(Pos2::new(f.x, top + (h - line.size().y) / 2.0), line, style::text_1());
                f.y = top + h + 9.0;
                if i + 1 < conns.len() {
                    ui.painter().hline(
                        egui::Rangef::new(f.x, f.x + f.w),
                        f.y + 0.5,
                        Stroke::new(1.0, style::border()),
                    );
                    f.y += 1.0;
                }
            }
            f.skip(10.0);
            let b = Button::new("ADD CONNECTION", Variant::Secondary).icon("plus");
            add = form::block_button(ui, f, b, "sshadd");
            if let Some((t, tone)) = &msg {
                f.skip(10.0);
                form::message(ui, f, t, *tone);
            }
        });
        if let Some(c) = connect {
            self.hush("ssh");
            self.ssh_request = Some(c);
            self.say("ssh", "Connecting in the SSH tab\u{2026}", Tone::Plain);
        }
        if let Some(c) = edit {
            for (k, key) in [
                ("ssh_name", "name"),
                ("ssh_host", "host"),
                ("ssh_user", "username"),
                ("ssh_key", "key_path"),
            ] {
                *self.text(k) = s(&c, key).to_string();
            }
            *self.text("ssh_port") = c
                .get("port")
                .map_or("22".to_string(), |p| p.to_string().trim_matches('"').to_string());
            self.text("ssh_password").clear();
            self.hush("ssh_dialog");
            self.dialog = Some(Dialog::Ssh {
                original: Some(s(&c, "name").to_string()),
            });
        }
        if add {
            for k in ["ssh_name", "ssh_host", "ssh_user", "ssh_key", "ssh_password"] {
                self.text(k).clear();
            }
            *self.text("ssh_port") = "22".into();
            self.hush("ssh_dialog");
            self.dialog = Some(Dialog::Ssh { original: None });
        }
        if let Some(name) = remove {
            self.dialog = Some(Dialog::SshRemove { name });
        }
    }

    pub(super) fn ssh_done(
        &mut self,
        ctx: &egui::Context,
        name: &'static str,
        _arg: &str,
        answer: Result<Value, String>,
    ) {
        let fallback = if name == "ssh_remove" {
            "Could not remove the connection."
        } else {
            "Could not save the connection."
        };
        match refused(&answer, fallback) {
            Some(e) => self.fail("ssh_dialog", &e),
            None => {
                self.dialog = None;
                self.res.remove("ssh");
                self.get(ctx, "ssh", "/api/ssh/connections");
            }
        }
    }

    pub(super) fn ssh_dialogs(&mut self, ctx: &egui::Context) -> bool {
        let msg = self.msgs.get("ssh_dialog").cloned();
        match self.dialog.as_ref() {
            Some(Dialog::Ssh { original }) => {
                let original = original.clone();
                let (mut go, mut close) = (false, false);
                let busy = self.is_busy("ssh_save");
                let t = &mut self.texts;
                let mut take = |k: &'static str| t.remove(k).unwrap_or_default();
                let (mut name, mut host, mut port, mut user, mut password, mut key) = (
                    take("ssh_name"),
                    take("ssh_host"),
                    take("ssh_port"),
                    take("ssh_user"),
                    take("ssh_password"),
                    take("ssh_key"),
                );
                let title = if original.is_some() {
                    "Edit SSH connection"
                } else {
                    "Add SSH connection"
                };
                let closed =
                    crate::ui::modal::show(ctx, "sshdialog", crate::ui::modal::Size::Md, title, |ui, x, y, w| {
                        let mut f = Form::new(x, y, w);
                        form::input(ui, &mut f, "Name", "", "", &mut name, "drone", false, false, "sshname");
                        f.skip(10.0);
                        form::input(
                            ui,
                            &mut f,
                            "Host",
                            "",
                            "",
                            &mut host,
                            "192.168.1.20",
                            true,
                            false,
                            "sshhost",
                        );
                        f.skip(10.0);
                        form::input(ui, &mut f, "Port", "", "", &mut port, "22", true, false, "sshport");
                        f.skip(10.0);
                        form::input(ui, &mut f, "Username", "", "", &mut user, "pi", false, false, "sshuser");
                        f.skip(10.0);
                        let hint = if original.is_some() {
                            "Leave empty to keep the saved password."
                        } else {
                            ""
                        };
                        form::input(
                            ui,
                            &mut f,
                            "Password",
                            "",
                            hint,
                            &mut password,
                            "",
                            false,
                            true,
                            "sshpassword",
                        );
                        f.skip(10.0);
                        form::path(
                            ui,
                            &mut f,
                            "Key file",
                            "",
                            "Optional. A private key file, on the machine running Corvus.",
                            &PathField::new(Mode::File(None), "Private key")
                                .placeholder("No key file chosen")
                                .optional()
                                .backend()
                                .opens_in("~/.ssh"),
                            &mut key,
                            "sshkey",
                        );
                        if let Some((m, tone)) = &msg {
                            f.skip(10.0);
                            form::message(ui, &mut f, m, *tone);
                        }
                        f.skip(18.0);
                        let (hit, bottom) = crate::ui::modal::actions(
                            ui,
                            f.x,
                            f.y,
                            f.w,
                            vec![
                                Button::new("CANCEL", Variant::Secondary),
                                Button::new("SAVE", Variant::Primary).icon("save").enabled(!busy),
                            ],
                        );
                        match hit {
                            Some(0) => close = true,
                            Some(1) => go = true,
                            _ => {}
                        }
                        bottom
                    });
                self.texts.insert("ssh_name", name.clone());
                self.texts.insert("ssh_host", host.clone());
                self.texts.insert("ssh_port", port.clone());
                self.texts.insert("ssh_user", user.clone());
                self.texts.insert("ssh_password", password.clone());
                self.texts.insert("ssh_key", key.clone());
                if go {
                    let port_n = port.trim().parse::<u32>().ok().filter(|p| (1..=65535).contains(p));
                    if name.trim().is_empty() {
                        self.fail("ssh_dialog", "Enter a name.");
                    } else if host.trim().is_empty() {
                        self.fail("ssh_dialog", "Enter a host.");
                    } else if port_n.is_none() {
                        self.fail("ssh_dialog", "The port is a number from 1 to 65535.");
                    } else {
                        self.hush("ssh_dialog");
                        let mut body = json!({
                            "name": name.trim(), "host": host.trim(), "port": port_n,
                            "username": user.trim(), "key_path": key.trim(),
                        });
                        if !password.is_empty() || original.is_none() {
                            body["password"] = json!(password);
                        }
                        if let Some(o) = &original {
                            body["original_name"] = json!(o);
                        }
                        self.act(ctx, "ssh_save", "", "/api/ssh/connections", body);
                    }
                }
                closed || close
            }
            Some(Dialog::SshRemove { name }) => {
                let name = name.clone();
                let (mut go, mut close) = (false, false);
                let closed = crate::ui::modal::ask(
                    ctx,
                    "sshremove",
                    crate::ui::modal::Size::Sm,
                    "Remove connection",
                    crate::ui::modal::Ask::CORNER,
                    |ui, x, y, w| {
                        let mut f = Form::new(x, y, w);
                        form::note(ui, &mut f, &format!("Remove connection {name}?"));
                        if let Some((m, tone)) = &msg {
                            f.skip(10.0);
                            form::message(ui, &mut f, m, *tone);
                        }
                        f.skip(18.0);
                        let (hit, bottom) = crate::ui::modal::actions(
                            ui,
                            f.x,
                            f.y,
                            f.w,
                            vec![
                                Button::new("CANCEL", Variant::Secondary),
                                Button::new("REMOVE", Variant::Danger).icon("trash-2"),
                            ],
                        );
                        match hit {
                            Some(0) => close = true,
                            Some(1) => go = true,
                            _ => {}
                        }
                        bottom
                    },
                );
                if go {
                    self.hush("ssh_dialog");
                    self.act(
                        ctx,
                        "ssh_remove",
                        "",
                        "/api/ssh/connections/remove",
                        json!({"name": name}),
                    );
                }
                closed || close
            }
            _ => false,
        }
    }

    // ---- the MCP server ----

    fn mcp_card(&mut self, ui: &mut egui::Ui, f: &mut Form) {
        let data = self.live(ui.ctx(), "mcp", "/api/mcp", 2.0);
        form::section(ui, f, "MCP server", |ui, f| {
            let Some(d) = data.as_ref() else {
                let t = if self.failed("mcp") {
                    "Could not read the MCP settings."
                } else {
                    "Reading the MCP settings\u{2026}"
                };
                form::card(ui, f, "", |ui, f| form::desc(ui, f, t));
                return;
            };
            let settings = d.get("settings").cloned().unwrap_or(Value::Null);
            let on = settings.get("enabled").and_then(Value::as_bool).unwrap_or(false);
            let catalog = list(Some(d), "catalog");
            let status = d.get("status").cloned().unwrap_or(Value::Null);
            let mut perms = false;
            let mut connect = false;
            let mut toggled = None;
            let mut chat_toggled = None;
            let mut preset = None;
            let chat = settings.get("assistant").and_then(Value::as_bool).unwrap_or(false);
            form::card(ui, f, "", |ui, f| {
                form::message(ui, f, MCP_RISK_SHORT, Tone::Warn);
                f.skip(10.0);
                toggled = form::switch_field(
                    ui,
                    f,
                    "mcpserver",
                    form::Switch::new("MCP server", MCP_SERVER_HINT, on).info(MCP_RISK),
                    style::text_1(),
                    12.0,
                );
                f.skip(6.0);
                let who = kit::wrapped_weight(
                    ui,
                    &model::clients_line(&status),
                    12.0,
                    Weight::W400,
                    style::text_2(),
                    f.w,
                    1.21,
                );
                let h = who.size().y;
                ui.painter().galley(Pos2::new(f.x, f.y), who, style::text_2());
                f.y += h;
                if on {
                    f.skip(10.0);
                    let button = Button::new("Connect an AI client", Variant::Secondary)
                        .icon("plug")
                        .small();
                    connect = form::actions(ui, f, vec![button]).is_some();
                }
                f.skip(12.0);
                form::ruled(ui, f);
                mcp_caption(ui, f);
                form::note(ui, f, "They hold for every AI client and for AI Chat.");
                f.skip(12.0);
                preset = mcp_slider(ui, f, "mcpstep", s(d, "preset"));
                f.skip(8.0);
                let sum = kit::wrapped_weight(
                    ui,
                    &model::permission_summary(d.get("levels").unwrap_or(&Value::Null), &catalog),
                    12.0,
                    Weight::W400,
                    style::text_2(),
                    f.w,
                    1.21,
                );
                let h = sum.size().y;
                ui.painter().galley(Pos2::new(f.x, f.y), sum, style::text_2());
                f.y += h + 10.0;
                let button = Button::new("Permissions", Variant::Secondary).icon("shield").small();
                perms = form::actions(ui, f, vec![button]).is_some();
                if let Some((t, tone)) = self.msgs.get("mcp").cloned() {
                    f.skip(10.0);
                    form::message(ui, f, &t, tone);
                }
                f.skip(12.0);
                form::ruled(ui, f);
                chat_toggled = form::switch(ui, f, "mcpchat", "AI Chat", MCP_CHAT_HINT, chat);
            });
            if let Some(v) = toggled {
                self.hush("mcp");
                self.act(ui.ctx(), "mcp_save", "", "/api/mcp/settings", json!({"enabled": v}));
            }
            if let Some(v) = chat_toggled {
                self.hush("mcp");
                self.act(ui.ctx(), "mcp_save", "", "/api/mcp/settings", json!({"assistant": v}));
            }
            if let Some(v) = preset {
                self.hush("mcp");
                self.act(ui.ctx(), "mcp_save", "", "/api/mcp/settings", json!({"preset": v}));
            }
            if perms {
                self.dialog = Some(Dialog::McpPerms);
            }
            if connect {
                self.hush("mcp_dialog");
                self.dialog = Some(Dialog::McpConnect { shown: false });
            }
        });
    }

    pub(super) fn mcp_done(&mut self, ctx: &egui::Context, name: &'static str, answer: Result<Value, String>) {
        if let Some(e) = refused(&answer, "Not saved.") {
            self.fail("mcp", &e);
            self.res.remove("mcp");
            self.get(ctx, "mcp", "/api/mcp");
            return;
        }
        let v = answer.unwrap_or(Value::Null);
        if let Some(d) = self.res.get_mut("mcp").and_then(|s| s.value.as_mut()) {
            if name == "mcp_token" {
                d["token"] = v.get("token").cloned().unwrap_or(Value::Null);
            } else {
                d["settings"] = v.get("settings").cloned().unwrap_or(Value::Null);
                d["status"] = v.get("status").cloned().unwrap_or(Value::Null);
                for key in ["grants", "preset", "levels"] {
                    d[key] = v.get(key).cloned().unwrap_or(Value::Null);
                }
            }
        }
        if name == "mcp_token" {
            self.say(
                "mcp_dialog",
                "New token made. Give it to your clients again.",
                Tone::Plain,
            );
        }
    }

    pub(super) fn mcp_dialogs(&mut self, ctx: &egui::Context) -> bool {
        let Some(d) = self.res.get("mcp").and_then(|s| s.value.clone()) else {
            return true;
        };
        let settings = d.get("settings").cloned().unwrap_or(Value::Null);
        let catalog = list(Some(&d), "catalog");
        let grants = list(Some(&d), "grants");
        let mut save: Vec<Value> = Vec::new();
        let mut close = false;
        match self.dialog.as_ref() {
            Some(Dialog::McpPerms) => {
                let on = |path: &[&str]| {
                    let mut cur = &settings;
                    for p in path {
                        cur = cur.get(*p).unwrap_or(&Value::Null);
                    }
                    cur.as_bool().unwrap_or(false)
                };
                let closed = crate::ui::modal::show(
                    ctx,
                    "mcpperms",
                    crate::ui::modal::Size::Lg,
                    "MCP permissions",
                    |ui, x, y, w| {
                        let mut f = Form::new(x, y, w);
                        if let Some(v) = mcp_slider(ui, &mut f, "mcpstepall", s(&d, "preset")) {
                            save.push(json!({"preset": v}));
                        }
                        f.skip(14.0);
                        if let Some(v) = form::switch(
                        ui,
                        &mut f,
                        "mcpfleet",
                        "Other vehicles of the fleet",
                        "Off, the AI client acts only on the vehicle you fly. On, it can name any vehicle Corvus hears.",
                        on(&["fleet"]),
                    ) {
                        save.push(json!({"fleet": v}));
                    }
                        f.skip(10.0);
                        if let Some(v) = form::switch(
                            ui,
                            &mut f,
                            "mcpchatask",
                            "Ask me for what AI Chat may not do",
                            MCP_CHAT_ASK_HINT,
                            on(&["assistant_ask"]),
                        ) {
                            save.push(json!({"assistant_ask": v}));
                        }
                        f.skip(10.0);
                        mcp_legend(ui, &mut f);
                        let sections = list(Some(&d), "sections");
                        for group in list(Some(&d), "groups") {
                            f.skip(18.0);
                            let label = s(&group, "label");
                            let g = style::galley(ui, label, 13.0, Weight::W600, style::text_1(), 0.0);
                            let (gw, h) = (g.size().x, g.size().y);
                            ui.painter().galley(f.rect(h).min, g, style::text_1());
                            let at = Pos2::new(f.x + gw + 14.0, f.y + h / 2.0);
                            let id = ("mcpgroup", s(&group, "id"));
                            crate::ui::popover::info(ui, at, label, s(&group, "hint"), id);
                            f.skip(h);
                            for sec in sections.iter().filter(|x| s(x, "group") == s(&group, "id")) {
                                save.extend(mcp_section(ui, &mut f, sec, &d, &catalog));
                            }
                        }
                        f.skip(14.0);
                        let t = style::galley(ui, "Plugin tools", 11.0, Weight::W600, style::text_1(), 0.0);
                        let th = t.size().y;
                        ui.painter().galley(f.rect(th).min, t, style::text_1());
                        f.y += th + 6.0;
                        for text in [
                        "No plugin offers tools right now. A plugin's tools are listed here while Corvus is open, the server is on, and the plugin allows them in its own settings (Settings, Plugins).",
                        "Plugin tools also need the section Plugin tools above.",
                    ] {
                        let g = kit::wrapped_weight(ui, text, 12.0, Weight::W400, style::text_2(), f.w, 1.5);
                        let h = g.size().y;
                        ui.painter().galley(f.rect(h).min, g, style::text_2());
                        f.y += h + 6.0;
                    }
                        f.skip(14.0);
                        let t = style::galley(ui, "Allowed without asking", 11.0, Weight::W600, style::text_1(), 0.0);
                        let th = t.size().y;
                        ui.painter().galley(f.rect(th).min, t, style::text_1());
                        f.y += th + 6.0;
                        let text = if grants.is_empty() {
                            "Nothing. When an AI client asks, Always and Session put it here."
                        } else {
                            "What you allowed a program when it asked. Remove it and Corvus asks again. Stop on the map removes all of it."
                        };
                        let g = kit::wrapped_weight(ui, text, 12.0, Weight::W400, style::text_2(), f.w, 1.5);
                        let h = g.size().y;
                        ui.painter().galley(f.rect(h).min, g, style::text_2());
                        f.y += h + 6.0;
                        for (i, g) in grants.iter().enumerate() {
                            let r = f.rect(32.0);
                            let always = g.get("always").and_then(Value::as_bool) == Some(true);
                            let until = if always { "Always" } else { "This session" };
                            let name = s(g, "name");
                            // a client's own name stays as it is
                            let name = if s(g, "program") == "assistant" {
                                crate::i18n::tr(name)
                            } else {
                                name.into()
                            };
                            let line = format!(
                                "{name} \u{b7} {} \u{b7} {}",
                                crate::i18n::tr(s(g, "label")),
                                crate::i18n::tr(until)
                            );
                            let t = style::galley(ui, &line, 12.0, Weight::W400, style::text_1(), 0.0);
                            let clip = Rect::from_min_max(r.min, Pos2::new(r.right() - 34.0, r.bottom()));
                            ui.painter_at(clip).galley(
                                Pos2::new(r.left(), r.center().y - t.size().y / 2.0),
                                t,
                                style::text_1(),
                            );
                            let at = Rect::from_min_size(Pos2::new(r.right() - 28.0, r.top() + 2.0), Vec2::splat(28.0));
                            if kit::icon_btn(ui, at, "x", "Ask again", false, ("mcpgrant", i)) {
                                save.push(json!({"forget": {"program": s(g, "program"), "grant": s(g, "grant")}}));
                            }
                            f.y = r.bottom();
                        }
                        f.skip(12.0);
                        let (hit, bottom) =
                            crate::ui::modal::actions(ui, f.x, f.y, f.w, vec![Button::new("Done", Variant::Primary)]);
                        close = hit.is_some();
                        bottom
                    },
                );
                close |= closed;
            }
            Some(Dialog::McpConnect { shown }) => {
                let shown = *shown;
                let token = s(&d, "token").to_string();
                let url = s(&d, "url").to_string();
                let local = d.get("local").and_then(Value::as_bool).unwrap_or(false);
                let msg = self.msgs.get("mcp_dialog").cloned();
                let mut flip = false;
                let mut copy: Option<String> = None;
                let mut renew = false;
                let closed = crate::ui::modal::show(
                    ctx,
                    "mcpconnect",
                    crate::ui::modal::Size::Lg,
                    "Connect an AI client",
                    |ui, x, y, w| {
                        let mut f = Form::new(x, y, w);
                        let mut url_buf = url.clone();
                        form::field(
                        ui,
                        &mut f,
                        "Address",
                        "",
                        "The port is the one Corvus runs on. If Corvus has to move to another port, the address changes with it.",
                        |ui, x, y, w| {
                            let r = Rect::from_min_size(Pos2::new(x, y), Vec2::new(w - 36.0, control_h()));
                            crate::ui::field::TextField::new(&mut url_buf).mono(true).pad(11.0, 11.0).show(ui, r, "mcpurl");
                            if kit::icon_btn(ui, Rect::from_min_size(Pos2::new(x + w - 28.0, y + 2.0), Vec2::splat(28.0)), "copy", "Copy the address", false, "mcpcopyurl") {
                                copy = Some(url.clone());
                            }
                            control_h()
                        },
                    );
                        f.skip(10.0);
                        if local {
                            let mut tok = if shown { token.clone() } else { "\u{2022}".repeat(24) };
                            form::field(
                            ui,
                            &mut f,
                            "Token",
                            "",
                            "Like a password for the MCP server. It is kept in its own file, never in a settings export.",
                            |ui, x, y, w| {
                                let r = Rect::from_min_size(Pos2::new(x, y), Vec2::new(w - 3.0 * 34.0, control_h()));
                                crate::ui::field::TextField::new(&mut tok).mono(true).pad(11.0, 11.0).show(ui, r, "mcptoken");
                                let mut bx = r.right() + 6.0;
                                for (icon, title, which) in [
                                    (if shown { "eye-off" } else { "eye" }, if shown { "Hide the token" } else { "Show the token" }, 0),
                                    ("copy", "Copy the token", 1),
                                    ("refresh-cw", "Make a new token. Clients holding the old one are refused from now on.", 2),
                                ] {
                                    if kit::icon_btn(ui, Rect::from_min_size(Pos2::new(bx, y + 2.0), Vec2::splat(28.0)), icon, title, false, ("mcptok", which)) {
                                        match which {
                                            0 => flip = true,
                                            1 => copy = Some(token.clone()),
                                            _ => renew = true,
                                        }
                                    }
                                    bx += 34.0;
                                }
                                control_h()
                            },
                        );
                        } else {
                            form::desc(ui, &mut f, "The token is shown only on the computer Corvus runs on.");
                        }
                        f.skip(12.0);
                        for t in [
                        "1. Switch on what the client may do, under Permissions.",
                        "2. Put this in opencode.json in your project folder, or in ~/.config/opencode/opencode.json for every project:",
                    ] {
                        let g = kit::wrapped_weight(ui, t, 11.0, Weight::W400, style::text_2(), f.w, 1.45);
                        let h = g.size().y;
                        ui.painter().galley(f.rect(h).min, g, style::text_2());
                        f.y += h + 4.0;
                    }
                        let cfg = model::opencode_config(&url, if shown { &token } else { "<token>" });
                        let g = style::galley_mono(ui, &cfg, 11.0, style::text_2());
                        let ch = g.size().y + 20.0;
                        let r = f.rect(ch);
                        card::paint(ui.painter(), r, Look::Well);
                        ui.painter().galley(r.min + Vec2::new(10.0, 10.0), g, style::text_2());
                        f.y = r.bottom() + 8.0;
                        if form::actions(
                            ui,
                            &mut f,
                            vec![Button::new("Copy for OpenCode", Variant::Secondary)
                                .icon("copy")
                                .small()],
                        )
                        .is_some()
                        {
                            copy = Some(model::opencode_config(&url, &token));
                        }
                        f.skip(8.0);
                        for t in [
                        "3. Start OpenCode in that folder and ask, for example, what the battery says. Run /mcp in OpenCode to see that corvus is connected.",
                        "Any other client that speaks MCP over HTTP (Streamable HTTP) takes the same address with the header Authorization: Bearer and the token.",
                        "These switches decide what the client may do through MCP. A client that may also run commands on this computer could reach Corvus another way, so allow those commands only where you trust it.",
                    ] {
                        let g = kit::wrapped_weight(ui, t, 11.0, Weight::W400, style::text_2(), f.w, 1.45);
                        let h = g.size().y;
                        ui.painter().galley(f.rect(h).min, g, style::text_2());
                        f.y += h + 8.0;
                    }
                        if let Some((m, tone)) = &msg {
                            form::message(ui, &mut f, m, *tone);
                        }
                        f.skip(12.0);
                        let (hit, bottom) =
                            crate::ui::modal::actions(ui, f.x, f.y, f.w, vec![Button::new("Done", Variant::Primary)]);
                        close = hit.is_some();
                        bottom
                    },
                );
                close |= closed;
                if flip {
                    self.dialog = Some(Dialog::McpConnect { shown: !shown });
                }
                if let Some(text) = copy {
                    ctx.copy_text(text);
                    self.say("mcp_dialog", "Copied to the clipboard.", Tone::Plain);
                }
                if renew {
                    self.act(ctx, "mcp_token", "", "/api/mcp/token", json!({}));
                }
            }
            _ => return false,
        }
        for patch in save {
            self.act(ctx, "mcp_save", "", "/api/mcp/settings", patch);
        }
        close
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_levels_of_a_section_are_one_or_mixed() {
        let levels = json!({"arm": "confirm", "flight": "confirm", "goto": "off"});
        assert_eq!(common_level(&levels, &["arm", "flight"]), Some("confirm"));
        assert_eq!(common_level(&levels, &["arm", "goto"]), None);
        assert_eq!(common_level(&levels, &[]), None);
    }

    #[test]
    fn every_step_of_the_slider_says_what_it_is_good_for() {
        assert_eq!(MCP_ADVICE.map(|a| a.0), corvus_core::mcp::settings::PRESETS);
    }

    #[test]
    fn the_slider_knows_every_step_of_the_core() {
        let steps: Vec<&str> = MCP_STEPS.iter().map(|x| x.0).filter(|x| *x != "custom").collect();
        assert_eq!(steps, corvus_core::mcp::settings::PRESETS);
    }

    #[test]
    fn a_link_row_takes_the_colour_of_its_state() {
        assert_eq!(link_level("connected"), "healthy");
        for s in ["degraded", "connecting", "reconnecting"] {
            assert_eq!(link_level(s), "warning");
        }
        assert_eq!(link_level("disconnected"), "off");
        assert_eq!(link_level(""), "off");
    }
}
