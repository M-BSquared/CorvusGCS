//! The Plugins and About pills (`renderPluginsSection`, `renderAboutSection`
//! and `updatesCard` of `python/src/js/sidenav.js`).

use eframe::egui::{self, Pos2, Rect, Stroke, Vec2};
use serde_json::{json, Value};

use super::model::PluginLine;
use super::{credits, model, Dialog, SettingsPage};
use crate::plugins::store::{Change, Doing, From, Row};
use crate::plugins::Registry;
use crate::ui::form::{self, Form};
use crate::ui::kit::{Button, Variant};
use crate::ui::message::Tone;
use crate::ui::style::{self, Weight};

const PLUGIN_FOLDER_INFO: &str = "One folder per plugin, each with a plugin.json. After copying one in, changing one or deleting one, press Reload plugins.\nEach plugin keeps its settings in its own config.json in there (<id>/config.json), apart from the app's config. Copy that file to the same place on another computer to set it up the same way.\nThe folder's own README.md describes the format, and the plugins that ship with Corvus are worked examples.";

const PLUGIN_UPDATES_INFO: &str = "Checks each plugin of the list against its repository on GitHub once after a start and when you press Refresh list. Only a version that runs in this Corvus GCS counts as an update. Switch off to stay pinned on the installed versions and skip fetching from the release server. Installing from a file still works.";

const UPDATES_INFO: &str = "Compares the running version against the published releases on GitHub and shows a notice when a newer one exists. Nothing is downloaded and nothing is sent about this machine beyond the request itself. The check never runs while the vehicle is armed, and with no internet it fails silently. Corvus never needs the network to fly.";

const STORE_INFO: &str = "Install only what you need. A plugin runs only with the permissions listed under it, loaded from GitHub over HTTPS, the plugin folder beside the program, or a local file. A new plugin starts at once; an update or removal of a running one applies on restart. Plugins run code from outside Corvus GCS and can contain bugs or misuse permissions: check what a plugin may do before installing it.";

impl SettingsPage {
    /// The gear's dialog: a plugin's options, each in force and saved at once.
    pub(super) fn plugin_options(&mut self, ctx: &egui::Context, plugins: &mut Registry, state: &Value) {
        let Some(id) = self.plugin_dialog.clone() else {
            return;
        };
        match plugins.index_of(&id) {
            Some(i) => {
                if plugins.options_dialog(ctx, state, i) {
                    self.plugin_dialog = None;
                }
            }
            None => self.plugin_dialog = None,
        }
    }

