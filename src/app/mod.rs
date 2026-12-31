//! The window, laid out as index.html lays out `.app`: the top bar, and
//! under it `.body` with the left rail, the page (the map with the flight
//! bar, HUD and map controls over it on HOME) and the right panel.

pub mod nav;
pub mod popout;
pub mod relaunch;
pub mod responsive;
pub mod scene;
pub mod soak;
pub mod touch;
pub mod vibrancy;

use std::process::ExitCode;
use std::sync::OnceLock;

use eframe::egui;
use serde_json::Value;

use crate::analysis::AnalysisPage;
use crate::app::nav::Page;
use crate::data::telemetry::Telemetry;
use crate::data::units::Units;
use crate::home::flight::FlightBar;
use crate::home::hud::Hud;
use crate::home::{topbar, topbar_cards};
use crate::logs::LogsPage;
use crate::map::rail::MapRail;
use crate::map::Map;
use crate::mission::MissionPage;
use crate::net::http::{self, Server};
use crate::notify::Board;
use crate::panel::Panel;
use crate::plugins::Registry;
use crate::settings::{self, SettingsPage};
use crate::setup::geofence;
use crate::setup::SetupPage;
use crate::ui::{fonts, style};

/// The mark ships in two cuts (themes.css `--logo-mark`): black for the
/// light themes, white for the dark ones.
static LOGO_FOR_LIGHT: &[u8] = include_bytes!("../../assets/CorvusGCS_logo_inverted.png");
static LOGO_FOR_DARK: &[u8] = include_bytes!("../../assets/CorvusGCS_logo.png");

struct App {
    server: Server,
    control: crate::control::Control,
    welcome: crate::welcome::Welcome,
    caps: crate::data::capabilities::Cache,
    mcp: crate::mcp::Mcp,
    /// The config, asked for again after an AI client changed a setting.
    config_again: Option<crate::net::bg::Pending<Result<Value, String>>>,
    /// The map sources, asked for again after Settings changed them.
    sources_again: Option<crate::net::bg::Pending<Result<Value, String>>>,
    drawings: crate::mcp::drawings::Drawings,
    update: crate::update::Update,
    updates_on: bool,
    plugin_updates_on: bool,
    plugin_updates_checked: bool,
    started_s: Option<f64>,
    topbar_hidden: Vec<&'static str>,
    rangefinder: bool,
    rangefinder_asked: bool,
    rangefinder_retry: f64,
    rangefinder_failed: std::sync::Arc<std::sync::Mutex<bool>>,
    fleet: crate::fleet::Fleet,
    fleet_dialog: crate::fleet::dialog::Dialog,
    board: Board,
    /// Where the open notification board ended last frame.
    board_bottom: Option<f32>,
    telemetry: Telemetry,
    units: Units,
    top_speeds: topbar_cards::TopSpeeds,
    checklist: crate::setup::checklist::Checklist,
    touch: touch::Touch,
    shot_sent: bool,
    /// The staging of a picture, when there is one, and the map it frames.
    scene: Option<scene::Scene>,
    scene_map: egui::Vec2,
    broken_frames: u32,
    soak: soak::Soak,
    click_stage: u32,
    map: Map,
    hud: Hud,
    flight: FlightBar,
    logo: egui::ImageSource<'static>,
    company: crate::home::company::CompanyLogo,
    page: Page,
    setup: SetupPage,
    first_setup: crate::setup::firstsetup_watch::Prompt,
    settings: SettingsPage,
    logs: LogsPage,
    analysis: AnalysisPage,
    mission: MissionPage,
    mission_page: bool,
    panel: Panel,
    /// Pictures and videos a plugin asked to show.
    media: crate::media::MediaCards,
    rail: MapRail,
    plugins: Registry,
}

/// The id a dock ties the window to its launcher entry by: `corvus-gcs`, as the
/// AppImage's desktop entry names it, or `CORVUS_APP_ID` (the source checkout's
/// `corvus-gcs-dev`, which `run.sh` sets).
fn app_id() -> String {
    std::env::var("CORVUS_APP_ID")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "corvus-gcs".to_string())
}

/// The mark for the theme in force; the uri carries the cut so a theme
/// switch loads the other one.
fn logo_source() -> egui::ImageSource<'static> {
    let dark = style::is_dark();
    egui::ImageSource::Bytes {
        uri: format!("bytes://corvus-logo-{}.png", if dark { "dark" } else { "light" }).into(),
        bytes: if dark { LOGO_FOR_DARK } else { LOGO_FOR_LIGHT }.into(),
    }
}

