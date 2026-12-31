//! The registry of the plugins.
//!
//! The plugins are crates of their own (`plugins/<id>/`, each a repository) built on
//! `corvus_api::plugin` into WebAssembly modules the operator installs ([`wasm`]);
//! `plugin_list.rs`, which `build.rs` makes from their `plugin.json`, is the list of
//! them. The [`Registry`] owns the ones that run and everything the
//! operator decides about them: their options, which of them have a tab, what
//! they saved. It runs each plugin's `start` once the saved settings have come
//! from `GET /api/plugins`, calls `tick` on every frame whether or not the
//! plugin is open (what a telemetry subscription is in the browser), and gives
//! the app what the plugins asked for through the [`Outbox`].
//!
//! A plugin is somebody else's code running inside a ground station. A panic
//! in one is caught here: that plugin is stopped for the session, its shapes
//! leave the map and the operator is told, and everything else carries on.

#[cfg(test)]
mod e2e;
pub mod layer;
pub mod loader;
mod preparing;
mod ssh_setup;
pub mod store;
#[cfg(test)]
mod together;
mod view;
pub mod wasm;

use std::sync::Arc;

use eframe::egui;
use serde_json::{json, Map, Value};

pub use corvus_api::plugin::bus::Bus;
pub use corvus_api::plugin::options::{self, OptionSpec, OPTIONS_KEY, TAB_OPTION};
pub use corvus_api::plugin::shapes::{self, Shape, ShapeSet};
pub use corvus_api::plugin::{Host, Info, MapEvent, Outbox, Plugin, Reply};

use crate::net::bg::Pending;
use crate::net::http::{self, Server};

include!(concat!(env!("OUT_DIR"), "/plugin_list.rs"));

/// What the operator reads when a plugin was stopped.
pub const STOPPED: &str = "The plugin stopped after an internal error. The rest of Corvus is not affected. Restart Corvus to use the plugin again.";

/// What the operator reads when installed plugins were left out for needing a newer program.
pub const NEEDS_NEWER: &str =
    "Some installed plugins need a newer Corvus GCS and are not loaded. Update them in Settings, Plugins.";

/// A save of one option still on its way: what to put back if it fails.
struct Saving {
    entry: usize,
    before: Map<String, Value>,
    answer: Reply,
}

struct Entry {
    plugin: Box<dyn Plugin>,
    info: Info,
    specs: Vec<OptionSpec>,
    shapes: ShapeSet,
    /// Everything saved: the plugin's own state and `_options`.
    saved: Value,
    started: bool,
    /// Whether `open` has run and `close` has not.
    live: bool,
    /// Why the plugin was stopped: it panicked, and is not called again.
    failed: Option<String>,
}

impl Entry {
    fn of(plugin: Box<dyn Plugin>) -> Entry {
        let info = plugin.info();
        Entry {
            specs: options::clean(plugin.options()),
            shapes: ShapeSet::new(info.id),
            saved: json!({}),
            started: false,
            live: false,
            failed: None,
            info,
            plugin,
        }
    }
}

/// The registry.
pub struct Registry {
    server: Server,
    entries: Vec<Entry>,
    load: Option<Reply>,
    loaded: bool,
    tabs_allowed: bool,
    /// The last `GET /api/plugins`, which lists what the backend knows of.
    pub backend: Option<Value>,
    out: Outbox,
    saving: Vec<Saving>,
    option_error: Option<String>,
    setups: Vec<ssh_setup::SshSetup>,
    /// The card opened under PLUGINS.
    open: Option<usize>,
    shapes_dirty: bool,
    /// Calls from an AI client that wait on a plugin: `(token, entry, call id)`.
    mcp_waiting: Vec<(u64, usize, String)>,
    mcp_failed: Vec<(String, String)>,
    mcp_next: u64,
    bus: Bus,
    /// The plugins on offer for this release, and installing them.
    pub store: store::Store,
    /// Installed packages that did not load.
    pub refused: Vec<loader::Refused>,
    /// The plugins that came from installed packages: their id and the checksum of the module.
    packaged: Vec<(String, String)>,
    /// What runs the installed modules; `None` where it does not start.
    sandbox: Option<Arc<wasm::Sandbox>>,
    /// The installed plugins still being compiled.
    preparing: Option<preparing::Preparing>,
}

/// What was a plugin and is a part of the program now: shown where it belongs, on no list of
/// plugins, and an installed copy of it is passed over in silence.
pub const PARTS: [&str; 1] = [crate::panel::launcher::ID];