    pub(super) fn plugins_tab(&mut self, ui: &mut egui::Ui, f: &mut Form, registry: &mut Registry) {
        registry.store.want(ui.ctx());
        let data = self.want(ui.ctx(), "plugins", "/api/plugins");
        let failed = data.is_none() && self.failed("plugins");
        let plugins: Vec<Value> = model::plugin_rows(
            data.as_ref()
                .and_then(|d| d.get("plugins"))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
            registry,
        );
        let dir = data
            .as_ref()
            .and_then(|d| d.get("user_dir"))
            .and_then(Value::as_str)
            .unwrap_or("~/.corvus/plugins")
            .to_string();
        let rows = registry.store.rows();
        let lines = model::plugin_lines(&rows, &plugins, |id| registry.package_of(id).is_some());
        let (busy, acting) = (registry.store.busy(), registry.store.acting());
        let fetch_on = registry.store.fetch_enabled();
        let looking = registry.store.loading() && fetch_on;
        let waiting = registry.store.waiting_for_download();
        let updates: Vec<String> = rows
            .iter()
            .filter(|r| r.update_available())
            .map(|r| r.id.clone())
            .collect();
        let restart_due = registry.restart_due(&rows);
        let missing = rows
            .iter()
            .any(|r| r.offer.is_none() && r.installed.is_none() && r.later.is_none());
        let problem = registry.store.problem().filter(|_| missing).map(str::to_string);
        let message = registry.store.message().cloned();
        let blocked = self.restart_blocked;
        let plugin_updates = model::flag(&self.cfg, "updates", "plugins", true);
        let msg = self.msgs.get("plugins").cloned();
        let (reloading, opening) = (self.is_busy("plugins_reload"), self.is_busy("plugins_folder"));
        let mut hit = None;
        let mut pressed: Option<(Press, String)> = None;
        let mut list_hit: Option<ListButton> = None;
        let mut restart = false;
        let mut toggled_updates: Option<bool> = None;
        form::section(ui, f, "Plugins", |ui, f| {
            form::card(ui, f, "", |ui, f| {
                form::desc_info(ui, f, STORE_INFO, 1, "storeinfo");
                f.skip(8.0);
                if failed {
                    form::desc(ui, f, "Plugin list unavailable.");
                }
                if restart_due {
                    let text = if blocked {
                        "Changes to running plugins take effect after a restart. Restarting is locked while a vehicle is armed."
                    } else {
                        "Changes to running plugins take effect after a restart."
                    };
                    form::message(ui, f, text, Tone::Warn);
                    f.skip(10.0);
                    let button = Button::new("Restart Corvus GCS", Variant::Primary)
                        .icon("refresh-cw")
                        .enabled(!blocked && !acting);
                    restart = form::actions(ui, f, vec![button]).is_some();
                    f.skip(10.0);
                }
                if let Some((t, ok)) = &message {
                    form::message(ui, f, t, if *ok { Tone::Ok } else { Tone::Warn });
                    f.skip(10.0);
                }
                if !fetch_on {
                    form::desc(
                        ui,
                        f,
                        "Plugin update checks are off. Turn on Check for plugin updates below or install from a file.",
                    );
                    f.skip(8.0);
                } else if let Some(why) = &problem {
                    form::message(
                        ui,
                        f,
                        &format!("Some plugins cannot be downloaded now: {why}."),
                        Tone::Warn,
                    );
                    f.skip(10.0);
                }
                for (i, line) in lines.iter().enumerate() {
                    let id = line.id();
                    let now = Now {
                        running: registry.package_of(id),
                        refused: registry.refused.iter().find(|x| x.id == id).map(|x| x.why.as_str()),
                        doing: registry.store.doing(id),
                        looking,
                        acting,
                        waiting: waiting.iter().any(|w| w == id),
                        preparing: registry.is_preparing(id),
                    };
                    if let Some(press) = plugin_line(ui, f, line, &now, i == 0) {
                        pressed = Some((press, id.to_string()));
                    }
                }
                f.skip(12.0);
                let mut kinds = vec![ListButton::Refresh, ListButton::File];
                let mut buttons = vec![
                    Button::new("Refresh list", Variant::Secondary)
                        .icon("refresh-cw")
                        .enabled(!busy && fetch_on),
                    Button::new("Install from file", Variant::Secondary)
                        .icon("folder-open")
                        .enabled(!acting),
                ];
                if updates.len() > 1 {
                    kinds.insert(0, ListButton::UpdateAll);
                    buttons.insert(
                        0,
                        Button::new("Update all", Variant::Primary)
                            .icon("download")
                            .enabled(!acting),
                    );
                }
                list_hit = form::actions(ui, f, buttons).and_then(|i| kinds.get(i).copied());
                f.skip(18.0);
                toggled_updates = form::switch_field(
                    ui,
                    f,
                    "pluginupdates",
                    form::Switch::new("Check for plugin updates", "", plugin_updates).info(PLUGIN_UPDATES_INFO),
                    style::text_1(),
                    12.0,
                );
                f.skip(8.0);
                form::ruled(ui, f);
                form::field(ui, f, "Plugin folder", PLUGIN_FOLDER_INFO, "", |ui, x, y, w| {
                    let path = style::galley_mono(ui, &dir, 12.0, style::text_2());
                    let buttons = [
                        Button::new("Reload plugins", Variant::Secondary)
                            .icon("refresh-cw")
                            .enabled(!reloading),
                        Button::new("Open plugin folder", Variant::Secondary)
                            .icon("folder-open")
                            .enabled(!opening),
                    ];
                    let bw: f32 = buttons.iter().map(|b| b.width(ui)).sum::<f32>() + 8.0;
                    let bh = buttons[0].height();
                    let wrap = path.size().x + 14.0 + bw > w;
                    let (px, py) = (x, y + 2.0);
                    let g = kit_wrapped_path(ui, &dir, if wrap { w } else { w - bw - 14.0 });
                    let ph = g.size().y;
                    ui.painter().galley(
                        Pos2::new(px, py + if wrap { 0.0 } else { (bh - ph) / 2.0 }),
                        g,
                        style::text_2(),
                    );
                    let (mut bx, by) = if wrap { (x, py + ph + 8.0) } else { (x + w - bw, py) };
                    for (i, b) in buttons.into_iter().enumerate() {
                        let width = b.width(ui);
                        if b.show(
                            ui,
                            Rect::from_min_size(Pos2::new(bx, by), Vec2::new(width, bh)),
                            ("pluginbtn", i),
                        ) {
                            hit = Some(i);
                        }
                        bx += width + 8.0;
                    }
                    if wrap {
                        ph + 8.0 + bh + 2.0
                    } else {
                        bh.max(ph) + 2.0
                    }
                });
                if let Some((t, tone)) = &msg {
                    f.skip(12.0);
                    form::message(ui, f, t, *tone);
                }
            });
        });
        if let Some(v) = toggled_updates {
            self.write(ui.ctx(), json!({ "updates": { "plugins": v } }), true);
            registry.store.set_fetch_enabled(v);
        } else if registry.store.fetch_enabled() != fetch_on {
            registry.store.set_fetch_enabled(fetch_on);
        }
        self.restart_request |= restart;
        match pressed {
            Some((Press::Change, id)) => registry.store.install(&id),
            Some((Press::Remove, id)) => registry.store.remove(&id),
            Some((Press::Gear, id)) => self.plugin_dialog = Some(id),
            None => {}
        }
        match list_hit {
            Some(ListButton::Refresh) => registry.store.refresh(ui.ctx()),
            Some(ListButton::UpdateAll) => updates.iter().for_each(|id| registry.store.install(id)),
            Some(ListButton::File) => {
                let filter = crate::ui::filepicker::Filter {
                    name: "Corvus plugin",
                    extensions: &[corvus_package::EXTENSION],
                };
                if let Some(path) = crate::ui::filepicker::pick_file(PLUGIN_FILE, Some(filter), None) {
                    registry.store.install_file(path);
                }
            }
            None => {}
        }
        match hit {
            Some(0) => {
                self.hush("plugins");
                self.act_get(ui.ctx(), "plugins_reload", "", "/api/plugins");
            }
            Some(1) => {
                self.hush("plugins");
                self.act(ui.ctx(), "plugins_folder", "", "/api/plugins/folder", json!({}));
            }
            _ => {}
        }
    }