/// The window icon where the platform takes one from the window (Linux, and
/// Windows when run bare); the bundles carry their own.
fn window_icon() -> egui::IconData {
    image::load_from_memory(LOGO_FOR_DARK).map_or_else(
        |_| egui::IconData::default(),
        |img| {
            let img = img.to_rgba8();
            egui::IconData {
                width: img.width(),
                height: img.height(),
                rgba: img.into_raw(),
            }
        },
    )
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

impl App {
    /// What the Settings page changed that the rest of the window reads from
    /// the config: theme, size, units, the Mission entry, the distance tool,
    /// the side panel's tabs, the base layer.
    /// Puts what a config names in force: theme, size, units, the Mission
    /// entry, the tabs, the controls, the HUD.
    fn apply_effects(&mut self, ctx: &egui::Context, e: settings::Effects) {
        crate::i18n::set_language(&e.language);
        style::set_theme(e.theme);
        style::apply(ctx);
        self.logo = logo_source();
        self.company.set(ctx, &e.company_logo, e.company_logo_rev);
        if !e.base_layer.is_empty() && self.map.has_layer(&e.base_layer) {
            self.map.set_source(ctx, &e.base_layer);
        }
        ctx.set_zoom_factor(e.scale);
        self.map.look = e.track;
        self.topbar_hidden = e.topbar_hidden;
        self.rangefinder = e.rangefinder;
        self.flight.split = e.takeoff_land_split;
        self.flight.shrink = e.flight_bar_shrink;
        self.hud.nose_up = e.compass_nose_up;
        popout::set_in_app(e.windows_in_app);
        popout::set_solid_terminals(e.solid_terminals);
        self.units = e.units;
        self.mission_page = e.mission_page;
        self.setup.betaflight_always = e.betaflight_always;
        self.rail.measure = e.measure_tool;
        self.rail.regions_button = e.regions_button;
        self.rail.speed_button = e.speed_button;
        self.rail.onboard_button = e.onboard_button;
        self.panel.console_tab = e.console_tab;
        self.panel.ssh_tab = e.ssh_tab;
        self.control.set_config(e.controls);
        self.hud.visible = e.flight_hud;
        self.hud.square = e.hud_square;
        self.board.marks = e.notification_marks;
        crate::ui::modal::set_important_centred(ctx, e.confirm_centred);
        self.updates_on = e.updates_check;
        if self.plugin_updates_on != e.plugin_updates {
            self.plugin_updates_on = e.plugin_updates;
            self.plugins.store.set_fetch_enabled(e.plugin_updates);
            if !e.plugin_updates {
                self.plugin_updates_checked = false;
            }
        }
    }

    fn ask_config_again(&mut self, ctx: &egui::Context) {
        let s = self.server.clone();
        self.config_again = Some(crate::net::bg::Pending::spawn(ctx, move || {
            http::get_json(&s, "/api/config")
        }));
    }

    /// What the map's camera button asked of the camera windows.
    fn apply_camera(&mut self, ctx: &egui::Context, cmd: crate::map::cameras::Cmd, now: f64) {
        use crate::map::cameras::Cmd;
        let server = self.server.clone();
        let list = self.rail.cameras.list.clone();
        let windows = self.setup.video_windows();
        match cmd {
            Cmd::Toggle(raw) => {
                let id = raw.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                if windows.has(&id) {
                    windows.close(&id);
                } else {
                    windows.open(ctx, &server, &raw);
                }
            }
            Cmd::CloseAll => windows.close_all(),
            Cmd::OpenAll => {
                if windows.ids().is_empty() {
                    if list.is_empty() {
                        self.board
                            .add_local("info", "No camera is set up yet. Add one under Setup, Video.", now);
                    }
                    self.rail.cameras.open_all(ctx, &server, self.setup.video_windows());
                } else {
                    windows.close_all();
                }
            }
        }
    }

    /// Asks for the distance sensor's stream, or hands it back, once per
    /// connection and change of mind. Nothing is sent while the altitude
    /// block is off the bar: its card could not be opened to read it.
    fn sync_rangefinder(&mut self, state: &Value, now: f64) {
        if state.get("connected") != Some(&Value::Bool(true)) {
            self.rangefinder_asked = false;
            return;
        }
        let want = self.rangefinder && !self.topbar_hidden.contains(&"Altitude");
        if want == self.rangefinder_asked || (want && now < self.rangefinder_retry) {
            return;
        }
        self.rangefinder_asked = want;
        let server = self.server.clone();
        let shared = self.rangefinder_failed.clone();
        std::thread::spawn(move || {
            let answer = http::post_json(
                &server,
                "/api/rangefinder/stream",
                &serde_json::json!({"enabled": want}),
            );
            let refused = match answer {
                Ok(d) => d.get("ok") == Some(&Value::Bool(false)),
                Err(_) => true,
            };
            if refused && want {
                if let Ok(mut f) = shared.lock() {
                    *f = true;
                }
            }
        });
    }

    /// After a factory reset: the files this station kept are removed and
    /// every window that read one starts from its defaults, so nothing writes
    /// the old place or ticks back.
    fn forget_station(&mut self, ctx: &egui::Context) {
        for name in crate::home::mapwindow::remove_station_files() {
            self.board.add_local(
                "warning",
                &format!("{name} could not be removed."),
                ctx.input(|i| i.time) * 1000.0,
            );
        }
        let (visible, square, nose_up) = (self.hud.visible, self.hud.square, self.hud.nose_up);
        self.hud = Hud::new();
        self.hud.visible = visible;
        self.hud.square = square;
        self.hud.nose_up = nose_up;
        self.control.forget_place();
        self.checklist.forget_window();
        self.touch = touch::Touch::load();
    }

    /// Whether the vehicle flown or any other of the fleet is armed, as far as is known.
    fn any_armed(&self) -> bool {
        self.telemetry.state().get("armed") == Some(&Value::Bool(true))
            || self.fleet.snapshot().vehicles.iter().any(|v| v.armed)
    }

    fn apply_settings(&mut self, ctx: &egui::Context) {
        if let Some(on) = self.settings.take_touch() {
            self.touch.set_enabled(on);
        }
        let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let wanted = self
            .settings
            .take_fullscreen()
            .or_else(|| ctx.input(|i| i.key_pressed(egui::Key::F11)).then_some(!full));
        if let Some(on) = wanted.filter(|on| *on != full) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        }
        if self.settings.take_reset() {
            self.forget_station(ctx);
        }
        // Asked again here: a vehicle may have been armed since the button was drawn.
        if self.settings.take_restart() && !self.any_armed() {
            match relaunch::prepare() {
                Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Err(e) => self
                    .plugins
                    .store
                    .say(format!("Corvus GCS could not be restarted: {e}."), false),
            }
        }
        if self.mcp.take_settings_changed() {
            self.ask_config_again(ctx);
        }
        if let Some(answer) = self.config_again.as_ref().and_then(|p| p.take()) {
            self.config_again = None;
            if let Ok(v) = answer {
                if self.settings.adopt(ctx, unwrap_config(&v)) {
                    self.map.reread_settings();
                } else {
                    self.ask_config_again(ctx);
                }
            }
        }
        self.settings.settle(ctx);
        if let Some(e) = self.settings.take_effects() {
            self.apply_effects(ctx, e);
        }
        if self.settings.take_sources_dirty() {
            let server = self.server.clone();
            self.sources_again = Some(crate::net::bg::Pending::spawn(ctx, move || {
                http::get_json(&server, "/api/tiles/sources")
            }));
        }
        if let Some(answer) = self.sources_again.as_ref().and_then(|p| p.take()) {
            self.sources_again = None;
            if let Ok(sources) = answer {
                self.map.set_sources(sources);
            }
        }
        if let Some((lng, lat, zoom)) = self.settings.take_show_on_map() {
            self.page = Page::Home;
            self.map.go_to(lng, lat, zoom);
        }
        if let Some(conn) = self.settings.take_ssh_request() {
            self.panel.open_ssh(ctx, conn);
        }
    }

    /// The plugins' frame: ticks, what they drew on the map, what the map
    /// saw of it, and what they asked of the rest of the window.
    fn run_plugins(&mut self, ctx: &egui::Context, state: &Value, now: f64) {
        self.plugins.update(ctx, state);
        if let Some(shapes) = self.plugins.take_shapes() {
            self.map.plugins.set(shapes);
        }
        if let Some(shapes) = self.drawings.take_shapes() {
            self.map.plugins.set_drawn(shapes);
        }
        if let Some(show) = self.drawings.take_show() {
            // Unless it was asked for, the page stays: the operator may be in the middle of
            // something else.
            if show.open {
                self.open_page("home", ctx, state, now);
            }
            match (show.points.as_slice(), show.zoom) {
                ([p], Some(zoom)) => self.map.go_to(p[0], p[1], zoom),
                (points, _) => self.fit_map(points, ctx),
            }
        }
        if let Some(page) = self.drawings.take_open() {
            self.open_page(&page, ctx, state, now);
        }
        if let Some(shown) = self.drawings.take_logs() {
            if self.welcome.is_open() || self.analysis.holds_work() {
                let text = "An AI client asked for another page. Corvus stays here because something is under way.";
                self.board.add_local("info", text, now);
            } else {
                if self.page != Page::Analysis {
                    self.go_to_page(Page::Analysis, ctx);
                }
                self.analysis.show_logs(ctx, &shown);
            }
        }
        let (templates, notes) = self.drawings.take_log_changes();
        self.analysis.changed(ctx, templates, &notes);
        for what in self.drawings.take_planned() {
            let told = self.mission.take_planned(what, state);
            if let (Some(text), true) = (told, self.page != Page::Mission || !self.mission_page) {
                self.board.add_local("info", &text, now);
            }
        }
        self.mission.report_plan(ctx, self.mission_page, now / 1000.0);
        let out = self.plugins.take_out();
        if let Some(owner) = out.pick {
            self.map.plugins.pick = Some(owner);
            self.map.measure.set_active(false);
            self.map.tools.plan.set_active(false);
        }
        if out.cancel_pick && out.pick.is_none() {
            self.map.plugins.pick = None;
        }
        for (level, text) in out.console {
            self.panel.console_line(&level, &text);
        }
        for (name, level, text) in out.notices {
            self.board.plugin_notice(&name, level, &text, now);
        }
        for (conn, reattach, existing_only) in out.terminals {
            self.panel.open_terminal_window(ctx, &conn, reattach, existing_only);
        }
        for (path, title) in out.files {
            self.media.open(ctx, &path, &title);
        }
        if let Some(coords) = out.fit {
            self.page = Page::Home;
            self.fit_map(&coords, ctx);
        }
        for (owner, event) in self.map.plugins.take_events() {
            self.plugins.dispatch(ctx, state, owner, event);
        }
        // tools for an AI client: what the plugins offer, the calls, the answers
        let tools = self.plugins.mcp_tools(ctx, state);
        self.mcp.set_tools(tools);
        for (id, plugin, tool, args) in self.mcp.take_calls() {
            self.plugins.mcp_call(&id, &plugin, &tool, &args, ctx, state);
        }
        for (id, result) in self.plugins.mcp_answers(ctx, state) {
            self.mcp.reply(&id, result);
        }
    }

    /// `fitCoords`: frames these points on the map with 80 px around them.
    /// The staging of a picture: the frame and the steps that are due.
    fn stage(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        let Some(mut scene) = self.scene.take() else { return };
        scene.hold_frame(ctx);
        if scene.collapsed() && !self.panel.user_toggled {
            self.panel.collapsed = true;
            self.panel.user_toggled = true;
        }
        for act in scene.input(raw_input) {
            match act {
                scene::Act::Open(page) => {
                    let now = raw_input.time.unwrap_or(0.0);
                    self.open_page(&page, ctx, &Value::Null, now);
                }
                scene::Act::Panel(tab) => self.panel.open_tab_named(&tab),
                scene::Act::Fit(bounds) => {
                    if let Some((lng, lat, zoom)) = scene::Scene::fitted(bounds, self.scene_map) {
                        self.map.go_to(lng, lat, zoom);
                    }
                }
                scene::Act::Look([lng, lat, zoom]) => self.map.go_to(lng, lat, zoom),
                scene::Act::Fly(how) => self.map.stage_flight(ctx, &how),
                scene::Act::ShowLogs(shown) => {
                    self.go_to_page(Page::Analysis, ctx);
                    self.analysis.show_logs(ctx, &shown);
                }
                scene::Act::ThreeD { bearing, zoom } => self.map.stage_three_d(ctx, bearing, zoom),
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
        self.scene = Some(scene);
    }

    /// Goes to a page of the left rail, as pressing it does.
    fn go_to_page(&mut self, page: Page, ctx: &egui::Context) {
        if self.page == Page::Home && page != Page::Home {
            self.map.release_three_d();
        }
        if self.page == Page::Analysis && page != Page::Analysis {
            self.analysis.reset();
        }
        if page == Page::Logs && self.page != Page::Logs {
            self.logs.reset();
        }
        if page == Page::Settings && self.page != Page::Settings {
            self.settings.enter(ctx);
        }
        if self.page == Page::Mission && page != Page::Mission {
            self.mission.suspend();
        }
        self.page = page;
    }

    /// Opens a page an AI client named (`corvus_core::drawings::PAGES`). It only opens it, and not
    /// over the first start setup or a page with work under way.
    fn open_page(&mut self, page: &str, ctx: &egui::Context, state: &Value, now: f64) {
        let (top, sub) = page.split_once(':').map_or((page, None), |(a, b)| (a, Some(b)));
        let busy = match (top, sub) {
            _ if self.welcome.is_open() => true,
            ("setup", Some(id)) if self.setup.holds_work() => !self.setup.is_on(id),
            ("panel" | "notifications" | "plugin", _) => false,
            _ => self.page == Page::Analysis && self.analysis.holds_work(),
        };
        if busy {
            let text = "An AI client asked for another page. Corvus stays here because something is under way.";
            self.board.add_local("info", text, now);
            return;
        }
        if top == "mission" && !self.mission_page {
            // for this run, as `--page mission` does; the setting stays the operator's
            self.mission_page = true;
            let text = "An AI client opened the mission planner. Settings, Layout keeps it for next time.";
            self.board.add_local("info", text, now);
        }
        match (top, sub) {
            ("home", _) => self.go_to_page(Page::Home, ctx),
            ("mission", _) => self.go_to_page(Page::Mission, ctx),
            ("logs", _) => self.go_to_page(Page::Logs, ctx),
            ("setup", sub) => {
                self.go_to_page(Page::Setup, ctx);
                match sub {
                    Some(id) if !self.setup.is_on(id) => self.setup.open(id, ctx),
                    _ => {}
                }
            }
            ("analysis", sub) => {
                self.go_to_page(Page::Analysis, ctx);
                if let Some(view) = sub {
                    self.analysis.open(view);
                }
            }
            ("settings", sub) => {
                self.go_to_page(Page::Settings, ctx);
                if let Some(tab) = sub {
                    self.settings.open_tab(tab);
                }
            }
            ("panel", Some(tab)) => self.panel.open_tab_named(tab),
            ("plugin", Some(id)) => {
                if let Some(i) = self.plugins.index_of(id) {
                    if self.plugins.in_tab(i) {
                        self.panel.open_own(i);
                    } else {
                        self.panel.open_tab_named("plugins");
                        self.plugins.open_card(i, ctx, state);
                    }
                }
            }
            ("notifications", _) => self.board.set_open(true, now),
            ("map", Some(what)) => {
                self.go_to_page(Page::Home, ctx);
                match what {
                    "3d" => self.map.tilt_three_d(true),
                    "2d" => self.map.tilt_three_d(false),
                    _ => self.map.recenter(state),
                }
            }
            _ => {}
        }
    }

    fn fit_map(&mut self, coords: &[[f64; 2]], ctx: &egui::Context) {
        let corners: Vec<[f64; 2]> = coords.to_vec();
        let size = ctx.content_rect().size();
        let (w, h) = ((size.x - nav::WIDTH - 360.0).max(200.0), (size.y - 60.0).max(200.0));
        if corners.len() == 1 {
            self.map.go_to(corners[0][0], corners[0][1], 16.0);
        } else if let Some((zoom, c)) = crate::setup::geofence::fit(&corners, (w, h), 80.0, 18.0) {
            self.map.go_to(c[0], c[1], zoom);
        }
    }

    /// What a frame shows when drawing it panicked: the panic is in the crash
    /// log, the rest of the program runs on. True when "Back to Home" was pressed.
    fn broken_page(&self, ui: &mut egui::Ui) -> bool {
        let mut back = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(style::bg()))
            .show(ui, |ui| {
                let rect = ui.max_rect();
                let painter = ui.painter_at(rect);
                let title = style::galley(ui, "This page stopped working", 13.0, style::Weight::W600, style::text_1(), 0.0);
                let note = crate::ui::kit::wrapped(
                    ui,
                    "The details are in the crash log in your Corvus folder (~/.corvus/gui-crash.log). The rest of the program keeps running.",
                    11.0,
                    style::text_3(),
                    300.0,
                );
                let button = crate::ui::button::Button::new("Back to Home", crate::ui::button::Variant::Primary);
                let (bw, bh) = (button.width(ui), button.height());
                let h = title.size().y + 10.0 + note.size().y + 16.0 + bh;
                let top = rect.center().y - h / 2.0;
                painter.galley(
                    egui::pos2(rect.center().x - title.size().x / 2.0, top),
                    title.clone(),
                    style::text_1(),
                );
                let y = top + title.size().y + 10.0;
                painter.galley(egui::pos2(rect.center().x - note.size().x / 2.0, y), note.clone(), style::text_3());
                let b = egui::Rect::from_min_size(
                    egui::pos2(rect.center().x - bw / 2.0, y + note.size().y + 16.0),
                    egui::vec2(bw, bh),
                );
                back = button.show(ui, b, "broken-back");
            });
        back
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        let state: Value = self.telemetry.state();
        crate::ui::pagekit::set_link_up(state.get("connected") != Some(&Value::Bool(false)));
        let now = now_ms();
        self.map.update(&state);
        let caps = self.caps.get(ui.ctx(), &self.server, &state).clone();
        self.control.poll_gamepad(ui.ctx());
        self.control
            .update(ui.ctx(), &state, &caps, self.page == Page::Home, now);
        for e in self.control.take_notes() {
            self.board.add_local("critical", &e, now);
        }
        let snap = self.fleet.snapshot();
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        if self.map.sync_fleet(&snap, &state, dt) {
            ui.ctx().request_repaint();
        }
        for (level, text) in self.fleet.take_notes() {
            self.board.add_local(&level, &text, now);
        }
        self.run_plugins(ui.ctx(), &state, now);
        self.board.update(&state, now);
        self.flight.settle(&mut self.board, now);
        self.checklist.poll();
        if let Some(msg) = self.checklist.on_telemetry(&state) {
            self.board.add_local("warning", &msg, now);
        }
        for e in self
            .setup
            .take_errors()
            .into_iter()
            .chain(self.telemetry.take_errors())
            .chain(self.checklist.take_errors())
        {
            self.board.add_local("critical", &e, now);
        }
        for e in self.analysis.take_errors() {
            self.board.add_local("critical", &e, now);
        }
        for e in self.settings.take_errors() {
            self.board.add_local("critical", &e, now);
        }
        for n in self.setup.take_notes().into_iter().chain(self.settings.take_notes()) {
            self.board.add_local("info", &n, now);
        }
        for n in self.setup.take_warnings() {
            self.board.add_local("warning", &n, now);
        }
        self.apply_settings(ui.ctx());
        if std::mem::take(&mut self.board.clear_remote) {
            // The backend's store owns the vehicle's lines; its next push is
            // what really removes them.
            let server = self.server.clone();
            std::thread::spawn(move || {
                let _ = http::post_json(&server, "/api/warnings/clear", &serde_json::json!({}));
            });
        }
        self.company.poll();
        let summary = self.board.summary(now);

        let vw = crate::app::responsive::Vw::of(ui.ctx());
        let mut blocks = topbar::blocks(&state, &self.units);
        if let Some(b) = blocks.first_mut() {
            b.value = crate::fleet::vehicle_label(&state, &snap, &b.value);
        }
        let own = state.get("vehicle_id").and_then(Value::as_str).unwrap_or("");
        let dot = topbar::FleetDot {
            color: snap
                .is_multi()
                .then(|| crate::fleet::parse_hex(snap.color_of(own)).unwrap_or_else(style::vehicle)),
        };
        let corner_top = self
            .board_bottom
            .map_or(ui.ctx().content_rect().top() + vw.top_height() + 10.0, |b| b + 10.0);
        crate::ui::modal::begin_corner(ui.ctx(), corner_top, own);
        let mut cards = topbar_cards::all(&state, &self.units, &mut self.top_speeds, self.rangefinder);
        // Blocks the operator switched off (Settings, Interface, Top bar).
        let keep: Vec<bool> = blocks.iter().map(|b| !self.topbar_hidden.contains(&b.label)).collect();
        let mut at = 0;
        blocks.retain(|_| {
            at += 1;
            keep[at - 1]
        });
        let mut at = 0;
        cards.retain(|_| {
            at += 1;
            keep.get(at - 1).copied().unwrap_or(true)
        });
        egui::Panel::top("topbar")
            .exact_size(vw.top_height())
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let rect = ui.max_rect();
                let clicked = topbar::show(
                    ui,
                    rect,
                    &self.logo,
                    &blocks,
                    &cards,
                    &summary,
                    self.board.open,
                    &vw,
                    dot,
                    self.company.loaded(),
                );
                if clicked.notifications {
                    let open = !self.board.open;
                    self.board.set_open(open, now);
                }
                if clicked.vehicles {
                    self.fleet_dialog.open(ui.ctx(), &self.server, None);
                }
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(style::bg()))
            .show(ui, |ui| {
                let body = ui.max_rect();
                let rail = egui::Rect::from_min_size(body.min, egui::vec2(nav::WIDTH, body.height()));
                self.panel.follow_window(&vw);
                let panel_w = self.panel.current_width(ui.ctx(), &vw);
                let panel = egui::Rect::from_min_max(egui::pos2(body.right() - panel_w, body.top()), body.max);
                let main = egui::Rect::from_min_max(
                    egui::pos2(rail.right(), body.top()),
                    egui::pos2(panel.left(), body.bottom()),
                );
                self.scene_map = main.size();
                if self.page != Page::Mission {
                    self.map.stop_preview(ui.ctx());
                    self.map.planner = false;
                    self.map.bottom_lift = 0.0;
                    self.map.top_lift = 0.0;
                    self.rail.planner = false;
                }
                if self.page == Page::Home {
                    let mut map_ui = ui.new_child(egui::UiBuilder::new().max_rect(main));
                    map_ui.set_clip_rect(main);
                    self.map.measure.units = self.units;
                    self.mission.observe(&state);
                    self.map.flown = self.mission.flown_route();
                    self.map.top_lift = self.flight.bar_bottom;
                    self.map.show(&mut map_ui, &state);
                    self.hud.show(
                        &mut map_ui,
                        main,
                        16.0,
                        &state,
                        &self.units,
                        now,
                        vw.hud_width(),
                        vw.max600,
                    );
                    let t = ui.input(|i| i.time);
                    self.rail.cameras.poll(ui.ctx(), &self.server, t);
                    self.rail.open_cameras = self.setup.video_windows().ids();
                    let coloured = self.map.look.speed_colors;
                    self.rail.show(&mut map_ui, main, &mut self.map, &state);
                    let now_coloured = self.map.look.speed_colors;
                    if now_coloured != coloured {
                        self.settings.set_from_map(ui.ctx(), "track_speed_colors", now_coloured);
                    }
                    for cmd in self.rail.cameras.take_cmds() {
                        self.apply_camera(ui.ctx(), cmd, now);
                    }
                    let was_plan = self.map.tools.plan.active;
                    self.flight
                        .show(&mut map_ui, main, &state, &self.units, &mut self.map.tools);
                    if !was_plan && self.map.tools.plan.active {
                        self.map.measure.set_active(false);
                        self.map.plugins.cancel_pick();
                    }
                    let ground = crate::home::flight::is_ground(&state);
                    if let Some(action) = self
                        .map
                        .tools
                        .menu(&map_ui, &state, ground, &self.units, now / 1000.0, main)
                    {
                        let alt = self.map.tools.plan.alt_agl();
                        self.flight.run_action(ui.ctx(), action, ground, alt);
                    }
                    let below = self.flight.bar_bottom + 10.0;
                    self.checklist.window(&mut map_ui, ui.ctx(), main, below);
                    self.control.show(&mut map_ui, main, now);
                } else if self.page == Page::Mission {
                    self.mission.show(
                        ui,
                        main,
                        &state,
                        &self.units,
                        &mut self.map,
                        &mut self.rail,
                        vw.max1279,
                        vw.max959,
                    );
                    for (level, text) in self.mission.take_notices() {
                        self.board.add_local(level, &text, now);
                    }
                } else if self.page == Page::Setup {
                    self.setup.units = self.units;
                    self.setup.show(ui, main, &state, now, &mut self.checklist);
                } else if self.page == Page::Analysis {
                    let imagery = crate::analysis::trackmap::Imagery {
                        layer: &self.map.source,
                        sources: self.map.sources(),
                        units: &self.units,
                    };
                    self.analysis.show(ui, main, &state, &self.units, &imagery);
                } else if self.page == Page::Logs {
                    let transcript = self.panel.console_transcript();
                    self.logs.show(ui, main, &transcript);
                } else if self.page == Page::Settings {
                    self.settings.restart_blocked = self.any_armed();
                    self.settings.show(ui, main, &mut self.plugins, &state);
                } else {
                    nav::placeholder(ui, main, self.page);
                }
                let veil = 1.0 - crate::ui::kit::enter(ui.ctx(), ("page", format!("{:?}", self.page)), 0.14);
                if veil > 0.0 {
                    ui.painter()
                        .rect_filled(main, 0, style::bg().gamma_multiply(veil * 0.85));
                }
                if let Some(page) = nav::show(
                    ui,
                    rail,
                    self.mission_page,
                    self.page,
                    !vw.max1279,
                    nav::NoticeDot {
                        app: self.update.available.as_deref(),
                        plugins: self.plugins.store.updates_available(),
                    },
                ) {
                    if page == Page::Setup && self.page == Page::Setup {
                        self.setup.reset();
                    }
                    self.go_to_page(page, ui.ctx());
                }
                let mut panel_ui = ui.new_child(egui::UiBuilder::new().max_rect(panel));
                panel_ui.set_clip_rect(panel);
                self.panel.show(&mut panel_ui, panel, &state, &mut self.plugins);
                self.panel.windows(ui.ctx());
                self.media.show(ui.ctx());
                self.setup.windows(ui.ctx());
            });
        if let Some(id) = self.map.take_vehicle_click() {
            self.fleet_dialog.open(ui.ctx(), &self.server, Some(id));
        }
        self.fleet_dialog
            .show(ui.ctx(), &self.fleet, &self.server, &state, &self.units, &mut self.map);
        for id in self.fleet_dialog.take_removed() {
            self.map.forget_vehicle(&id);
        }
        for e in self.fleet.take_errors() {
            self.board.add_local("critical", &e, now);
        }
        match self
            .welcome
            .show(ui.ctx(), &self.server, &self.logo, &mut self.plugins.store)
        {
            crate::welcome::Event::None => {}
            crate::welcome::Event::Preview(cfg) | crate::welcome::Event::Restore(cfg) => {
                self.apply_effects(ui.ctx(), settings::Effects::of(&cfg));
            }
            crate::welcome::Event::Done(cfg, plugins) => {
                self.apply_effects(ui.ctx(), settings::Effects::of(&cfg));
                self.board.add_local(
                    "info",
                    "Corvus GCS is set up. Everything can be changed under Settings.",
                    now,
                );
                if plugins > 0 {
                    self.board.add_local("info", PLUGINS_COMING, now);
                }
            }
            crate::welcome::Event::Plugins(plugins) => {
                if plugins > 0 {
                    self.board.add_local("info", PLUGINS_COMING, now);
                }
            }
            crate::welcome::Event::Import => {
                self.page = Page::Settings;
                self.settings.enter(ui.ctx());
                self.settings.open_import();
            }
        }
        let screen_rect = ui.ctx().content_rect();
        let main_rect = egui::Rect::from_min_max(
            egui::pos2(nav::WIDTH, screen_rect.top() + vw.top_height()),
            screen_rect.max,
        );
        let below = self.flight.bar_bottom + crate::home::flight::INSET;
        let map_rect = (self.page == Page::Home).then_some(main_rect);
        let bar = egui::vec2(self.flight.bar_right, self.flight.bar_bottom);
        // the map without the panel beside it
        let pill_rect = map_rect.map(|r| egui::Rect::from_min_size(r.min, egui::vec2(self.scene_map.x, r.height())));
        let under = if self.mcp.show(ui.ctx(), pill_rect, bar) {
            crate::mcp::PILL_STEP
        } else {
            0.0
        };
        self.drawings.show(ui.ctx(), map_rect, below + under);
        for (level, text) in self.mcp.take_notes() {
            self.board.add_local(&level, &text, now);
        }
        if self
            .rangefinder_failed
            .lock()
            .map(|mut f| std::mem::take(&mut *f))
            .unwrap_or(false)
        {
            self.rangefinder_asked = false;
            self.rangefinder_retry = now + 15_000.0;
        }
        self.sync_rangefinder(&state, now);
        let first_run = self.welcome.is_open();
        let armed = state.get("armed") == Some(&Value::Bool(true));
        let now_s = now / 1000.0;
        let started = *self.started_s.get_or_insert(now_s);
        self.update
            .show(ui.ctx(), &self.server, &state, now_s, self.updates_on && !first_run);
        if self.plugin_updates_on
            && !self.plugin_updates_checked
            && !armed
            && !first_run
            && !crate::setup::first_setup_open()
            && now_s - started >= crate::update::AUTO_DELAY
        {
            self.plugin_updates_checked = true;
            self.plugins.store.want(ui.ctx());
        }
        self.checklist.dialog(ui.ctx());
        if let Some(step) =
            self.first_setup
                .update(ui.ctx(), &self.server, &state, now, crate::setup::first_setup_open())
        {
            self.page = Page::Setup;
            self.setup.open_first_setup(&step, ui.ctx());
        }
        let screen = ui.ctx().content_rect();
        let below =
            crate::notify::overlay::board(ui.ctx(), screen, screen.top() + vw.top_height(), &mut self.board, now);
        self.board_bottom = below;
        let toasts_top = below.map_or(screen.top() + vw.top_height() + 10.0, |b| b + 10.0);
        // question cards were asked before this, so the toasts go under them
        // and stay on the screen however tall those are: a warning must be seen
        let toasts_top = toasts_top
            .max(crate::ui::modal::corner_bottom(ui.ctx()))
            .min(screen.bottom() - 120.0);
        for (text, ok) in self.plugins.store.take_notes() {
            self.board.add_local(if ok { "info" } else { "warning" }, &text, now);
        }
        let on_page = self.page == Page::Settings && self.settings.shows_plugins();
        let toasts_top = match self.plugins.store.progress().filter(|_| !on_page) {
            Some(p) => crate::notify::overlay::install(ui.ctx(), screen, toasts_top, &p),
            None => toasts_top,
        };
        crate::notify::overlay::toasts(ui.ctx(), screen, toasts_top, &mut self.board);
        // The flight clock ticks while airborne, and toasts expire.
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
}

impl App {
    /// `CORVUS_GUI_SHOT=file.png` saves the window's own pixels once
    /// `CORVUS_GUI_SHOT_AFTER` seconds (9 by default) have passed, and quits.
    /// `CORVUS_GUI_I18N_MISSING=file.json` also writes the English texts the
    /// language in force did not have, as a blank language file's `strings`.
    fn shoot(&mut self, ctx: &egui::Context, raw_input: &egui::RawInput) {
        let Ok(path) = std::env::var("CORVUS_GUI_SHOT") else {
            return;
        };
        let after: f64 = std::env::var("CORVUS_GUI_SHOT_AFTER")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(9.0);
        if raw_input.time.unwrap_or(0.0) > after && !self.shot_sent {
            self.shot_sent = true;
            if let Ok(out) = std::env::var("CORVUS_GUI_I18N_MISSING") {
                let template: serde_json::Map<String, Value> = crate::i18n::missing()
                    .into_iter()
                    .map(|k| (k, Value::String(String::new())))
                    .collect();
                let _ = std::fs::write(out, serde_json::to_string_pretty(&template).unwrap_or_default());
            }
            let ctx_done = ctx.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(
                move |image| {
                    let (w, h) = (image.width() as u32, image.height() as u32);
                    let bytes: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
                    if let Some(img) = image::RgbaImage::from_raw(w, h, bytes) {
                        let _ = img.save(&path);
                    }
                    // Close the window rather than exit, so main still takes the backend down.
                    ctx_done.send_viewport_cmd(egui::ViewportCommand::Close);
                },
            )));
        }
        ctx.request_repaint();
    }
}