impl Registry {
    pub fn new(server: Server, ctx: &egui::Context, config: &Value) -> Registry {
        let sandbox = wasm::Sandbox::new().inspect_err(|e| eprintln!("plugins: {e}")).ok();
        // Without the sandbox: what changed is compiled with the rest, not before the window.
        if let Some(src) = store::Source::real(None) {
            store::follow_beside(&src);
        }
        let own: Vec<Box<dyn Plugin>> = vec![Box::new(crate::panel::launcher::SshLauncher::default())];
        let mut registry = match (&sandbox, loader::packages_dir()) {
            (Some(sandbox), Some(dir)) => Registry::with_packages(sandbox, server, ctx, config, own, &dir),
            _ => Registry::with_plugins(server, ctx, config, own),
        };
        registry.store = store::Store::new(sandbox.clone());
        let plugin_updates = config
            .get("updates")
            .and_then(|u| u.get("plugins"))
            .and_then(Value::as_bool)
            != Some(false);
        registry.store.set_fetch_enabled(plugin_updates);
        registry.sandbox = sandbox;
        // What the setup asked for and an earlier start could not download.
        registry.store.resume();
        registry
    }

    /// A registry of `plugins` and of the packages installed in `dir`.
    pub fn with_packages(
        sandbox: &Arc<wasm::Sandbox>,
        server: Server,
        ctx: &egui::Context,
        config: &Value,
        mut plugins: Vec<Box<dyn Plugin>>,
        dir: &std::path::Path,
    ) -> Registry {
        let taken: Vec<&str> = plugins.iter().map(|p| p.info().id).collect();
        let found = loader::scan(sandbox, dir, &taken);
        for r in &found.refused {
            eprintln!("plugin package {} not loaded: {}", r.id, r.why);
        }
        let mut packaged = Vec::new();
        for p in found.packages {
            packaged.push((p.manifest.id, p.sha256));
            plugins.push(Box::new(p.plugin));
        }
        plugins.sort_by(|a, b| {
            let (a, b) = (a.info(), b.info());
            (a.order, a.name.to_lowercase()).cmp(&(b.order, b.name.to_lowercase()))
        });
        let mut registry = Registry::with_plugins(server, ctx, config, plugins);
        registry.sandbox = Some(sandbox.clone());
        registry.packaged = packaged;
        registry.refused = found.refused;
        if !found.waiting.is_empty() {
            registry.preparing = Some(preparing::Preparing::start(sandbox.clone(), ctx, found.waiting));
        }
        registry
    }