    pub(super) fn plugins_done(&mut self, _ctx: &egui::Context, name: &'static str, answer: Result<Value, String>) {
        if name == "plugins_reload" {
            match answer {
                Ok(v) => {
                    let n = v.get("plugins").and_then(Value::as_array).map_or(0, Vec::len);
                    self.say(
                        "plugins",
                        format!("Reloaded. {n} plugin{} loaded.", if n == 1 { "" } else { "s" }),
                        Tone::Ok,
                    );
                    self.res.entry("plugins").or_default().value = Some(v);
                }
                Err(e) => self.say(
                    "plugins",
                    if e.is_empty() {
                        "Could not reload the plugins".to_string()
                    } else {
                        e
                    },
                    Tone::Err,
                ),
            }
            return;
        }
        match answer {
            Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
                let path = v.get("path").and_then(Value::as_str).unwrap_or("the plugin folder");
                self.say("plugins", format!("Opened {path}"), Tone::Ok);
            }
            Ok(v) => {
                let t = match v.get("path").and_then(Value::as_str) {
                    Some(p) => format!("Plugin folder: {p}"),
                    None => "Could not open the folder".to_string(),
                };
                self.say("plugins", t, Tone::Warn);
            }
            Err(e) => self.say(
                "plugins",
                if e.is_empty() {
                    "Could not open the folder".to_string()
                } else {
                    e
                },
                Tone::Err,
            ),
        }
    }

    pub(super) fn about(&mut self, ui: &mut egui::Ui, f: &mut Form) {
        let v = self.res.get("version").and_then(|s| s.value.clone());
        let failed = self.failed("version") && v.is_none();
        let mut credits_open = false;
        form::section(ui, f, "About", |ui, f| {
            form::card(ui, f, "", |ui, f| {
                let get = |k: &str| {
                    v.as_ref()
                        .and_then(|v| v.get(k))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                };
                if failed {
                    form::row(ui, f, "Version", "Unavailable", true);
                } else if v.is_some() {
                    let dash = || "\u{2014}".to_string();
                    form::row(
                        ui,
                        f,
                        "Product",
                        &get("product").unwrap_or_else(|| "Corvus GCS".into()),
                        false,
                    );
                    form::row(ui, f, "Version", &get("version").unwrap_or_else(dash), false);
                    form::row(ui, f, "PX4 Profile", &get("px4_profile").unwrap_or_else(dash), true);
                }
                f.skip(12.0);
                credits_open =
                    form::actions(ui, f, vec![Button::new("Credits", Variant::Secondary).icon("info")]).is_some();
            });
        });
        if credits_open {
            self.want(ui.ctx(), "sources", "/api/tiles/sources");
            self.dialog = Some(Dialog::Credits);
        }
        form::section(ui, f, "Updates", |ui, f| self.updates_card(ui, f));
    }

    fn updates_card(&mut self, ui: &mut egui::Ui, f: &mut Form) {
        let data = self.want(ui.ctx(), "update", "/api/update");
        let enabled = data
            .as_ref()
            .and_then(|d| d.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let busy = self.is_busy("update_check");
        let msg = self.msgs.get("update").cloned().or_else(|| {
            let d = data.as_ref()?;
            let latest = d.get("latest").and_then(Value::as_str).unwrap_or("");
            (enabled && d.get("update_available").and_then(Value::as_bool) == Some(true))
                .then(|| (format!("Version {latest} is available."), Tone::Ok))
                .or_else(|| {
                    self.failed("update")
                        .then(|| ("Update status unavailable.".to_string(), Tone::Warn))
                })
        });
        let mut toggled = None;
        let mut check = false;
        form::card(ui, f, "", |ui, f| {
            toggled = form::switch_field(
                ui,
                f,
                "updatecheck",
                form::Switch::new("Check for updates", "", enabled).info(UPDATES_INFO),
                style::text_1(),
                12.0,
            );
            if let Some(d) = data.as_ref() {
                f.skip(4.0);
                let s = |k: &str| {
                    d.get(k)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                };
                let dash = || "\u{2014}".to_string();
                let available = d.get("update_available").and_then(Value::as_bool) == Some(true);
                let latest = s("latest");
                let mut rows = vec![("Installed", s("current").unwrap_or_else(dash))];
                if available {
                    rows.push(("Available", latest.clone().unwrap_or_else(dash)));
                } else if let Some(l) = latest {
                    rows.push(("Latest release", l));
                }
                let n = rows.len();
                for (i, (k, val)) in rows.iter().enumerate() {
                    form::row(ui, f, k, val, i + 1 == n);
                }
            }
            f.skip(12.0);
            check = form::actions(
                ui,
                f,
                vec![Button::new("Check now", Variant::Secondary)
                    .icon("refresh-cw")
                    .enabled(!busy)],
            )
            .is_some();
            if let Some((t, tone)) = &msg {
                f.skip(10.0);
                form::message(ui, f, t, *tone);
            }
        });
        if let Some(v) = toggled {
            self.write(ui.ctx(), json!({ "updates": { "check": v } }), true);
            if let Some(d) = self.res.get_mut("update").and_then(|s| s.value.as_mut()) {
                d["enabled"] = json!(v);
            }
        }
        if check {
            self.hush("update");
            self.act_get(ui.ctx(), "update_check", "", "/api/update?refresh=1");
        }
    }

    pub(super) fn update_done(&mut self, _ctx: &egui::Context, answer: Result<Value, String>) {
        match answer {
            Ok(v) => {
                let (t, tone) = model::update_verdict(&v);
                self.say("update", t, tone);
                self.res.entry("update").or_default().value = Some(v);
            }
            Err(_) => self.say("update", "Could not reach the release server.", Tone::Warn),
        }
    }

    pub(super) fn credits_dialog(&mut self, ctx: &egui::Context) -> bool {
        let version = self
            .res
            .get("version")
            .and_then(|s| s.value.as_ref())
            .and_then(|v| v.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let tiles = self.res.get("sources").and_then(|s| s.value.clone());
        let failed = self.failed("sources");
        let screen_h = ctx.content_rect().height();
        let mut close = false;
        let closed = crate::ui::modal::show(ctx, "credits", crate::ui::modal::Size::Lg, "Credits", |ui, x, y, w| {
            let h = (screen_h - 220.0).clamp(160.0, 560.0);
            let tiles_ref = if failed { Some(&Value::Null) } else { tiles.as_ref() };
            let bottom = credits::scroll(ui, x, y, w, h, |ui, left, top| {
                credits::draw(ui, left, top, w - 12.0, &version, tiles_ref)
            });
            let (hit, bottom) =
                crate::ui::modal::actions(ui, x, bottom + 16.0, w, vec![Button::new("Close", Variant::Secondary)]);
            close = hit.is_some();
            bottom
        });
        closed || close
    }
}

fn kit_wrapped_path(ui: &egui::Ui, text: &str, w: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_string(),
        egui::TextFormat {
            font_id: style::mono(12.0),
            color: style::text_2(),
            ..Default::default()
        },
    );
    job.wrap.max_width = w;
    job.wrap.break_anywhere = true;
    ui.painter().layout_job(job)
}

