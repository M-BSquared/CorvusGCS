//! The Plugins and About pills (`renderPluginsSection`, `renderAboutSection`
//! and `updatesCard` of `python/src/js/sidenav.js`).

use eframe::egui::{self, Pos2, Rect, Stroke, Vec2};
use serde_json::{json, Value};

use super::{credits, model, Dialog, SettingsPage};
use crate::plugins::store::{Doing, From};
use crate::plugins::Registry;
use crate::ui::form::{self, Form};
use crate::ui::kit::{Button, Variant};
use crate::ui::message::Tone;
use crate::ui::style::{self, Weight};

const PLUGIN_FOLDER_INFO: &str = "One folder per plugin, each with a plugin.json. After copying one in, changing one or deleting one, press Reload plugins.\nEach plugin keeps its settings in its own config.json in there (<id>/config.json), apart from the app's config. Copy that file to the same place on another computer to set it up the same way.\nThe folder's own README.md describes the format, and the plugins that ship with Corvus are worked examples.";

const PLUGIN_UPDATES_INFO: &str = "Checks each installed or listed plugin against its repository on GitHub at start and in the list below. Switch off to stay pinned on the installed versions and skip fetching from the release server. Installing from a file still works.";

const UPDATES_INFO: &str = "Compares the running version against the published releases on GitHub and shows a notice when a newer one exists. Nothing is downloaded and nothing is sent about this machine beyond the request itself. The check never runs while the vehicle is armed, and with no internet it fails silently. Corvus never needs the network to fly.";