    /// A registry of `plugins`, which need not be installed ones.
    pub fn with_plugins(
        server: Server,
        ctx: &egui::Context,
        config: &Value,
        plugins: Vec<Box<dyn Plugin>>,
    ) -> Registry {
        let entries = plugins.into_iter().map(Entry::of).collect();
        let tabs_allowed = config
            .get("ui")
            .and_then(|u| u.get("plugin_tabs"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let s = server.clone();
        Registry {
            load: Some(Pending::spawn(ctx, move || http::get_json(&s, "/api/plugins"))),
            server,
            entries,
            loaded: false,
            tabs_allowed,
            backend: None,
            out: Outbox::default(),
            saving: Vec::new(),
            option_error: None,
            setups: Vec::new(),
            open: None,
            shapes_dirty: true,
            mcp_waiting: Vec::new(),
            mcp_failed: Vec::new(),
            mcp_next: 0,
            bus: Bus::default(),
            store: store::Store::new(None),
            refused: Vec::new(),
            packaged: Vec::new(),
            sandbox: None,
            preparing: None,
        }
    }

    /// Takes in what the store did, and puts a plugin that was just installed to work at
    /// once. An update or a removal of one that runs waits for the next start: its
    /// plugin keeps running until then.
    pub fn poll_store(&mut self, ctx: &egui::Context) {
        self.store.poll(ctx);
        while let Some((id, version)) = self.store.take_installed() {
            let Some(dir) = self.store.dir().map(std::path::Path::to_path_buf) else {
                return;
            };
            self.refused.retain(|r| r.id != id);
            let name = self.store.name_of(&id);
            if self.index_of(&id).is_some() {
                let same = loader::read_manifest(&dir.join(&id))
                    .is_ok_and(|m| self.package_of(&id) == Some(m.sha256.as_str()));
                let text = if same {
                    format!("{name} {version} is installed and ready.")
                } else {
                    format!("{name} {version} is installed. Restart Corvus GCS to load it.")
                };
                self.store.say(text, true);
                continue;
            }
            let Some(sandbox) = self.sandbox.clone() else {
                self.store
                    .say(format!("{name}: plugins cannot run on this computer."), false);
                continue;
            };
            match loader::load_package(&sandbox, &dir, &id) {
                Ok(p) => {
                    if let Some(preparing) = &mut self.preparing {
                        preparing.forget(&id);
                    }
                    self.add(p);
                    self.store
                        .say(format!("{name} {version} is installed and ready."), true);
                }
                Err(r) => {
                    let text = format!("{name}: {}.", r.why);
                    self.store.say(text, false);
                    self.refused.push(r);
                }
            }
        }
    }

    /// Takes a plugin that has just started into the registry. It goes to the end of the entries,
    /// whatever its place among the cards: tabs and dialogs hold on to an entry by its index.
    fn add(&mut self, package: loader::Package) {
        let id = package.manifest.id;
        let mut e = Entry::of(Box::new(package.plugin));
        // What was saved for it, now or at an earlier time it was installed.
        if let Some(s) = self.backend.as_ref().and_then(|b| b.get("settings")?.get(&id)) {
            if s.is_object() {
                e.saved = s.clone();
            }
        }
        self.refused.retain(|r| r.id != id);
        self.packaged.push((id, package.sha256));
        self.entries.push(e);
        self.shapes_dirty = true;
    }

    /// Starts the plugins that have been compiled since the last frame.
    fn poll_preparing(&mut self) {
        let Some(preparing) = &mut self.preparing else {
            return;
        };
        let ready = preparing.take();
        if preparing.done() {
            self.preparing = None;
        }
        for result in ready {
            let Some(sandbox) = self.sandbox.clone() else {
                return;
            };
            let started = match result {
                // Installed again, or removed, while it was compiled.
                Ok(p) if self.index_of(p.id()).is_some() || !p.still_installed() => continue,
                Ok(p) => p.start(&sandbox),
                Err(refused) => Err(refused),
            };
            match started {
                Ok(package) => self.add(package),
                Err(refused) => {
                    eprintln!("plugin package {} not loaded: {}", refused.id, refused.why);
                    self.refused.push(refused);
                }
            }
        }
    }

    /// Whether an installed plugin was left out because it needs a newer Corvus GCS.
    pub fn some_need_newer(&self) -> bool {
        self.refused.iter().any(|r| r.needs_newer)
    }

    /// Whether an update or a removal of a plugin that runs waits for the next start.
    pub fn restart_due(&self, rows: &[store::Row]) -> bool {
        // From what runs: one that was installed from a file has no row any more once it is removed.
        self.packaged.iter().any(|(id, sha)| {
            rows.iter()
                .find(|r| r.id == *id)
                .and_then(|r| r.installed.as_ref())
                .is_none_or(|m| m.sha256 != *sha)
        })
    }

    /// Whether installed plugin `id` is still being compiled.
    pub fn is_preparing(&self, id: &str) -> bool {
        self.preparing.as_ref().is_some_and(|p| p.is_waiting_for(id))
    }

    /// Whether any installed plugin is still to come.
    pub fn preparing(&self) -> bool {
        self.preparing.is_some()
    }

    /// Waits for every plugin to be there, as a frame after another would.
    #[cfg(test)]
    pub fn finish_preparing(&mut self) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(600);
        while self.preparing.is_some() {
            assert!(std::time::Instant::now() < end, "the plugins were not prepared");
            self.poll_preparing();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// The entries as the operator sees them in order: by their `order`, then by name.
    fn by_place(&self) -> Vec<usize> {
        let mut all: Vec<usize> = (0..self.entries.len()).collect();
        all.sort_by_key(|&i| {
            let info = self.entries[i].info;
            (info.order, info.name.to_lowercase())
        });
        all
    }

    /// The checksum of the module plugin `id` runs from, when it came from an installed package
    /// and is not part of the program.
    pub fn package_of(&self, id: &str) -> Option<&str> {
        self.packaged.iter().find(|(p, _)| p == id).map(|(_, sha)| sha.as_str())
    }

    /// The saved settings that came with `GET /api/plugins`, or `{}`.
    fn adopt(&mut self, data: &Value) {
        if let Some(all) = data.get("settings").and_then(Value::as_object) {
            for e in &mut self.entries {
                if let Some(s) = all.get(e.info.id).filter(|s| s.is_object()) {
                    e.saved = s.clone();
                }
            }
        }
    }

    fn values_of(e: &Entry, tabs_allowed: bool) -> Map<String, Value> {
        options::values(&e.specs, &e.saved, e.info.can_tab, tabs_allowed)
    }

    /// Whether plugin `i` has a tab of its own right now.
    pub fn in_tab(&self, i: usize) -> bool {
        let e = &self.entries[i];
        e.info.can_tab && Self::values_of(e, self.tabs_allowed).get(TAB_OPTION) == Some(&json!(true))
    }

    /// The plugins that have a tab, in order.
    pub fn tabbed(&self) -> Vec<usize> {
        self.by_place().into_iter().filter(|&i| self.in_tab(i)).collect()
    }

    /// Whether `i` is a part of the program rather than a plugin.
    pub fn is_part(&self, i: usize) -> bool {
        PARTS.contains(&self.entries[i].info.id)
    }

    pub fn info(&self, i: usize) -> Info {
        self.entries[i].info
    }

    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn server(&self) -> &Server {
        &self.server
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.info.id == id)
    }

    /// Why plugin `i` was stopped, if it was.
    pub fn failure(&self, i: usize) -> Option<&str> {
        self.entries[i].failed.as_deref()
    }

    /// Runs `f` with plugin `i` and a host for it. None for a plugin that was
    /// stopped, and for one that panics in `f`, which stops it.
    fn with<R>(
        &mut self,
        i: usize,
        ctx: &egui::Context,
        state: &Value,
        f: impl FnOnce(&mut dyn Plugin, &mut Host) -> R,
    ) -> Option<R> {
        if self.entries[i].failed.is_some() {
            return None;
        }
        match crate::crash::guarded(|| self.call(i, ctx, state, f)) {
            Ok(r) => Some(r),
            Err(why) => {
                let e = &mut self.entries[i];
                e.failed = Some(why);
                e.live = false;
                e.shapes = ShapeSet::new(e.info.id);
                self.bus.retract_all(e.info.id);
                self.shapes_dirty = true;
                if self.out.pick == Some(e.info.id) {
                    self.out.pick = None;
                    self.out.cancel_pick = true;
                }
                self.out
                    .notices
                    .push((e.info.name.to_string(), "critical", STOPPED.to_string()));
                None
            }
        }
    }

    fn call<R>(
        &mut self,
        i: usize,
        ctx: &egui::Context,
        state: &Value,
        f: impl FnOnce(&mut dyn Plugin, &mut Host) -> R,
    ) -> R {
        let Registry {
            server,
            entries,
            out,
            tabs_allowed,
            bus,
            ..
        } = self;
        let e = &mut entries[i];
        let opts = Self::values_of(e, *tabs_allowed);
        let mut host = Host::new(ctx, server, state, e.info, &mut e.shapes, &mut e.saved, &opts, out, bus);
        f(e.plugin.as_mut(), &mut host)
    }

    /// One frame: takes in the answers, starts the plugins that have not been
    /// started, ticks them all.
    pub fn update(&mut self, ctx: &egui::Context, state: &Value) {
        if let Some(r) = self.load.as_ref().and_then(Pending::take) {
            self.load = None;
            if let Ok(data) = &r {
                self.adopt(data);
                self.backend = Some(data.clone());
            }
            self.loaded = true;
        }
        self.poll_saves();
        self.poll_store(ctx);
        self.poll_preparing();
        if !self.loaded {
            return;
        }
        self.refresh_live();
        for i in 0..self.entries.len() {
            if !self.entries[i].started {
                self.entries[i].started = true;
                self.with(i, ctx, state, |p, h| p.start(h));
            }
            self.with(i, ctx, state, |p, h| p.tick(h));
        }
        self.deliver_mail(ctx, state);
        self.run_setups(ctx, state);
        if self.entries.iter_mut().fold(false, |a, e| e.shapes.take_changed() | a) {
            self.shapes_dirty = true;
        }
    }

    /// The plugins that are running, for `Host::present` and the bus.
    fn refresh_live(&mut self) {
        let live: Vec<&str> = self
            .entries
            .iter()
            .filter(|e| e.failed.is_none())
            .map(|e| e.info.id)
            .collect();
        self.bus.set_live(live.into_iter());
    }

    /// Hands each plugin the messages other plugins left for it.
    fn deliver_mail(&mut self, ctx: &egui::Context, state: &Value) {
        for i in 0..self.entries.len() {
            let id = self.entries[i].info.id;
            if !self.bus.has_mail(id) {
                continue;
            }
            for (from, msg) in self.bus.take_mail(id) {
                self.with(i, ctx, state, |p, h| p.message(&from, &msg, h));
            }
        }
        self.refresh_live();
    }

    // ---- tools for an AI client (`Corvus.mcp`) ----------------------------

    /// Every plugin's tools, as the MCP window announces them.
    pub fn mcp_tools(&mut self, ctx: &egui::Context, state: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        if !self.loaded {
            return out;
        }
        for i in 0..self.entries.len() {
            let info = self.entries[i].info;
            for t in self.with(i, ctx, state, |p, h| p.mcp_tools(h)).unwrap_or_default() {
                out.push(json!({
                    "plugin": info.id, "plugin_name": info.name, "name": t.name, "title": t.title,
                    "description": t.description, "input_schema": t.input_schema,
                    "confirm": t.confirm, "read_only": t.read_only,
                }));
            }
        }
        out
    }

    /// An AI client's call (`runMcpTool`); its answer comes from `mcp_answers`.
    pub fn mcp_call(
        &mut self,
        call_id: &str,
        plugin: &str,
        tool: &str,
        args: &Value,
        ctx: &egui::Context,
        state: &Value,
    ) {
        let Some(i) = self.index_of(plugin) else {
            self.mcp_failed.push((
                call_id.to_string(),
                format!("The plugin offers no tool {tool} right now."),
            ));
            return;
        };
        self.mcp_next += 1;
        let token = self.mcp_next;
        self.with(i, ctx, state, |p, h| p.mcp_call(tool, args, token, h));
        self.mcp_waiting.push((token, i, call_id.to_string()));
    }

    /// The calls that have an answer now: `(call id, result)`.
    pub fn mcp_answers(&mut self, ctx: &egui::Context, state: &Value) -> Vec<(String, Result<Value, String>)> {
        let mut out: Vec<(String, Result<Value, String>)> = std::mem::take(&mut self.mcp_failed)
            .into_iter()
            .map(|(id, e)| (id, Err(e)))
            .collect();
        let waiting = std::mem::take(&mut self.mcp_waiting);
        let mut keep = Vec::new();
        for (token, i, id) in waiting {
            match self.with(i, ctx, state, |p, _| p.mcp_take(token)) {
                Some(Some(r)) => out.push((id, r)),
                Some(None) => keep.push((token, i, id)),
                None => out.push((id, Err(STOPPED.to_string()))),
            }
        }
        self.mcp_waiting = keep;
        out
    }

    /// The login dialogs plugins asked for, one per connection name.
    fn run_setups(&mut self, ctx: &egui::Context, state: &Value) {
        for (owner, tag, need) in std::mem::take(&mut self.out.ssh_setups) {
            let asker = ssh_setup::Asker { owner, tag };
            match self.setups.iter_mut().find(|s| s.need.name == need.name) {
                Some(s) => s.askers.push(asker),
                None => self
                    .setups
                    .push(ssh_setup::SshSetup::new(ctx, &self.server, need, asker)),
            }
        }
        let server = self.server.clone();
        let mut done: Vec<(usize, bool)> = Vec::new();
        for (i, s) in self.setups.iter_mut().enumerate() {
            match s.show(ctx, &server) {
                ssh_setup::Outcome::Open => {}
                ssh_setup::Outcome::Saved => done.push((i, true)),
                ssh_setup::Outcome::Cancelled => done.push((i, false)),
            }
        }
        for (i, saved) in done.into_iter().rev() {
            let s = self.setups.remove(i);
            for a in s.askers {
                if let Some(k) = self.index_of(a.owner) {
                    self.with(k, ctx, state, |p, h| p.ssh_setup_done(a.tag, saved, h));
                }
            }
        }
    }

    /// Every plugin's shapes, when they changed since the last call.
    pub fn take_shapes(&mut self) -> Option<Vec<Shape>> {
        std::mem::take(&mut self.shapes_dirty).then(|| {
            self.entries
                .iter()
                .flat_map(|e| e.shapes.shapes().iter().cloned())
                .collect()
        })
    }

    pub fn take_out(&mut self) -> Outbox {
        std::mem::take(&mut self.out)
    }

    /// Hands a map event to the plugin that owns the shape (or the pick).
    pub fn dispatch(&mut self, ctx: &egui::Context, state: &Value, owner: &str, event: MapEvent) {
        if let Some(i) = self.index_of(owner) {
            self.with(i, ctx, state, |p, h| p.map_event(event, h));
        }
    }

    // ---- views --------------------------------------------------------------

    /// Brings plugin `i`'s view up if it is not.
    pub(crate) fn ensure_live(&mut self, i: usize, ctx: &egui::Context, state: &Value) {
        if !self.entries[i].live {
            self.entries[i].live = true;
            self.with(i, ctx, state, |p, h| p.open(h));
        }
    }

    pub(crate) fn end_live(&mut self, i: usize, ctx: &egui::Context, state: &Value) {
        if self.entries[i].live {
            self.entries[i].live = false;
            self.with(i, ctx, state, |p, h| p.close(h));
        }
    }

    /// Opens the card of plugin `i` under PLUGINS, closing the one open.
    pub(crate) fn open_card(&mut self, i: usize, ctx: &egui::Context, state: &Value) {
        if self.open == Some(i) {
            return;
        }
        self.close_card(ctx, state);
        self.open = Some(i);
        self.ensure_live(i, ctx, state);
    }

    pub(crate) fn close_card(&mut self, ctx: &egui::Context, state: &Value) {
        if let Some(i) = self.open.take() {
            self.end_live(i, ctx, state);
        }
    }

    /// A plugin that moved into a tab leaves the card; one that left its tab
    /// is closed with it (`syncTabs`).
    fn sync_tabs(&mut self) {
        for i in 0..self.entries.len() {
            if self.in_tab(i) && self.open == Some(i) {
                self.open = None;
                self.entries[i].live = false;
            }
        }
    }

    // ---- options --------------------------------------------------------------

    /// The schema the dialog shows (the tab switch first) and the values.
    pub fn option_form(&self, i: usize) -> (Vec<OptionSpec>, Map<String, Value>) {
        let e = &self.entries[i];
        let mut schema = e.specs.clone();
        if e.info.can_tab {
            schema.insert(0, options::tab_spec());
        }
        (schema, Self::values_of(e, self.tabs_allowed))
    }

    /// Whether the gear shows: the plugin has options or can have a tab.
    pub fn has_options(&self, i: usize) -> bool {
        let e = &self.entries[i];
        e.info.can_tab || !e.specs.is_empty()
    }

    /// `setOption`: in force at once, saved through `/api/plugins/settings`,
    /// taken back by [`Registry::poll_saves`] if the save fails.
    pub fn set_option(
        &mut self,
        ctx: &egui::Context,
        state: &Value,
        i: usize,
        key: &str,
        value: &Value,
    ) -> Result<(), String> {
        let spec = {
            let e = &self.entries[i];
            if key == TAB_OPTION && e.info.can_tab {
                options::tab_spec()
            } else {
                e.specs
                    .iter()
                    .find(|o| o.key == key)
                    .cloned()
                    .ok_or(format!("No option {key}."))?
            }
        };
        let next = options::coerce(&spec, value).ok_or(format!("Not a valid value for {}.", spec.label))?;
        let before = options::saved(&self.entries[i].saved);
        let mut after = before.clone();
        after.insert(key.to_string(), next);
        self.apply_options(i, after.clone(), key, ctx, state);
        let server = self.server.clone();
        let body = json!({"id": self.entries[i].info.id, "settings": {OPTIONS_KEY: after}});
        self.saving.push(Saving {
            entry: i,
            before,
            answer: Pending::spawn(ctx, move || http::post_json(&server, "/api/plugins/settings", &body)),
        });
        Ok(())
    }

    fn apply_options(&mut self, i: usize, opts: Map<String, Value>, key: &str, ctx: &egui::Context, state: &Value) {
        if let Some(o) = self.entries[i].saved.as_object_mut() {
            o.insert(OPTIONS_KEY.into(), Value::Object(opts));
        } else {
            self.entries[i].saved = json!({ OPTIONS_KEY: opts });
        }
        if key == TAB_OPTION {
            if self.in_tab(i) {
                self.sync_tabs();
            } else {
                self.end_live(i, ctx, state);
            }
        } else {
            self.with(i, ctx, state, |p, h| p.options_changed(h));
        }
        self.shapes_dirty = true;
    }

    /// Takes in the answers to option saves; a refused one is put back.
    pub fn poll_saves(&mut self) {
        let mut undo = Vec::new();
        self.saving.retain(|s| match s.answer.take() {
            None => true,
            Some(Ok(r)) if r.get("ok") != Some(&json!(false)) && r.get("error").is_none() => false,
            Some(Ok(r)) => {
                let e = r
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Could not save the setting.");
                undo.push((s.entry, s.before.clone(), e.to_string()));
                false
            }
            Some(Err(e)) => {
                let e = if e.is_empty() {
                    "Could not save the setting.".into()
                } else {
                    e
                };
                undo.push((s.entry, s.before.clone(), e));
                false
            }
        });
        for (i, before, msg) in undo {
            if let Some(o) = self.entries[i].saved.as_object_mut() {
                o.insert(OPTIONS_KEY.into(), Value::Object(before));
            }
            self.option_error = Some(msg);
            self.shapes_dirty = true;
        }
    }

    /// Ends every plugin's view.
    pub fn shut_down(&mut self, ctx: &egui::Context, state: &Value) {
        // Waits for the module being compiled and starts no other.
        self.preparing = None;
        for i in 0..self.entries.len() {
            self.end_live(i, ctx, state);
        }
        self.open = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plugin that panics where it is told to.
    struct Faulty {
        id: &'static str,
        panic_in_tick: bool,
        ticks: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Plugin for Faulty {
        fn info(&self) -> Info {
            Info {
                id: self.id,
                name: "Faulty",
                icon: "puzzle",
                description: "",
                version: "1.0.0",
                order: 1,
                can_tab: false,
            }
        }
        fn start(&mut self, h: &mut Host) {
            h.map().line(
                "mark",
                &[[11.0, 48.0], [11.1, 48.1]],
                shapes::Style::color(egui::Color32::RED),
                None,
                false,
            );
        }
        fn tick(&mut self, _h: &mut Host) {
            self.ticks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert!(!self.panic_in_tick, "a plugin bug");
        }
        fn show(&mut self, _ui: &mut egui::Ui, _area: egui::Rect, _h: &mut Host) -> f32 {
            0.0
        }
        fn mcp_take(&mut self, _token: u64) -> Option<Result<Value, String>> {
            None
        }
    }

    /// One from a file is on no list, so nothing of it is left there once it is removed.
    #[test]
    fn a_restart_is_due_while_something_else_runs_than_what_is_installed() {
        let row = |id: &str, sha256: &str| store::Row {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            version: "1.0.0".into(),
            offer: None,
            installed: Some(loader::Installed {
                sha256: sha256.into(),
                ..Default::default()
            }),
            permissions: Vec::new(),
            why_not: None,
            too_new: None,
            later: None,
        };
        let ctx = egui::Context::default();
        let mut r = Registry::with_plugins(Server::local(1), &ctx, &json!({}), Vec::new());
        assert!(!r.restart_due(&[row("new", "a")]), "a new one starts at once");
        r.packaged = vec![("from-file".into(), "a".into())];
        assert!(!r.restart_due(&[row("from-file", "a")]));
        assert!(r.restart_due(&[row("from-file", "b")]), "updated");
        assert!(r.restart_due(&[]), "removed");
    }

    #[test]
    fn what_became_a_part_of_the_program_is_on_no_list_of_plugins() {
        let part: Box<dyn Plugin> = Box::new(crate::panel::launcher::SshLauncher::default());
        let ctx = egui::Context::default();
        let r = Registry::with_plugins(Server::local(1), &ctx, &json!({}), vec![part]);
        let i = r.index_of(crate::panel::launcher::ID).unwrap();
        assert!(r.is_part(i) && !r.in_tab(i) && !r.has_options(i));
        let listed = [json!({"id": "ssh-launcher", "version": "1.3.0", "source": "bundled"})];
        assert!(crate::settings::model::plugin_rows(&listed, &r).is_empty());
        assert!(OFFERED.iter().all(|o| !PARTS.contains(&o.id)));
        // A copy from the time it was a plugin is not loaded, and no list says so.
        let dir = std::env::temp_dir().join(format!("corvus-part-{}", std::process::id()));
        let folder = dir.join("ssh-launcher");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join(loader::MANIFEST),
            r#"{"id": "ssh-launcher", "version": "1.3.0", "library": "x.lib", "sha256": "00"}"#,
        )
        .unwrap();
        let sandbox = wasm::testlib::sandbox();
        let found = loader::installed(&sandbox, &dir, &PARTS);
        assert!(found.packages.is_empty() && found.refused.is_empty());
        let r = Registry::with_packages(&sandbox, Server::local(1), &ctx, &json!({}), Vec::new(), &dir);
        assert!(r.refused.is_empty());
        assert!(crate::settings::model::plugin_rows(&[], &r).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_shows_the_version_that_runs() {
        let plugin: Box<dyn Plugin> = Box::new(Faulty {
            id: "good",
            panic_in_tick: false,
            ticks: Default::default(),
        });
        let ctx = egui::Context::default();
        let r = Registry::with_plugins(Server::local(1), &ctx, &json!({}), vec![plugin]);
        let listed = [json!({"id": "good", "version": "0.9.0", "source": "bundled"})];
        let rows = crate::settings::model::plugin_rows(&listed, &r);
        assert_eq!((rows.len(), &rows[0]["version"]), (1, &json!("1.0.0")));
    }

    #[test]
    fn a_plugin_that_panics_is_stopped_and_the_others_carry_on() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (bad, good) = (
            std::sync::Arc::new(AtomicUsize::new(0)),
            std::sync::Arc::new(AtomicUsize::new(0)),
        );
        let plugins: Vec<Box<dyn Plugin>> = vec![
            Box::new(Faulty {
                id: "bad",
                panic_in_tick: true,
                ticks: bad.clone(),
            }),
            Box::new(Faulty {
                id: "good",
                panic_in_tick: false,
                ticks: good.clone(),
            }),
        ];
        let ctx = egui::Context::default();
        let mut r = Registry::with_plugins(Server::local(1), &ctx, &json!({}), plugins);
        r.load = None;
        r.loaded = true;
        let state = json!({});
        for _ in 0..3 {
            r.update(&ctx, &state);
        }
        assert_eq!(bad.load(Ordering::SeqCst), 1, "a stopped plugin is not called again");
        assert_eq!(good.load(Ordering::SeqCst), 3);
        assert!(r.failure(0).is_some_and(|why| why.contains("a plugin bug")));
        assert_eq!(r.failure(1), None);
        let out = r.take_out();
        assert_eq!(out.notices.len(), 1, "the operator is told once");
        assert_eq!((out.notices[0].0.as_str(), out.notices[0].1), ("Faulty", "critical"));
        let shapes = r.take_shapes().expect("the shapes changed");
        assert_eq!(
            shapes.len(),
            1,
            "the stopped plugin's line left the map, the other one's stays"
        );
        // An AI client waiting on the stopped plugin gets an answer, not silence.
        r.mcp_call("c1", "bad", "anything", &json!({}), &ctx, &state);
        r.mcp_call("c2", "good", "anything", &json!({}), &ctx, &state);
        let answers = r.mcp_answers(&ctx, &state);
        assert_eq!(answers.len(), 1);
        assert_eq!(
            (answers[0].0.as_str(), answers[0].1.clone()),
            ("c1", Err(STOPPED.to_string()))
        );
    }

    /// Publishes a list, then reads another plugin's list and takes messages.
    struct Talker {
        id: &'static str,
        publish: bool,
        crash: std::sync::Arc<std::sync::atomic::AtomicBool>,
        seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl Plugin for Talker {
        fn info(&self) -> Info {
            Info {
                id: self.id,
                name: "Talker",
                icon: "puzzle",
                description: "",
                version: "1.0.0",
                order: 1,
                can_tab: false,
            }
        }
        fn tick(&mut self, h: &mut Host) {
            assert!(!self.crash.load(std::sync::atomic::Ordering::SeqCst), "a plugin bug");
            if self.publish {
                h.publish("list", json!([1, 2]));
            }
            let other = if self.id == "a" { "b/list" } else { "a/list" };
            let line = format!(
                "{} {:?} {}",
                h.present("a") && h.present("b"),
                h.read(other),
                h.revision(other) > 0
            );
            if let Ok(mut s) = self.seen.lock() {
                if s.last() != Some(&line) {
                    s.push(line);
                }
            }
        }
        fn message(&mut self, from: &str, msg: &Value, _h: &mut Host) {
            if let Ok(mut s) = self.seen.lock() {
                s.push(format!("mail from {from}: {msg}"));
            }
        }
        fn show(&mut self, _ui: &mut egui::Ui, _area: egui::Rect, _h: &mut Host) -> f32 {
            0.0
        }
    }

    #[test]
    fn plugins_work_together_when_both_run_and_alone_when_one_does_not() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        let (crash, seen_a, seen_b) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
        );
        let off = Arc::new(AtomicBool::new(false));
        let plugins: Vec<Box<dyn Plugin>> = vec![
            Box::new(Talker {
                id: "a",
                publish: true,
                crash: off.clone(),
                seen: seen_a.clone(),
            }),
            Box::new(Talker {
                id: "b",
                publish: false,
                crash: crash.clone(),
                seen: seen_b.clone(),
            }),
        ];
        let ctx = egui::Context::default();
        let mut r = Registry::with_plugins(Server::local(1), &ctx, &json!({}), plugins);
        r.load = None;
        r.loaded = true;
        let state = json!({});
        r.update(&ctx, &state);
        r.update(&ctx, &state);
        assert_eq!(
            seen_b.lock().unwrap().last().map(String::as_str),
            Some("true Some(Array [Number(1), Number(2)]) true"),
            "b reads what a published"
        );
        assert!(r.bus.send("b", "a", json!({"op": "x"})));
        r.update(&ctx, &state);
        assert!(seen_a.lock().unwrap().iter().any(|l| l == r#"mail from b: {"op":"x"}"#));
        crash.store(true, Ordering::SeqCst);
        r.update(&ctx, &state);
        assert!(r.failure(1).is_some());
        r.update(&ctx, &state);
        assert!(!r.bus.send("a", "b", json!({})), "a stopped plugin gets no mail");
        assert_eq!(
            seen_a.lock().unwrap().last().map(String::as_str),
            Some("false None false"),
            "a goes on alone when b is gone"
        );
        crash.store(false, Ordering::SeqCst);
        let mut r = Registry::with_plugins(
            Server::local(1),
            &ctx,
            &json!({}),
            vec![Box::new(Talker {
                id: "b",
                publish: false,
                crash: off,
                seen: seen_b.clone(),
            })],
        );
        r.load = None;
        r.loaded = true;
        r.update(&ctx, &state);
        assert_eq!(
            seen_b.lock().unwrap().last().map(String::as_str),
            Some("false None false"),
            "b goes on alone when a is not installed"
        );
    }

    #[test]
    fn plugin_ids_are_safe_folder_names() {
        for o in OFFERED {
            let id = o.id;
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'),
                "{id}"
            );
            assert!(!id.starts_with('.'));
        }
    }
}