/// What was pressed on a plugin's line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Press {
    /// Install or update.
    Change,
    Remove,
    Gear,
}

/// A button under the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListButton {
    UpdateAll,
    Refresh,
    File,
}

enum RowControl<'a> {
    Btn {
        id: (&'static str, &'a str, bool),
        button: Button<'a>,
    },
    Gear {
        id: &'a str,
        tip: String,
    },
}

impl RowControl<'_> {
    fn width(&self, ui: &egui::Ui) -> f32 {
        match self {
            RowControl::Btn { button, .. } => button.width(ui),
            RowControl::Gear { .. } => 28.0,
        }
    }

    fn height(&self) -> f32 {
        match self {
            RowControl::Btn { button, .. } => button.height(),
            RowControl::Gear { .. } => 28.0,
        }
    }
}

/// Paints a plugin row's header: clamped name left, status + evenly spaced controls flush right.
fn paint_row_head<'a>(
    ui: &mut egui::Ui,
    f: &Form,
    top: f32,
    name: &str,
    status: &str,
    controls: Vec<RowControl<'a>>,
) -> (f32, Option<usize>) {
    let head_h = controls.iter().map(RowControl::height).fold(28.0_f32, f32::max);
    let controls_w = if controls.is_empty() {
        0.0
    } else {
        controls.iter().map(|c| c.width(ui)).sum::<f32>() + 8.0 * (controls.len() as f32 - 1.0)
    };
    let controls_x = f.x + f.w - controls_w;
    let status_right = controls_x - if controls.is_empty() { 0.0 } else { 10.0 };
    let o = style::galley_mono(ui, status, 12.0, style::text_3());
    let name_max_w = (status_right - o.size().x - 10.0 - f.x).max(40.0);
    let n = crate::ui::text::clamped(ui, name, 13.0, Weight::W500, style::text_1(), 0.0, name_max_w, 1, None);
    ui.painter()
        .galley(Pos2::new(f.x, top + (head_h - n.size().y) / 2.0), n, style::text_1());
    if status_right - o.size().x > f.x + 24.0 {
        ui.painter().galley(
            Pos2::new(status_right - o.size().x, top + (head_h - o.size().y) / 2.0),
            o,
            style::text_3(),
        );
    }
    let mut hit = None;
    let mut x = controls_x;
    for (idx, ctl) in controls.into_iter().enumerate() {
        let (w, h) = (ctl.width(ui), ctl.height());
        let rect = Rect::from_min_size(Pos2::new(x, top + (head_h - h) / 2.0), Vec2::new(w, h));
        let pressed = match ctl {
            RowControl::Btn { id, button } => button.show(ui, rect, id),
            RowControl::Gear { id, tip } => {
                crate::ui::kit::icon_btn(ui, rect, "settings", &tip, false, ("plugingear", id))
            }
        };
        if pressed {
            hit = Some(idx);
        }
        x += w + 8.0;
    }
    (head_h, hit)
}