const STORE_INFO: &str = "Install only what you need. A plugin runs only with the permissions listed under it, loaded from GitHub over HTTPS, the plugin folder beside the program, or a local file. A new plugin starts at once; an update or removal applies on restart. Plugins run code from outside Corvus GCS and can contain bugs or misuse permissions: check what a plugin may do before installing it.";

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
        let store_rows = registry.store.rows();
        let store_busy = registry.store.busy();
        let fetch_on = registry.store.fetch_enabled();
        let plugin_updates = model::flag(&self.cfg, "updates", "plugins", true);
        let msg = self.msgs.get("plugins").cloned();
        let (reloading, opening) = (self.is_busy("plugins_reload"), self.is_busy("plugins_folder"));
        let mut hit = None;
        let mut gear: Option<String> = None;
        let mut update_plugin: Option<String> = None;
        let mut toggled_updates: Option<bool> = None;
        form::section(ui, f, "Plugins", |ui, f| {
            form::card(ui, f, "", |ui, f| {
                if failed {
                    form::desc(ui, f, "Plugin list unavailable.");
                } else if data.is_none() {
                    form::desc(ui, f, "Loading\u{2026}");
                } else if plugins.is_empty() {
                    form::desc(ui, f, "No plugins installed.");
                }
                for (i, p) in plugins.iter().enumerate() {
                    let id = p.get("id").and_then(Value::as_str).unwrap_or("");
                    let s_row = store_rows.iter().find(|r| r.id == id);
                    let offer_version = s_row.filter(|r| r.update_available()).map(|r| r.version.as_str());
                    let doing = registry.store.doing(id);
                    let restart_ready = s_row.is_some_and(|r| {
                        !r.update_available()
                            && r.installed
                                .as_ref()
                                .is_some_and(|m| registry.package_of(id).is_some_and(|sha| sha != m.sha256))
                    });
                    match plugin_row(
                        ui,
                        f,
                        p,
                        PluginRowState {
                            first: i == 0,
                            offer_version,
                            doing,
                            busy: store_busy,
                            restart_ready,
                        },
                    ) {
                        PluginAction::Gear => gear = Some(id.to_string()),
                        PluginAction::Update => update_plugin = Some(id.to_string()),
                        PluginAction::None => {}
                    }
                }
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
        if let Some(id) = update_plugin {
            registry.store.install(&id);
        }
        self.store_section(ui, f, registry);
        if gear.is_some() {
            self.plugin_dialog = gear;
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

struct PluginRowState<'a> {
    first: bool,
    offer_version: Option<&'a str>,
    doing: Option<Doing>,
    busy: bool,
    restart_ready: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PluginAction {
    None,
    Gear,
    Update,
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

/// One plugin: its name, where it came from, update action, and what it does.
fn plugin_row(ui: &mut egui::Ui, f: &mut Form, p: &Value, state: PluginRowState<'_>) -> PluginAction {
    let id = p.get("id").and_then(Value::as_str).unwrap_or("");
    let name = p
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .or_else(|| (!id.is_empty()).then_some(id))
        .unwrap_or("");
    let cur_version = p.get("version").and_then(Value::as_str).unwrap_or("");
    let raw_status = match (state.doing, state.offer_version, state.restart_ready) {
        (Some(Doing::Installing(step)), _, _) => step.words(),
        (Some(Doing::Removing), _, _) => "removing\u{2026}".to_string(),
        (Some(Doing::Waiting), _, _) => "waiting\u{2026}".to_string(),
        (None, Some(next), _) if !next.is_empty() && next != cur_version => {
            format!("{cur_version} \u{b7} {next} available")
        }
        (None, Some(_), _) => format!("{cur_version} \u{b7} needs an update"),
        (None, None, true) => format!("{cur_version} \u{b7} runs after the next start"),
        (None, None, false) => String::new(),
    };
    let status = if raw_status.is_empty() {
        model::plugin_origin(p)
    } else {
        crate::i18n::tr_joined(&raw_status)
    };
    let mut controls = Vec::new();
    let has_update = state.offer_version.is_some() && state.doing.is_none();
    if has_update {
        controls.push(RowControl::Btn {
            id: ("pluginupd", id, true),
            button: Button::new("Update", Variant::Primary).small().enabled(!state.busy),
        });
    }
    if p.get("gear").and_then(Value::as_bool).unwrap_or(false) {
        controls.push(RowControl::Gear {
            id,
            tip: format!("Settings of {name}"),
        });
    }
    let top = f.y + if state.first { 2.0 } else { 14.0 };
    let (head_h, hit) = paint_row_head(ui, f, top, name, &status, controls);
    let action = match hit {
        Some(0) if has_update => PluginAction::Update,
        Some(_) => PluginAction::Gear,
        None => PluginAction::None,
    };
    let mut y = top + head_h;
    if let Some(d) = p.get("description").and_then(Value::as_str).filter(|d| !d.is_empty()) {
        y += 4.0 + form::desc_info_at(ui, f.x, y + 4.0, f.w, d, 2, ("plugindesc", id));
    }
    if let Some(Doing::Installing(step)) = state.doing {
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
    action
}

const PLUGIN_FILE: &str = "Install a plugin from a file";

impl SettingsPage {
    /// The plugins on offer, each with its Install, Update or Remove button.
    fn store_section(&mut self, ui: &mut egui::Ui, f: &mut Form, registry: &mut Registry) {
        let rows = registry.store.rows();
        let running: Vec<Option<String>> = rows
            .iter()
            .map(|r| registry.package_of(&r.id).map(str::to_string))
            .collect();
        let doing: Vec<Option<Doing>> = rows.iter().map(|r| registry.store.doing(&r.id)).collect();
        let refused: Vec<Option<String>> = rows
            .iter()
            .map(|r| registry.refused.iter().find(|x| x.id == r.id).map(|x| x.why.clone()))
            .collect();
        let missing = rows.iter().any(|r| r.offer.is_none() && r.installed.is_none());
        let updates: Vec<String> = rows
            .iter()
            .filter(|r| r.update_available())
            .map(|r| r.id.clone())
            .collect();
        let waiting = registry.store.waiting_for_download();
        let preparing: Vec<bool> = rows.iter().map(|r| registry.is_preparing(&r.id)).collect();
        let busy = registry.store.busy();
        let fetch_on = registry.store.fetch_enabled();
        let problem = registry.store.problem().map(str::to_string);
        let loading = registry.store.loading();
        let message = registry.store.message().cloned();
        let mut act: Option<(bool, String)> = None;
        let (mut refresh, mut update_all, mut file) = (false, false, false);
        form::section(ui, f, "Available plugins", |ui, f| {
            form::card(ui, f, "", |ui, f| {
                form::desc_info(ui, f, STORE_INFO, 1, "storeinfo");
                f.skip(8.0);
                if !fetch_on {
                    form::desc(
                        ui,
                        f,
                        "Plugin update checks are off. Turn on Check for plugin updates above or install from a file.",
                    );
                    f.skip(8.0);
                } else if let (Some(why), true) = (&problem, missing) {
                    form::message(
                        ui,
                        f,
                        &format!("Some plugins cannot be downloaded now: {why}."),
                        Tone::Warn,
                    );
                    f.skip(10.0);
                }
                for (i, row) in rows.iter().enumerate() {
                    let now = Now {
                        running: running[i].as_deref(),
                        refused: refused[i].as_deref(),
                        doing: doing[i],
                        looking: loading && fetch_on,
                        busy,
                        waiting: row.installed.is_none() && waiting.contains(&row.id),
                        preparing: preparing[i],
                    };
                    if let Some(install) = store_row(ui, f, row, &now, i == 0) {
                        act = Some((install, row.id.clone()));
                    }
                }
                f.skip(12.0);
                let mut x = f.x;
                let mut tall = 0.0_f32;
                let mut buttons = vec![(
                    "storerefresh",
                    Button::new("Refresh list", Variant::Secondary)
                        .icon("refresh-cw")
                        .enabled(!busy && fetch_on),
                )];
                buttons.push((
                    "storefile",
                    Button::new("Install from file", Variant::Secondary)
                        .icon("folder-open")
                        .enabled(!busy),
                ));
                if updates.len() > 1 {
                    buttons.push((
                        "storeupdate",
                        Button::new("Update all", Variant::Primary)
                            .icon("download")
                            .enabled(!busy),
                    ));
                }
                for (id, b) in buttons {
                    let (w, h) = (b.width(ui), b.height());
                    if b.show(ui, Rect::from_min_size(Pos2::new(x, f.y), Vec2::new(w, h)), id) {
                        refresh |= id == "storerefresh";
                        update_all |= id == "storeupdate";
                        file |= id == "storefile";
                    }
                    x += w + 8.0;
                    tall = tall.max(h);
                }
                f.skip(tall + 2.0);
                if let Some((t, ok)) = &message {
                    f.skip(12.0);
                    form::message(ui, f, t, if *ok { Tone::Ok } else { Tone::Warn });
                }
            });
        });
        let ctx = ui.ctx().clone();
        if refresh && fetch_on {
            registry.store.refresh(&ctx);
        }
        if file {
            let filter = crate::ui::filepicker::Filter {
                name: "Corvus plugin",
                extensions: &[corvus_package::EXTENSION],
            };
            if let Some(path) = crate::ui::filepicker::pick_file(PLUGIN_FILE, Some(filter), None) {
                registry.store.install_file(path);
            }
        }
        match act {
            Some((true, id)) => registry.store.install(&id),
            Some((false, id)) => registry.store.remove(&id),
            None => {}
        }
        if update_all {
            for id in updates {
                registry.store.install(&id);
            }
        }
    }
}

/// What is going on with a plugin of the store.
struct Now<'a> {
    /// The checksum of the module it runs from.
    running: Option<&'a str>,
    /// Why the installed one did not load.
    refused: Option<&'a str>,
    /// What is being done for it.
    doing: Option<Doing>,
    /// Where it can be had is still being looked up.
    looking: bool,
    busy: bool,
    /// Asked for and not downloaded yet.
    waiting: bool,
    /// Installed, and still being compiled.
    preparing: bool,
}

/// One plugin of the store. `Some(true)` when Install or Update was pressed, `Some(false)` for Remove.
fn store_row(
    ui: &mut egui::Ui,
    f: &mut Form,
    row: &crate::plugins::store::Row,
    now: &Now,
    first: bool,
) -> Option<bool> {
    let top = f.y + if first { 2.0 } else { 14.0 };
    let busy = now.busy;
    let state = match (&row.installed, now.running) {
        _ if now.doing.is_some() => match now.doing {
            Some(Doing::Installing(step)) => step.words(),
            Some(Doing::Removing) => "removing\u{2026}".to_string(),
            _ => "waiting\u{2026}".to_string(),
        },
        (None, Some(_)) => "removed, runs until the next start".to_string(),
        (None, None) => match row.offer {
            Some((From::Beside, _)) => format!("{} \u{b7} on this computer", row.version),
            Some((From::Release, _)) => row.version.clone(),
            None if now.looking => "looking\u{2026}".to_string(),
            None if now.waiting => "waiting for a download".to_string(),
            None => "not available".to_string(),
        },
        (Some(m), _) if row.update_available() && m.version != row.version => {
            format!("{} \u{b7} {} available", m.version, row.version)
        }
        (Some(m), _) if row.update_available() => format!("{} \u{b7} needs an update", m.version),
        (Some(m), Some(sha)) if sha != m.sha256 => format!("{} \u{b7} runs after the next start", m.version),
        (Some(m), Some(_)) => format!("{} \u{b7} installed", m.version),
        (Some(m), None) if now.preparing => format!("{} \u{b7} being prepared", m.version),
        (Some(m), None) => format!("{} \u{b7} not loaded", m.version),
    };
    let status = crate::i18n::tr_joined(&state);
    let primary = match &row.installed {
        None => Some("Install"),
        Some(_) if row.update_available() => Some("Update"),
        Some(_) => None,
    };
    let mut actions = Vec::new();
    if let Some(label) = primary {
        actions.push(RowControl::Btn {
            id: ("storebtn", &row.id, true),
            button: Button::new(label, Variant::Primary)
                .small()
                .enabled(!busy && row.offer.is_some()),
        });
    }
    if row.installed.is_some() {
        actions.push(RowControl::Btn {
            id: ("storebtn", &row.id, false),
            button: Button::new("Remove", Variant::Secondary).small().enabled(!busy),
        });
    } else if now.waiting && now.doing.is_none() {
        // Takes it off the list of what is downloaded later.
        actions.push(RowControl::Btn {
            id: ("storebtn", &row.id, false),
            button: Button::new("Cancel", Variant::Secondary).small().enabled(!busy),
        });
    }
    let is_install: Vec<bool> = actions
        .iter()
        .map(|a| matches!(a, RowControl::Btn { id: (_, _, install), .. } if *install))
        .collect();
    let (head_h, hit) = paint_row_head(ui, f, top, &row.name, &status, actions);
    let pressed = hit.and_then(|idx| is_install.get(idx).copied());
    let mut y = top + head_h;
    let why = match (&row.installed, now.refused, &row.why_not) {
        (Some(_), Some(w), _) => Some(format!("Not loaded: {w}.")),
        (None, _, Some(w)) => Some(format!("Not available: {w}.")),
        _ => None,
    };
    let may = crate::plugins::wasm::permissions::line(row);
    let description = Some(row.description.as_str()).filter(|d| !d.is_empty());
    // Full permission list opens in a hovercard past 2 lines.
    for (i, (text, lines)) in [(description, 2), (may.as_deref(), 2), (why.as_deref(), 3)]
        .into_iter()
        .filter_map(|(text, lines)| Some((text?, lines)))
        .enumerate()
    {
        y += 4.0 + form::desc_info_at(ui, f.x, y + 4.0, f.w, text, lines, ("storedesc", &row.id, i));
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
    pressed
}