const WHEEL_GAIN: f32 = 0.5;

const PLUGINS_COMING: &str = "The chosen plugins are being downloaded. Progress is under Settings, Plugins.";

impl App {
    /// What `raw_input_hook` does, apart so a panic in it can be caught.
    fn before_frame(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        for event in &mut raw_input.events {
            if let egui::Event::MouseWheel { delta, modifiers, .. } = event {
                if !(modifiers.ctrl || modifiers.command) {
                    *delta *= WHEEL_GAIN;
                }
            }
        }
        self.shoot(ctx, raw_input);
        self.stage(ctx, raw_input);
        let now = raw_input.time.unwrap_or(0.0);
        self.soak_tick(ctx, now);
        self.touch.handle(raw_input, now);
        if self.touch.waiting() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        // CORVUS_GUI_CLICK="x,y;rx,y;enter;esc" presses at each point in turn (a leading r
        // is a right click, a leading d a double click), the
        // first at 6 s and one more every half second, for a menu or a drawn
        // shape to look at; `enter` presses the Enter key.
        // CORVUS_GUI_TEXT="..." types that text once the clicks are done, with a line break at its
        // end Enter is pressed after it.
        if let Ok(text) = std::env::var("CORVUS_GUI_TEXT") {
            let steps = std::env::var("CORVUS_GUI_CLICK").map_or(0, |l| l.split(';').count()) as u32;
            let due = raw_input.time.unwrap_or(0.0) > 7.0 + 0.5 * f64::from(steps);
            if self.click_stage == steps * 2 && due {
                self.click_stage += 1;
                let typed = text.trim_end_matches('\n').to_string();
                raw_input.events.push(egui::Event::Text(typed));
            } else if self.click_stage == steps * 2 + 1 && due && text.ends_with('\n') {
                self.click_stage += 1;
                for pressed in [true, false] {
                    raw_input.events.push(egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: Some(egui::Key::Enter),
                        pressed,
                        repeat: false,
                        modifiers: Default::default(),
                    });
                }
            }
        }
        if let Ok(list) = std::env::var("CORVUS_GUI_CLICK") {
            let steps: Vec<&str> = list.split(';').map(str::trim).collect();
            let t = raw_input.time.unwrap_or(0.0);
            let k = (self.click_stage / 2) as usize;
            if let Some(step) = steps.get(k) {
                let (twice, step) = match step.strip_prefix('d') {
                    Some(rest) => (true, rest),
                    None => (false, *step),
                };
                let (button, step) = match step.strip_prefix('r') {
                    Some(rest) => (egui::PointerButton::Secondary, rest),
                    None => (egui::PointerButton::Primary, step),
                };
                let point = step
                    .split_once(',')
                    .and_then(|(x, y)| Some(egui::pos2(x.trim().parse().ok()?, y.trim().parse().ok()?)));
                if let Some(p) = point {
                    raw_input.events.push(egui::Event::PointerMoved(p));
                }
                let key = if step.eq_ignore_ascii_case("esc") {
                    egui::Key::Escape
                } else {
                    egui::Key::Enter
                };
                let due = t > 6.0 + 0.5 * k as f64;
                if self.click_stage.is_multiple_of(2) && due {
                    self.click_stage += 1;
                    match point {
                        Some(p) => raw_input.events.push(egui::Event::PointerButton {
                            pos: p,
                            button,
                            pressed: true,
                            modifiers: Default::default(),
                        }),
                        None => raw_input.events.push(egui::Event::Key {
                            key,
                            physical_key: Some(key),
                            pressed: true,
                            repeat: false,
                            modifiers: Default::default(),
                        }),
                    }
                } else if self.click_stage % 2 == 1 {
                    self.click_stage += 1;
                    match point {
                        Some(p) => {
                            let one = |pressed| egui::Event::PointerButton {
                                pos: p,
                                button,
                                pressed,
                                modifiers: Default::default(),
                            };
                            raw_input.events.push(one(false));
                            if twice {
                                raw_input.events.extend([one(true), one(false)]);
                            }
                        }
                        None => raw_input.events.push(egui::Event::Key {
                            key,
                            physical_key: Some(key),
                            pressed: false,
                            repeat: false,
                            modifiers: Default::default(),
                        }),
                    }
                }
            }
        }
        if let Some(p) = std::env::var("CORVUS_GUI_HOVER").ok().and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some(egui::pos2(x.trim().parse().ok()?, y.trim().parse().ok()?))
        }) {
            // Sent only at the start: a pointer that keeps moving never shows
            // a tooltip, and a still one does after its delay.
            if now < 3.0 {
                raw_input.events.push(egui::Event::PointerMoved(p));
            }
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::TRANSPARENT.to_array()
    }

    /// `CORVUS_GUI_HOVER=x,y` holds the pointer there, so a hover card or a
    /// hint can be looked at without a hand on the mouse.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        let _ = crate::crash::guarded(|| self.before_frame(ctx, raw_input));
    }

    /// A minimised or covered window draws no frame, so `draw` does not run;
    /// the gamepad has to go on flying.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().visible()) != Some(false) {
            return;
        }
        let _ = crate::crash::guarded(|| {
            let state: Value = self.telemetry.state();
            let caps = self.caps.get(ctx, &self.server, &state).clone();
            self.control.update_hidden(ctx, &state, &caps, now_ms());
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        match crate::crash::guarded(|| self.draw(ui)) {
            Ok(()) => self.broken_frames = 0,
            Err(_) => {
                self.broken_frames = self.broken_frames.saturating_add(1);
                if self.broken_page(ui) {
                    self.page = Page::Home;
                }
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        // Each step on its own: whatever one of them does, the next runs and the backend is stopped.
        use crate::crash::guarded;
        if let Some(gl) = gl {
            let _ = guarded(|| crate::ui::frost::destroy(gl));
            let _ = guarded(|| crate::map3d::gpu::destroy(gl));
        }
        let _ = guarded(|| self.telemetry.stop());
        let _ = guarded(|| self.plugins.shut_down(&egui::Context::default(), &Value::Null));
        let _ = guarded(|| self.fleet.shut_down());
        let _ = guarded(|| self.control.shut_down());
        let _ = guarded(|| self.mcp.shut_down());
        let _ = guarded(|| self.drawings.shut_down());
        let _ = guarded(|| self.media.shut_down());
        let _ = guarded(|| self.panel.shut_down());
        let _ = guarded(|| self.map.shut_down());
        corvus_api::net::reap::finish(std::time::Duration::from_secs(4));
        // Last, so nothing above asks a backend that is gone. Here and not only
        // in `main`: Quit from the macOS menu never gets back there.
        crate::net::backend::stop_own();
        relaunch::go();
    }
}

/// The window title, from the version the backend serves; the app carries
/// no version of its own.
fn title(server: &Server) -> String {
    match http::get_json(server, "/api/version") {
        Ok(v) => {
            let product = v.get("product").and_then(Value::as_str).unwrap_or("Corvus GCS");
            match v.get("version").and_then(Value::as_str) {
                Some(ver) => format!("{product} v{ver}"),
                None => product.to_string(),
            }
        }
        Err(_) => "Corvus GCS".into(),
    }
}

/// `GET /api/config` answers `{"config": {...}}`; the settings are inside.
pub fn unwrap_config(answer: &Value) -> Value {
    answer.get("config").cloned().unwrap_or_else(|| answer.clone())
}

/// Opens the window on `server` and runs until it is closed.
/// `CORVUS_GUI_SIZE=w,h` opens the window at that size, below the usual
/// floor too, to look at the narrow layouts.
fn window_size() -> Option<[f32; 2]> {
    let v = std::env::var("CORVUS_GUI_SIZE").ok()?;
    let (w, h) = v.split_once(',')?;
    Some([w.trim().parse().ok()?, h.trim().parse().ok()?])
}

pub fn run(
    server: Server,
    context: &'static OnceLock<egui::Context>,
    page: Option<&str>,
    scroll: Option<f32>,
) -> ExitCode {
    crate::ui::pathfield::set_backend_remote(!server.is_loopback());
    let config = http::get_json(&server, "/api/config")
        .map(|c| unwrap_config(&c))
        .unwrap_or(Value::Null);
    let units = Units::from_config(&config);
    // Before anything is built, so every colour of the first frame is the
    // theme's (js/theme.js fromConfig).
    style::set_theme(style::theme_from_config(&config));
    crate::i18n::set_language(&crate::i18n::from_config(&config));
    let ui_flag = |k: &str, default: bool| {
        config
            .get("ui")
            .and_then(|u| u.get(k))
            .and_then(Value::as_bool)
            .unwrap_or(default)
    };
    let mission_page =
        ui_flag("mission_page", false) || page.is_some_and(|p| p == "mission" || p.starts_with("mission:"));
    let betaflight_always = ui_flag("betaflight_always", false);
    let measure = ui_flag("measure_tool", true);
    let regions_button = ui_flag("regions_button", false);
    let speed_button = ui_flag("speed_button", false);
    let onboard_button = ui_flag("onboard_button", true);
    // The interface size (Settings > Interface), as --ui-scale zooms the page.
    let scale = config
        .get("ui")
        .and_then(|u| u.get("scale"))
        .and_then(Value::as_f64)
        .filter(|s| (0.8..=1.5).contains(s))
        .unwrap_or(1.0) as f32;
    let sources = http::get_json(&server, "/api/tiles/sources").unwrap_or(Value::Null);
    let start_page = match page {
        Some(p) if p == "mission" || p.starts_with("mission:") => Page::Mission,
        Some(p) if p == "setup" || crate::setup::is_page(p) => Page::Setup,
        Some(p) if p == "settings" || p.starts_with("settings:") => Page::Settings,
        Some("logs") => Page::Logs,
        Some(p) if p == "analysis" || p.starts_with("analysis:") => Page::Analysis,
        _ => Page::Home,
    };
    let open_page = page.filter(|p| crate::setup::is_page(p)).map(String::from);
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        // The 3D map's depth test.
        depth_buffer: 24,
        stencil_buffer: 8,
        viewport: egui::ViewportBuilder::default()
            .with_title(title(&server))
            .with_app_id(app_id())
            .with_icon(window_icon())
            .with_inner_size(window_size().unwrap_or([1440.0, 900.0]))
            .with_min_inner_size(if window_size().is_some() {
                [320.0, 300.0]
            } else {
                [800.0, 500.0]
            }),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Corvus GCS",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let _ = context.set(ctx.clone());
            egui_extras::install_image_loaders(&ctx);
            fonts::install(&ctx);
            style::apply(&ctx);
            let repaint = ctx.clone();
            let telemetry = Telemetry::start(server.clone(), move || repaint.request_repaint());
            let env = geofence::Env::new(sources.clone());
            env.load(&ctx, &server);
            let mut map = Map::new(&ctx, &server, &sources, env.clone());
            map.look = settings::Effects::of(&config).track;
            map.restore_tracks(!map.look.clear_on_restart);
            if let Some(layer) = Some(settings::model::text(&config, "map", "base_layer")).filter(|l| !l.is_empty()) {
                if map.has_layer(layer) {
                    map.set_source(&ctx, layer);
                }
            }
            let mut flight = FlightBar::new(server.clone(), &ctx);
            {
                let e = settings::Effects::of(&config);
                flight.split = e.takeoff_land_split;
                popout::set_in_app(e.windows_in_app);
                popout::set_solid_terminals(e.solid_terminals);
                flight.shrink = e.flight_bar_shrink;
            }
            let scene = scene::Scene::from_env();
            ctx.set_zoom_factor(match (&scene, window_size()) {
                // Right from the first frame: windows on the map stand where the map was.
                (Some(s), Some([w, _])) => s.first_zoom(w).unwrap_or(scale),
                _ => scale,
            });
            let panel = Panel::new(server.clone(), &ctx, &config);
            let plugins = Registry::new(server.clone(), &ctx, &config);
            let mut rail = MapRail::default();
            rail.measure = measure;
            rail.regions_button = regions_button;
            rail.speed_button = speed_button;
            rail.onboard_button = onboard_button;
            let logo = logo_source();
            Ok(Box::new(App {
                server: server.clone(),
                control: crate::control::Control::new(
                    server.clone(),
                    crate::control::model::Config::from_config(&config),
                ),
                caps: Default::default(),
                mcp: crate::mcp::Mcp::start(server.clone(), &ctx),
                config_again: None,
                sources_again: None,
                drawings: crate::mcp::drawings::Drawings::start(server.clone(), &ctx),
                update: crate::update::Update::new(),
                topbar_hidden: settings::Effects::of(&config).topbar_hidden,
                rangefinder: settings::Effects::of(&config).rangefinder,
                rangefinder_asked: false,
                rangefinder_retry: 0.0,
                rangefinder_failed: Default::default(),
                updates_on: config.get("updates").and_then(|u| u.get("check")) != Some(&Value::Bool(false)),
                plugin_updates_on: config.get("updates").and_then(|u| u.get("plugins")) != Some(&Value::Bool(false)),
                plugin_updates_checked: false,
                started_s: None,
                welcome: {
                    let mut w = crate::welcome::Welcome::start(&server, &ctx);
                    if matches!(page, Some("welcome" | "welcome-plugins")) {
                        w.open_now(&server, config.clone(), page == Some("welcome-plugins"));
                    }
                    w
                },
                fleet: crate::fleet::Fleet::start(server.clone(), &ctx),
                fleet_dialog: Default::default(),
                board_bottom: None,
                board: {
                    let mut b = Board::default();
                    b.marks = settings::Effects::of(&config).notification_marks;
                    let centred = settings::Effects::of(&config).confirm_centred;
                    crate::ui::modal::set_important_centred(&ctx, centred);
                    b
                },
                telemetry,
                units,
                top_speeds: Default::default(),
                checklist: crate::setup::checklist::Checklist::new(server.clone(), &ctx),
                touch: touch::Touch::load(),
                shot_sent: false,
                scene,
                scene_map: egui::Vec2::ZERO,
                broken_frames: 0,
                soak: Default::default(),
                click_stage: 0,
                map,
                hud: {
                    let mut h = Hud::new();
                    let e = settings::Effects::of(&config);
                    h.visible = e.flight_hud;
                    h.square = e.hud_square;
                    h.nose_up = e.compass_nose_up;
                    h
                },
                flight,
                logo,
                company: {
                    let mut c = crate::home::company::CompanyLogo::new(server.clone());
                    c.set(&ctx, &settings::Effects::of(&config).company_logo, 0);
                    c
                },
                page: start_page,
                setup: {
                    let mut s = SetupPage::new(server.clone(), env.clone());
                    s.betaflight_always = betaflight_always;
                    if let Some(p) = &open_page {
                        s.open(p, &ctx);
                    }
                    if let Some(px) = scroll {
                        s.scroll_to(px);
                    }
                    s
                },
                first_setup: Default::default(),
                logs: LogsPage::new(server.clone()),
                analysis: {
                    let mut a = AnalysisPage::new(server.clone());
                    if let Some(view) = page.and_then(|p| p.strip_prefix("analysis:")) {
                        a.open(view);
                    }
                    if let Some(px) = scroll {
                        a.scroll(px);
                    }
                    a
                },
                settings: {
                    let mut s = SettingsPage::new(server.clone(), &config);
                    if let Some(tab) = page.and_then(|p| p.strip_prefix("settings:")) {
                        s.open_tab(tab);
                    }
                    if let Some(px) = scroll {
                        s.scroll(px);
                    }
                    s
                },
                mission: {
                    let mut m = MissionPage::new(server.clone(), sources.clone());
                    if let Some(name) = page.and_then(|p| p.strip_prefix("mission:")) {
                        m.open_saved(name);
                    }
                    m
                },
                mission_page,
                panel,
                media: crate::media::MediaCards::new(server.clone()),
                rail,
                plugins,
            }))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("corvus-gcs: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_settings_are_inside_the_answer() {
        let answer = json!({"config": {"ui": {"scale": 1.25}, "theme": {"name": "pink"}}});
        let cfg = unwrap_config(&answer);
        assert_eq!(cfg["ui"]["scale"], 1.25);
        assert_eq!(style::theme_from_config(&cfg), "pink");
        assert_eq!(unwrap_config(&json!({"ui": {}})), json!({"ui": {}}));
    }
}