const PLUGIN_FILE: &str = "Install a plugin from a file";

/// What is going on with a plugin.
struct Now<'a> {
    /// The checksum of the module it runs from.
    running: Option<&'a str>,
    /// Why the installed one did not load.
    refused: Option<&'a str>,
    /// What is being done for it.
    doing: Option<Doing>,
    /// Where it can be had is still being looked up.
    looking: bool,
    /// Something is being installed or removed.
    acting: bool,
    /// Asked for and not downloaded yet.
    waiting: bool,
    /// Installed, and still being compiled.
    preparing: bool,
}

/// The state of a plugin of the store, on the right of its name.
fn store_state(row: &Row, listed: Option<&Value>, now: &Now) -> String {
    let version = &row.version;
    match (&row.installed, now.running) {
        _ if now.doing.is_some() => match now.doing {
            Some(Doing::Installing(step)) => step.words(),
            Some(Doing::Removing) => "removing\u{2026}".to_string(),
            _ => "waiting\u{2026}".to_string(),
        },
        (None, Some(_)) => "removed, runs until the next start".to_string(),
        (None, None) => match row.offer {
            Some((From::Beside, _)) => format!("{version} \u{b7} on this computer"),
            Some((From::Release, _)) => version.clone(),
            None if now.looking => "looking\u{2026}".to_string(),
            None if now.waiting => "waiting for a download".to_string(),
            None => "not available".to_string(),
        },
        (Some(m), _) if row.update_available() => format!("{} \u{b7} {version} available", m.version),
        (Some(m), Some(sha)) if sha != m.sha256 => format!("{} \u{b7} runs after the next start", m.version),
        (Some(m), Some(_)) => {
            let is = |k: &str| listed.and_then(|p| p.get(k)).and_then(Value::as_bool) == Some(true);
            let tab = if is("in_tab") { " \u{b7} own tab" } else { "" };
            let state = if is("stopped") {
                "stopped after an error"
            } else {
                "installed"
            };
            format!("{} \u{b7} {state}{tab}", m.version)
        }
        (Some(m), None) if now.preparing => format!("{} \u{b7} being prepared", m.version),
        (Some(m), None) => format!("{} \u{b7} not loaded", m.version),
    }
}

/// What stands in the way of a plugin, or of a newer version of it, in sentences.
fn store_notes(row: &Row, refused: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    match (&row.installed, &row.too_new) {
        (Some(m), Some(min)) => out.push(format!("{} needs Corvus GCS {min} or newer.", m.version)),
        (Some(_), None) => out.extend(refused.map(|w| format!("Not loaded: {w}."))),
        (None, _) => out.extend(row.why_not.as_ref().map(|w| format!("Not available: {w}."))),
    }
    if let Some(l) = &row.later {
        out.push(format!("{} needs Corvus GCS {} or newer.", l.version, l.min_corvus));
    }
    out
}

/// One plugin: its name and state, its buttons, what it does and what it may do.
fn plugin_line(ui: &mut egui::Ui, f: &mut Form, line: &PluginLine<'_>, now: &Now, first: bool) -> Option<Press> {
    let id = line.id();
    let of = |k: &str| line.listed.and_then(|p| p.get(k)).and_then(Value::as_str).unwrap_or("");
    let name = match line.row {
        Some(r) => r.name.as_str(),
        None => Some(of("name")).filter(|n| !n.is_empty()).unwrap_or(id),
    };
    let state = match (line.row, line.listed) {
        (Some(r), listed) => store_state(r, listed, now),
        (None, Some(p)) => model::plugin_origin(p),
        (None, None) => String::new(),
    };
    let (mut controls, mut presses) = (Vec::new(), Vec::new());
    if let Some(row) = line.row.filter(|_| now.doing.is_none()) {
        let label = match row.change() {
            Some(Change::Install) => Some("Install"),
            Some(Change::Update) => Some("Update"),
            // Greyed, with the reason under it.
            None => row.installed.is_none().then_some("Install"),
        };
        if let Some(label) = label {
            controls.push(RowControl::Btn {
                id: ("storebtn", id, true),
                button: Button::new(label, Variant::Primary)
                    .small()
                    .enabled(!now.acting && row.change().is_some()),
            });
            presses.push(Press::Change);
        }
        // Cancel takes it off the list of what is downloaded later.
        let label = match row.installed {
            Some(_) => Some("Remove"),
            None => now.waiting.then_some("Cancel"),
        };
        if let Some(label) = label {
            controls.push(RowControl::Btn {
                id: ("storebtn", id, false),
                button: Button::new(label, Variant::Secondary).small().enabled(!now.acting),
            });
            presses.push(Press::Remove);
        }
    }
    if line.listed.and_then(|p| p.get("gear")).and_then(Value::as_bool) == Some(true) {
        controls.push(RowControl::Gear {
            id,
            tip: format!("Settings of {name}"),
        });
        presses.push(Press::Gear);
    }
    let top = f.y + if first { 2.0 } else { 14.0 };
    let (head_h, hit) = paint_row_head(ui, f, top, name, &crate::i18n::tr_joined(&state), controls);
    let mut y = top + head_h;
    let description = line.row.map_or(of("description"), |r| r.description.as_str());
    let mut texts = vec![(description.to_string(), 2)];
    if let Some(row) = line.row {
        texts.extend(crate::plugins::wasm::permissions::line(row).map(|t| (t, 2)));
        texts.extend(store_notes(row, now.refused).into_iter().map(|t| (t, 3)));
    }
    // The whole text opens in a hovercard when it is cut.
    for (i, (text, rows)) in texts.iter().filter(|(t, _)| !t.is_empty()).enumerate() {
        y += 4.0 + form::desc_info_at(ui, f.x, y + 4.0, f.w, text, *rows, ("storedesc", id, i));
    }
    if let Some(Doing::Installing(step)) = now.doing {
        y += 10.0;
        let bar = Rect::from_min_size(Pos2::new(f.x, y), Vec2::new(f.w, 6.0));
        crate::notify::overlay::bar(ui, bar, step.fraction());
        y += 6.0;
    }
    y += 14.0;
    ui.painter().hline(
        egui::Rangef::new(f.x, f.x + f.w),
        y + 0.5,
        Stroke::new(1.0, style::border_soft()),
    );
    f.y = y + 1.0;
    hit.and_then(|i| presses.get(i).copied())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::loader::Installed;
    use crate::plugins::store::Later;

    fn row(installed: Option<&str>, offer: Option<&str>) -> Row {
        Row {
            id: "tak".into(),
            name: "TAK".into(),
            description: "d".into(),
            version: offer.unwrap_or("2.0.0").into(),
            offer: offer.map(|v| (From::Release, format!("sum of {v}"))),
            installed: installed.map(|v| Installed {
                id: "tak".into(),
                version: v.into(),
                sha256: format!("sum of {v}"),
                ..Default::default()
            }),
            permissions: Vec::new(),
            why_not: None,
            too_new: None,
            later: None,
        }
    }

    fn now(running: Option<&str>) -> Now<'_> {
        Now {
            running,
            refused: None,
            doing: None,
            looking: false,
            acting: false,
            waiting: false,
            preparing: false,
        }
    }

    #[test]
    fn a_plugin_too_new_for_this_program_says_what_fits() {
        let mut r = row(Some("2.3.0"), Some("2.0.0"));
        r.too_new = Some("2026.12.08".into());
        assert_eq!(store_state(&r, None, &now(None)), "2.3.0 \u{b7} 2.0.0 available");
        assert_eq!(
            store_notes(&r, Some("it needs a newer one")),
            ["2.3.0 needs Corvus GCS 2026.12.08 or newer."],
            "said once"
        );
        r.offer = None;
        assert_eq!(
            store_state(&r, None, &now(None)),
            "2.3.0 \u{b7} not loaded",
            "nothing is promised that cannot be had"
        );
    }

    #[test]
    fn a_newer_version_for_a_newer_program_is_a_note_and_no_update() {
        let mut r = row(Some("2.0.0"), Some("2.0.0"));
        r.later = Some(Later {
            version: "2.3.0".into(),
            min_corvus: "2026.12.08".into(),
        });
        assert_eq!(
            store_state(&r, None, &now(Some("sum of 2.0.0"))),
            "2.0.0 \u{b7} installed"
        );
        assert_eq!(store_notes(&r, None), ["2.3.0 needs Corvus GCS 2026.12.08 or newer."]);
    }

    #[test]
    fn an_update_and_a_restart_that_is_due_are_told_apart() {
        let r = row(Some("2.0.0"), Some("2.3.0"));
        assert_eq!(
            store_state(&r, None, &now(Some("sum of 2.0.0"))),
            "2.0.0 \u{b7} 2.3.0 available"
        );
        let r = row(Some("2.3.0"), Some("2.3.0"));
        assert_eq!(
            store_state(&r, None, &now(Some("sum of 2.0.0"))),
            "2.3.0 \u{b7} runs after the next start"
        );
    }
}
