//! Flight Review and Telemetry Review (`buildReview`, `buildTlogReview`,
//! `renderReview` of `python/src/js/analysis.js`): the backend reads one log into a
//! summary, the flight modes, findings, plots and the aircraft's own
//! messages, and this draws them in that order. The ground track has the web's
//! Chart / Satellite switch, and the path by speed (`trackmap.rs`).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};
use serde_json::{json, Value};

use super::compare::{Comparing, Log};
use super::notes::{self, Draft, Pressed};
use super::plot::{self, Band, Extras, Mark, Plot, PlotState};
use super::plotview::Plotting;
use super::report::{self, Export};
use super::signals::{self, Details, Note, Source};
use super::templates::Templates;
use super::trackmap::{self, Imagery, TrackMap};
use super::tracks;
use super::{lists, model, AnalysisPage, View};
use crate::data::units::Units;
use crate::map::speed;
use crate::net::bg::Pending;
use crate::net::http::{self, Server};
use crate::ui::card::{self, Look};
use crate::ui::chip::Chip;
use crate::ui::form::{self, Form};
use crate::ui::kit::{self, Button, Choice, Variant};
use crate::ui::message::Tone;
use crate::ui::segmented::{self, Segment};
use crate::ui::style::{self, Weight};

/// One log read into what the page shows.
pub struct ReviewData {
    pub summary: Value,
    pub modes: Vec<Value>,
    pub bands: Vec<Band>,
    pub findings: Vec<Value>,
    pub plots: Vec<Plot>,
    pub states: Vec<PlotState>,
    pub views: Vec<PlotView>,
    pub groups: Vec<String>,
    pub messages: Vec<Value>,
    /// From the first arming to the last disarming.
    pub armed: Option<(f64, f64)>,
}

/// Which view of a plot is up, and the map once it has been asked for. The
/// map is built on the first press, not with the card, and goes with the
/// review.
#[derive(Default)]
pub struct PlotView {
    shown: tracks::View,
    map: Option<TrackMap>,
}

fn list(v: &Value, key: &str) -> Vec<Value> {
    v.get(key).and_then(Value::as_array).cloned().unwrap_or_default()
}

impl ReviewData {
    /// The backend's review payload.
    pub fn from_json(v: &Value) -> ReviewData {
        let modes = list(v, "modes");
        let bands = modes
            .iter()
            .map(|m| {
                let name = m.get("mode").and_then(Value::as_str).unwrap_or("");
                Band {
                    start: m.get("start").and_then(Value::as_f64).unwrap_or(0.0),
                    end: m.get("end").and_then(Value::as_f64).unwrap_or(0.0),
                    label: name.to_string(),
                    color: model::mode_color(name),
                }
            })
            .collect();
        let plots: Vec<Plot> = list(v, "plots").iter().map(Plot::from_json).collect();
        let mut groups: Vec<String> = list(v, "groups")
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        // a plot grouped under a name the backend did not list is still drawn
        for p in &plots {
            if !groups.contains(&p.group) {
                groups.push(p.group.clone());
            }
        }
        ReviewData {
            summary: v.get("summary").cloned().unwrap_or(Value::Null),
            modes,
            bands,
            findings: list(v, "findings"),
            states: plots.iter().map(|_| PlotState::default()).collect(),
            views: plots.iter().map(|_| PlotView::default()).collect(),
            plots,
            groups,
            messages: list(v, "messages"),
            armed: {
                let armed = list(v, "armed");
                let edge = |s: Option<&Value>, k: &str| s?.get(k)?.as_f64();
                edge(armed.first(), "start").zip(edge(armed.last(), "end"))
            },
        }
    }

    /// The findings that need reading, most severe first, and the notes.
    pub fn ranked(&self) -> (Ranked<'_>, Ranked<'_>) {
        let level = |f: &Value| f.get("level").and_then(Value::as_str).unwrap_or("ok").to_string();
        let mut all: Vec<(usize, &Value)> = self.findings.iter().enumerate().collect();
        all.sort_by_key(|(_, f)| model::finding_rank(&level(f)));
        all.into_iter().partition(|(_, f)| level(f) != "note")
    }
}

/// Findings with their place in the list.
pub type Ranked<'a> = Vec<(usize, &'a Value)>;

/// What the review views hold between frames.
pub struct Review {
    server: Server,
    load: Option<Pending<Result<Value, String>>>,
    label: String,
    note: (String, bool),
    data: Option<ReviewData>,
    pick: String,
    open: HashSet<usize>,
    notes_open: bool,
    msg_filter: String,
    group_y: HashMap<String, f32>,
    /// The log under review, and what it holds beside the review.
    pub source: Option<Source>,
    details: Option<Details>,
    details_load: Option<Pending<Result<Value, String>>>,
    details_error: String,
    pub tab: Tab,
    pub notes: Vec<Note>,
    notes_load: Option<Pending<Result<Value, String>>>,
    notes_error: String,
    /// The next press in a time plot sets a note.
    placing: bool,
    draft: Option<Draft>,
    plotting: Plotting,
    comparing: Comparing,
    pub templates: Templates,
    export: Option<Export>,
    /// What became of the last export, and whether it failed.
    exported: (String, bool),
}

/// The views of one log.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Tab {
    #[default]
    Review,
    Plot,
    Compare,
}

impl Review {
    pub fn new(server: Server) -> Review {
        Review {
            server,
            load: None,
            label: String::new(),
            note: (String::new(), false),
            data: None,
            pick: String::new(),
            open: HashSet::new(),
            notes_open: false,
            msg_filter: "all".into(),
            group_y: HashMap::new(),
            source: None,
            details: None,
            details_load: None,
            details_error: String::new(),
            tab: Tab::Review,
            notes: Vec::new(),
            notes_load: None,
            notes_error: String::new(),
            placing: false,
            draft: None,
            plotting: Plotting::default(),
            comparing: Comparing::default(),
            templates: Templates::default(),
            export: None,
            exported: (String::new(), false),
        }
    }

    /// Forgets the details and the notes of the log that was open.
    fn drop_details(&mut self) {
        self.source = None;
        self.details = None;
        self.details_load = None;
        self.details_error.clear();
        self.notes.clear();
        self.notes_load = None;
        self.notes_error.clear();
        self.placing = false;
        self.draft = None;
        self.plotting.new_log();
        self.comparing = Comparing::default();
        self.export = None;
        self.exported = (String::new(), false);
    }

    fn export_dialog(&mut self, ctx: &egui::Context) {
        let Some(export) = self.export.as_mut() else {
            return;
        };
        let Some(save) = export.show(ctx) else {
            return;
        };
        let parts = export.parts;
        let kept = self.export.take();
        if !save {
            return;
        }
        let filter = crate::ui::filepicker::Filter {
            name: "PDF",
            extensions: &["pdf"],
        };
        let name = report::file_name(&self.label);
        let Some(path) = crate::ui::filepicker::save_file("Save as PDF", &name, Some(filter), None) else {
            self.export = kept;
            return;
        };
        let message = kept.map(|e| e.message).unwrap_or_default();
        self.exported = match self.pdf(&parts, &message).map(|file| std::fs::write(&path, file)) {
            Some(Ok(())) => {
                let path = path.to_string_lossy();
                (crate::i18n::tr_fmt("Saved to {path}", &[("path", &path)]), false)
            }
            Some(Err(e)) => (
                crate::i18n::tr_fmt("The PDF could not be saved: {error}", &[("error", &e.to_string())]),
                true,
            ),
            None => (String::new(), false),
        };
    }

    /// The review on paper, as it is open now.
    fn pdf(&self, parts: &report::Parts, message: &str) -> Option<Vec<u8>> {
        let labels = self.comparing.labels();
        let logs = self.main_log().map(|m| self.comparing.logs(m, &labels));
        let company = crate::net::http::get_bytes(&self.server, "/api/branding/logo");
        // asked at the moment of saving, so the switch in Settings holds at once
        let unstamped = crate::net::http::get_json(&self.server, "/api/config")
            .is_ok_and(|v| !crate::settings::model::pdf_version_of(&crate::app::unwrap_config(&v)));
        let version = if unstamped { "" } else { corvus_core::version::version() };
        let content = report::Content {
            name: &self.label,
            message,
            data: self.data.as_ref()?,
            notes: &self.notes,
            own: (&self.plotting.diagrams, self.plotting.view),
            logs: logs.unwrap_or_default(),
            compared: (&self.comparing.diagrams, self.comparing.view),
            track: self.comparing.tracks.drawn.as_ref(),
            company: company.as_deref(),
        };
        Some(report::build(&content, parts, version))
    }

    /// The open log as the comparison takes it.
    fn main_log(&self) -> Option<Log<'_>> {
        Some(Log {
            label: &self.label,
            data: self.data.as_ref()?,
            details: self.details.as_ref()?,
            notes: &self.notes,
            shift: 0.0,
            slot: 0,
        })
    }

    /// Drops what was read, and abandons a read still in flight.
    pub fn clear(&mut self) {
        self.load = None;
        self.data = None;
        self.note = (String::new(), false);
        self.drop_details();
        self.plotting = Plotting::default();
        self.tab = Tab::Review;
        self.label.clear();
        self.open.clear();
        self.notes_open = false;
    }

    fn start(&mut self, label: &str, work: impl FnOnce() -> Result<Value, String> + Send + 'static) {
        self.data = None;
        self.drop_details();
        self.open.clear();
        self.notes_open = false;
        self.label = label.to_string();
        self.note = (String::new(), false);
        self.load = Some(Pending::spawn(&egui::Context::default(), work));
    }

    /// An on-board log from the download folder.
    pub fn load_log(&mut self, name: &str) {
        self.pick = name.to_string();
        self.read(Source::Saved(name.to_string()));
    }

    /// A tlog Corvus recorded.
    pub fn load_tlog(&mut self, name: &str) {
        self.read(Source::Tlog(name.to_string()));
    }

    /// An on-board log from anywhere on this computer.
    pub fn load_file(&mut self, raw: &str) {
        let raw = raw.trim().trim_matches('"');
        self.read(Source::File(crate::ui::filepicker::expand_home(raw)));
    }

    fn read(&mut self, source: Source) {
        let (server, from) = (self.server.clone(), source.clone());
        self.start(&source.label(), move || from.ask(&server, "review", ""));
        self.source = Some(source);
    }

    /// Whether the operator is writing something that opening another log would lose.
    pub fn holds_work(&self) -> bool {
        self.draft.is_some() || self.export.is_some() || self.placing || self.templates.naming()
    }

    /// Whether `source` is the log on the page, read or being read.
    pub fn is_on(&self, source: &Source) -> bool {
        self.source.as_ref() == Some(source) && (self.data.is_some() || self.load.is_some())
    }

    /// Shows the open log the way an AI client asked for, beside `others`.
    pub fn present(&mut self, ctx: &egui::Context, shown: &super::Shown, others: Vec<Source>) {
        self.tab = shown.tab();
        match self.tab {
            Tab::Review => {}
            Tab::Plot => {
                self.templates.chosen = shown.template.clone();
                self.plotting.present(&shown.signals, shown.range);
            }
            Tab::Compare => {
                self.templates.chosen = shown.template.clone();
                self.comparing = Comparing::default();
                self.comparing
                    .present(ctx, &self.server, others, &shown.signals, shown.range);
            }
        }
    }

    /// The notes of the logs `ids` were changed elsewhere.
    pub fn notes_changed(&mut self, ctx: &egui::Context, ids: &[String]) {
        let Some(id) = self.details.as_ref().map(|d| &d.id).filter(|id| ids.contains(id)) else {
            return;
        };
        if self.notes_load.is_none() {
            let (server, path) = (self.server.clone(), format!("/api/logs/notes?id={id}"));
            self.notes_load = Some(Pending::spawn(ctx, move || http::get_json(&server, &path)));
        }
    }

    /// Whether a review is on the page.
    pub fn has_data(&self) -> bool {
        self.data.is_some()
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(r) = self.load.as_ref().and_then(Pending::take) {
            self.load = None;
            match r {
                Ok(v) => {
                    self.data = Some(ReviewData::from_json(&v));
                    if let Some(source) = self.source.clone() {
                        let server = self.server.clone();
                        self.details_load = Some(Pending::spawn(ctx, move || source.ask(&server, "explore", "")));
                    }
                }
                Err(e) => {
                    self.note = (
                        if e.is_empty() {
                            "Could not read that log".into()
                        } else {
                            e
                        },
                        true,
                    );
                }
            }
        }
        if let Some(r) = self.details_load.as_ref().and_then(Pending::take) {
            self.details_load = None;
            match r {
                Ok(v) => {
                    let details = Details::from_json(&v);
                    let (server, path) = (self.server.clone(), format!("/api/logs/notes?id={}", details.id));
                    self.notes_load = Some(Pending::spawn(ctx, move || http::get_json(&server, &path)));
                    self.details = Some(details);
                }
                Err(e) => self.details_error = e,
            }
        }
        if let Some(r) = self.notes_load.as_ref().and_then(Pending::take) {
            self.notes_load = None;
            match r {
                Ok(v) => {
                    self.notes = signals::notes_from(&v);
                    self.notes_error.clear();
                }
                Err(e) => self.notes_error = e,
            }
        }
        if self.details_load.is_some() || self.notes_load.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn change_notes(&mut self, ctx: &egui::Context, mut change: Value) {
        let Some(details) = &self.details else {
            return;
        };
        change["id"] = details.id.as_str().into();
        change["log"] = self.label.as_str().into();
        let server = self.server.clone();
        self.notes_load = Some(Pending::spawn(ctx, move || {
            http::post_json(&server, "/api/logs/notes", &change)
        }));
    }

    /// A moment was chosen in a plot: the note there is written next.
    fn place(&mut self, at: (f64, f64)) {
        self.placing = false;
        self.draft = Some(Draft {
            id: None,
            from: at.0,
            to: at.1,
            text: String::new(),
        });
    }

    fn pressed(&mut self, ctx: &egui::Context, act: Pressed) {
        let find = |id: i64| self.notes.iter().find(|n| n.id == id).cloned();
        match act {
            Pressed::Add => self.placing = !self.placing,
            Pressed::Edit(id) => {
                self.draft = find(id).map(|n| Draft {
                    id: Some(n.id),
                    from: n.from,
                    to: n.to,
                    text: n.text,
                });
            }
            Pressed::Remove(id) => self.change_notes(ctx, json!({"remove": id})),
            Pressed::Compare(id) => {
                let Some(n) = find(id) else { return };
                let mut comparing = std::mem::take(&mut self.comparing);
                if let Some(main) = self.main_log() {
                    comparing.focus(&main, notes::surroundings(&n));
                }
                self.comparing = comparing;
                self.tab = Tab::Compare;
            }
        }
    }

    fn note_dialog(&mut self, ctx: &egui::Context) {
        let Some(draft) = self.draft.as_mut() else {
            return;
        };
        match notes::dialog(ctx, draft) {
            Some(true) => {
                let d = self.draft.take();
                if let Some(d) = d {
                    let mut note = json!({"from": d.from, "to": d.to, "text": d.text.trim()});
                    if let Some(id) = d.id {
                        note["id"] = id.into();
                    }
                    self.change_notes(ctx, json!({"note": note}));
                }
            }
            Some(false) => self.draft = None,
            None => {}
        }
    }
}

fn level_colors(level: &str) -> (Color32, Color32, Color32) {
    match level {
        "ok" => (style::healthy(), style::healthy_dark(), style::healthy()),
        "warning" => (style::warning(), style::warning_dark(), style::warning()),
        "critical" => (style::critical(), style::critical_dark(), style::critical()),
        _ => (style::text_2(), style::surface_2(), style::border_soft()),
    }
}

fn hexc(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

impl AnalysisPage {
    pub(super) fn review_view(
        &mut self,
        ui: &mut egui::Ui,
        f: &mut Form,
        tlog: bool,
        units: &Units,
        imagery: &Imagery,
    ) {
        let _ = units;
        self.review.poll(ui.ctx());
        let loading = self.review.load.is_some();
        if loading {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        if self.back(ui, f, if tlog { "Recorded tlogs" } else { "Analysis" }) {
            self.set_view(if tlog { View::Tlog } else { View::Tiles });
            return;
        }
        // the picker card; the Compare tile's also offers the recordings, as
        // the comparison itself does
        let compare = self.view == View::Compare;
        let title = match (tlog, compare) {
            (true, _) => "Telemetry Review",
            (false, true) => "Compare flights",
            (false, false) => "Flight Review",
        };
        if !(compare && self.review.data.is_some()) {
            self.picker_card(ui, f, tlog, compare, title, loading);
        }
        // what was read
        if loading {
            let g = style::galley(
                ui,
                &format!("Reading {}. This takes a moment for a long flight.", self.review.label),
                12.0,
                Weight::W400,
                style::text_3(),
                0.0,
            );
            let r = f.rect(26.0 * 2.0 + g.size().y + 16.0);
            card::paint(ui.painter(), r, Look::Page);
            ui.painter().galley(
                Pos2::new(r.center().x - g.size().x / 2.0, r.top() + 26.0),
                g.clone(),
                style::text_3(),
            );
            let t = ui.input(|i| i.time) as f32;
            let sweep = (t * 0.77).fract();
            let line = Rect::from_center_size(
                Pos2::new(r.center().x, r.top() + 26.0 + g.size().y + 14.0),
                Vec2::new(200.0, 2.0),
            );
            ui.painter().rect_filled(line, 2, style::nav().gamma_multiply(0.16));
            let w = 90.0;
            let x = line.left() - w / 2.0 + (200.0 + w) * sweep;
            ui.painter().with_clip_rect(line).rect_filled(
                Rect::from_center_size(Pos2::new(x, line.center().y), Vec2::new(w, 2.0)),
                2,
                style::nav(),
            );
            f.y = r.bottom();
            return;
        }
        if self.review.data.is_some() {
            self.tabs_row(ui, f);
            match self.review.tab {
                Tab::Review => self.draw_review(ui, f, imagery),
                Tab::Plot => self.draw_plot(ui, f),
                Tab::Compare => self.draw_compare(ui, f, imagery),
            }
            self.review.note_dialog(ui.ctx());
            self.review.export_dialog(ui.ctx());
        }
    }

    /// The card a log is chosen on.
    fn picker_card(&mut self, ui: &mut egui::Ui, f: &mut Form, tlog: bool, compare: bool, title: &str, loading: bool) {
        let slot = card::reserve(ui.painter());
        let top = f.y;
        let mut inner = Form::new(f.x + 19.0, top + 19.0, f.w - 38.0);
        let (_, th) = form::head_title(ui, Pos2::new(inner.x, inner.y), title);
        inner.y += th + 10.0;
        // read once; with a log open the room belongs to the log
        if self.review.data.is_none() {
            let (short, long) = if tlog {
                (
                    "What Corvus heard over the link, plotted.",
                    "What Corvus heard over the link, plotted. Lower rate than a ULog and without motor or per-IMU data, but it exists for every session, including the ones where the ULog never came off the aircraft, and it is the only log that can show the radio link itself.",
                )
            } else if compare {
                (
                    "Open the first flight log. The others are added next.",
                    "Pick a downloaded flight log or a recorded tlog, or open a log from anywhere on this computer. It opens on the Compare tab, where up to three more logs join it.",
                )
            } else {
                (
                    "Open a flight log. It is read on this computer only.",
                    "Pick a downloaded flight log (PX4 ULog or ArduPilot DataFlash), or open one from anywhere on this computer. Corvus reads it locally (nothing leaves this machine) and plots the handful of things that decide whether a flight was healthy.",
                )
            };
            // thinner than `form::box_note`: it is only ever one line
            let g = kit::wrapped_weight(ui, short, 12.0, Weight::W400, style::text_2(), inner.w - 50.0, 1.55);
            let r = inner.rect(g.size().y + 12.0);
            card::paint(ui.painter(), r, Look::Tone(Tone::Plain));
            let at = Pos2::new(r.left() + 15.0 + g.size().x + 14.0, r.center().y);
            ui.painter().galley(r.min + Vec2::new(15.0, 6.0), g, style::text_2());
            inner.y = r.bottom();
            crate::ui::popover::info(ui, at, title, long, "reviewinfo");
            inner.skip(10.0);
        }
        let mut go: Option<String> = None;
        let mut file: Option<String> = None;
        if !tlog {
            let mut saved = self.saved();
            let recordings = if compare { self.tlogs() } else { Vec::new() };
            saved.extend(recordings.iter().cloned());
            let choices: Vec<Choice> = if saved.is_empty() {
                vec![Choice::new("", "No downloaded logs yet")]
            } else {
                saved
                    .iter()
                    .map(|s| {
                        let g = |k: &str| s.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                        Choice::new(
                            s.get("name").and_then(Value::as_str).unwrap_or(""),
                            format!(
                                "{}  \u{b7}  {}  \u{b7}  {}",
                                s.get("name").and_then(Value::as_str).unwrap_or(""),
                                if g("started") != 0.0 {
                                    model::format_stamp(g("started"), true, self.offset)
                                } else {
                                    model::format_stamp(g("mtime"), false, self.offset)
                                },
                                model::format_size(g("size"))
                            ),
                        )
                    })
                    .collect()
            };
            let usable = !saved.is_empty() && !loading;
            let (go_text, go_icon) = if compare {
                ("Compare", "layers")
            } else {
                ("Review", "activity")
            };
            let b = Button::new(go_text, Variant::Primary).icon(go_icon).enabled(usable);
            let bw = b.width(ui);
            let sel = Rect::from_min_size(
                Pos2::new(inner.x, inner.y),
                Vec2::new(inner.w - bw - 8.0, form::control_h()),
            );
            let current = if saved
                .iter()
                .any(|s| s.get("name").and_then(Value::as_str) == Some(self.review.pick.as_str()))
            {
                self.review.pick.clone()
            } else {
                saved
                    .first()
                    .and_then(|s| s.get("name").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string()
            };
            if let Some(v) = kit::select(
                ui,
                sel,
                &choices,
                &current,
                "",
                false,
                "Downloaded flight log to review",
                "reviewfile",
            ) {
                self.review.pick = v;
            } else if self.review.pick != current {
                self.review.pick = current.clone();
            }
            let bh = b.height();
            if b.show(
                ui,
                Rect::from_min_size(
                    Pos2::new(sel.right() + 8.0, inner.y + (form::control_h() - bh) / 2.0),
                    Vec2::new(bw, bh),
                ),
                "reviewgo",
            ) {
                go = Some(self.review.pick.clone());
            }
            inner.y += form::control_h() + 6.0;
            let browse = Button::new("Open a .ulg or .bin from this computer", Variant::Ghost)
                .icon("folder-open")
                .small()
                .enabled(!loading);
            let bw2 = browse.width(ui);
            let bh2 = browse.height();
            if browse.show(
                ui,
                Rect::from_min_size(Pos2::new(inner.x, inner.y), Vec2::new(bw2, bh2)),
                "reviewbrowse",
            ) {
                let filter = crate::ui::filepicker::Filter {
                    name: "Flight log",
                    extensions: &["ulg", "bin", "ULG", "BIN"],
                };
                if let Some(p) = crate::ui::filepicker::pick_file("Open a flight log", Some(filter), None) {
                    file = Some(p.to_string_lossy().into_owned());
                }
            }
            inner.y += bh2;
        }
        let (note, err) = if loading {
            (format!("Reading {}\u{2026}", self.review.label), false)
        } else {
            self.review.note.clone()
        };
        if !note.is_empty() {
            inner.skip(10.0);
            let color = if err { style::critical() } else { style::text_2() };
            let g = kit::wrapped_weight(ui, &note, 11.5, Weight::W400, color, inner.w, 1.5);
            let gh = g.size().y.max(16.0);
            ui.painter().galley(Pos2::new(inner.x, inner.y), g, color);
            inner.y += gh;
        }
        // the ghost button brings its own padding
        let pad = if !tlog && note.is_empty() { 8.0 } else { 19.0 };
        let rect = Rect::from_min_max(Pos2::new(f.x, top), Pos2::new(f.x + f.w, inner.y + pad));
        card::fill(ui.painter(), slot, rect, Look::Page);
        f.y = rect.bottom() + 12.0;

        if let Some(name) = go.filter(|n| !n.is_empty()) {
            let recorded = |s: &Value| s.get("name").and_then(Value::as_str) == Some(name.as_str());
            if compare && self.tlogs().iter().any(recorded) {
                self.review.pick = name.clone();
                self.review.load_tlog(&name);
            } else {
                self.review.load_log(&name);
            }
        }
        if let Some(p) = file {
            self.review.load_file(&p);
        }
    }

    /// The switch between the views of the open log.
    fn tabs_row(&mut self, ui: &mut egui::Ui, f: &mut Form) {
        let segs = [
            Segment::new("Review").icon("activity"),
            Segment::new("Plot").icon("chart-spline"),
            Segment::new("Compare").icon("layers"),
        ];
        let current = match self.review.tab {
            Tab::Review => 0,
            Tab::Plot => 1,
            Tab::Compare => 2,
        };
        let opts = segmented::Opts::FILTER;
        let (strip, pressed) = segmented::show(ui, Pos2::new(f.x, f.y), &segs, current, "reviewtab", opts);
        if let Some(i) = pressed {
            self.review.tab = [Tab::Review, Tab::Plot, Tab::Compare][i];
        }
        let r = &mut self.review;
        if report::button(ui, f.x + f.w, strip.center().y) {
            let compared = r.comparing.ready();
            r.export = Some(Export::new(
                !r.notes.is_empty(),
                !r.plotting.diagrams.is_empty(),
                compared,
            ));
        }
        f.y = strip.bottom() + 12.0;
        if !r.exported.0.is_empty() {
            let tone = if r.exported.1 { Tone::Warn } else { Tone::Plain };
            form::box_note(ui, f, &r.exported.0, tone);
            f.y += 12.0;
        }
    }

    /// Whether the log's signals are here; says so when they are not.
    fn details_ready(&self, ui: &mut egui::Ui, f: &mut Form) -> bool {
        if self.review.details.is_some() {
            return true;
        }
        let (text, tone) = if self.review.details_error.is_empty() {
            ("Reading what this log holds\u{2026}", Tone::Plain)
        } else {
            (self.review.details_error.as_str(), Tone::Warn)
        };
        form::box_note(ui, f, text, tone);
        f.y += 12.0;
        false
    }

    fn notes_card(&mut self, ui: &mut egui::Ui, f: &mut Form) {
        if self.review.details.is_none() {
            return;
        }
        let r = &self.review;
        if let Some(act) = notes::card(ui, f, &r.notes, r.placing, &r.notes_error) {
            self.review.pressed(ui.ctx(), act);
        }
    }

    fn draw_plot(&mut self, ui: &mut egui::Ui, f: &mut Form) {
        if !self.details_ready(ui, f) {
            return;
        }
        let r = &mut self.review;
        let marks = signals::marks(&r.notes);
        let (mut arm, mut placed) = (false, None);
        if let (Some(data), Some(details), Some(source)) = (&r.data, &r.details, &r.source) {
            let placing = r.placing;
            r.templates.poll(ui.ctx(), &r.server);
            (arm, placed) = r.plotting.show(
                ui,
                f,
                data,
                details,
                &r.server,
                source,
                &mut r.templates,
                &marks,
                placing,
            );
            r.templates.dialog(ui.ctx(), &r.server);
        }
        if arm {
            r.placing = !r.placing;
        }
        if let Some(at) = placed {
            r.place(at);
        }
        self.notes_card(ui, f);
    }

    fn draw_compare(&mut self, ui: &mut egui::Ui, f: &mut Form, imagery: &Imagery) {
        if !self.details_ready(ui, f) {
            return;
        }
        let names = |list: Vec<Value>| -> Vec<String> {
            let name = |v: &Value| v.get("name").and_then(Value::as_str).map(String::from);
            list.iter().filter_map(name).collect()
        };
        let (saved, tlogs) = (names(self.saved()), names(self.tlogs()));
        let r = &mut self.review;
        let mut comparing = std::mem::take(&mut r.comparing);
        let mut templates = std::mem::take(&mut r.templates);
        templates.poll(ui.ctx(), &r.server);
        if let (Some(main), Some(source)) = (r.main_log(), &r.source) {
            comparing.show(ui, f, main, source, &r.server, &saved, &tlogs, &mut templates, imagery);
        }
        templates.dialog(ui.ctx(), &r.server);
        r.templates = templates;
        r.comparing = comparing;
    }

    fn draw_review(&mut self, ui: &mut egui::Ui, f: &mut Form, imagery: &Imagery) {
        let marks = signals::marks(&self.review.notes);
        let notable = self.review.details.is_some();
        let placing = self.review.placing;
        let mut note_press = None;
        let mut placed: Option<(f64, f64)> = None;
        let mut arm = false;
        let Some(data) = self.review.data.as_mut() else {
            return;
        };
        let content_top = self.content_top;
        let mut toggle_finding: Option<usize> = None;
        let mut toggle_notes = false;
        let mut jump: Option<String> = None;

        // the summary card
        let slot = card::reserve(ui.painter());
        let top = f.y;
        let mut inner = Form::new(f.x + 19.0, top + 19.0, f.w - 38.0);
        let name = data
            .summary
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .unwrap_or("Flight Review");
        let (_, th) = form::head_title(ui, Pos2::new(inner.x, inner.y), name);
        inner.y += th + 10.0;
        // facts
        let facts = model::facts(&data.summary);
        let cols = (((inner.w + 10.0) / 130.0).floor() as usize).clamp(1, facts.len().max(1));
        let cw = (inner.w - 10.0 * (cols as f32 - 1.0)) / cols as f32;
        let fh = 9.5 * 1.21 + 2.0 + 12.0 * 1.21;
        for (i, (k, v)) in facts.iter().enumerate() {
            let (c, r) = ((i % cols) as f32, (i / cols) as f32);
            let at = Pos2::new(inner.x + c * (cw + 10.0), inner.y + r * (fh + 10.0 + 2.0));
            let l = style::galley(ui, &k.to_uppercase(), 9.5, Weight::W700, style::text_3(), 0.6);
            let lh = l.size().y;
            ui.painter().galley(at, l, style::text_3());
            let val = style::galley_mono(ui, &crate::i18n::tr(v), 12.0, style::text_1());
            ui.painter()
                .galley(Pos2::new(at.x, at.y + lh + 2.0), val, style::text_1());
        }
        let rows = facts.len().div_ceil(cols);
        inner.y += rows as f32 * (fh + 2.0) + (rows as f32 - 1.0).max(0.0) * 10.0 + 10.0;
        // the mode strip, its ruler and key
        if !data.modes.is_empty() {
            let first = data.bands.first().map_or(0.0, |b| b.start);
            let last = data.bands.last().map_or(0.0, |b| b.end);
            let span = (last - first).max(0.001);
            let strip = Rect::from_min_size(Pos2::new(inner.x, inner.y), Vec2::new(inner.w, 22.0));
            let p = ui.painter().with_clip_rect(strip);
            let total: f64 = data.bands.iter().map(|b| (b.end - b.start).max(0.001)).sum();
            let mut x = strip.left();
            for b in &data.bands {
                let wd = (b.end - b.start).max(0.001);
                let w = (strip.width() as f64 * wd / total).max(2.0) as f32;
                let seg = Rect::from_min_size(Pos2::new(x, strip.top()), Vec2::new(w, 22.0));
                p.rect_filled(seg, 0, hexc(b.color));
                if wd / span > 0.12 {
                    let g = style::galley(
                        ui,
                        &b.label.to_uppercase(),
                        9.5,
                        Weight::W700,
                        Color32::from_rgb(0x10, 0x14, 0x1C),
                        0.4,
                    );
                    p.galley(seg.center() - g.size() / 2.0, g, Color32::BLACK);
                }
                x += w;
            }
            ui.painter().rect_stroke(
                strip,
                4,
                Stroke::new(1.0, style::border_soft()),
                egui::StrokeKind::Inside,
            );
            inner.y += 22.0 + 6.0;
            let ticks: Vec<String> = (0..=4)
                .map(|i| model::clock_text(first + span * f64::from(i) / 4.0))
                .collect();
            let gs: Vec<_> = ticks
                .iter()
                .map(|t| style::galley_mono(ui, t, 9.5, style::text_3()))
                .collect();
            let sum: f32 = gs.iter().map(|g| g.size().x).sum();
            let gap = ((inner.w - sum) / 4.0).max(0.0);
            let mut tx = inner.x;
            let gh = gs[0].size().y;
            for g in gs {
                let w = g.size().x;
                ui.painter().galley(Pos2::new(tx, inner.y), g, style::text_3());
                tx += w + gap;
            }
            inner.y += gh + 10.0;
            // key
            let (mut kx, mut ky) = (inner.x, inner.y);
            for (mode, secs) in model::mode_totals(&data.modes) {
                let n = style::galley(ui, &mode, 11.0, Weight::W400, style::text_2(), 0.0);
                let t = style::galley_mono(
                    ui,
                    &format!("{} s", crate::data::units::js_to_fixed(secs, 0)),
                    10.0,
                    style::text_3(),
                );
                let w = 8.0 + 5.0 + n.size().x + 5.0 + t.size().x;
                if kx > inner.x && kx + w > inner.x + inner.w {
                    kx = inner.x;
                    ky += n.size().y + 4.0;
                }
                let lh = n.size().y;
                ui.painter().rect_filled(
                    Rect::from_min_size(Pos2::new(kx, ky + (lh - 8.0) / 2.0), Vec2::splat(8.0)),
                    2,
                    hexc(model::mode_color(&mode)),
                );
                ui.painter()
                    .galley(Pos2::new(kx + 13.0, ky), n.clone(), style::text_2());
                ui.painter().galley(
                    Pos2::new(kx + 13.0 + n.size().x + 5.0, ky + (lh - t.size().y) / 2.0),
                    t,
                    style::text_3(),
                );
                kx += w + 14.0;
            }
            inner.y = ky + 11.0 * 1.21 + 10.0;
        }
        // the findings
        let (shown, notes) = data.ranked();
        for (idx, fnd) in &shown {
            if finding_row(
                ui,
                &mut inner,
                fnd,
                !data.findings.is_empty() && self.review.open.contains(idx),
            ) {
                toggle_finding = Some(*idx);
            }
            inner.skip(10.0);
        }
        if !notes.is_empty() {
            let label = if notes.len() == 1 {
                "1 more observation".to_string()
            } else {
                format!("{} more observations", notes.len())
            };
            let g = style::galley(ui, &label, 11.0, Weight::W400, style::text_3(), 0.2);
            let r = Rect::from_min_size(
                Pos2::new(inner.x, inner.y),
                Vec2::new(13.0 + 6.0 + g.size().x, g.size().y.max(13.0) + 4.0),
            );
            let resp = ui.interact(r, ui.scope_id().with("morenotes"), egui::Sense::click());
            let c = if resp.hovered() {
                style::text_2()
            } else {
                style::text_3()
            };
            crate::ui::icons::paint(
                ui,
                if self.review.notes_open {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                Rect::from_center_size(Pos2::new(r.left() + 6.5, r.center().y), Vec2::splat(13.0)),
                c,
            );
            ui.painter()
                .galley(Pos2::new(r.left() + 19.0, r.center().y - g.size().y / 2.0), g, c);
            toggle_notes = resp.clicked();
            inner.y = r.bottom() + 10.0;
            if self.review.notes_open {
                for (idx, fnd) in &notes {
                    if finding_row(ui, &mut inner, fnd, self.review.open.contains(idx)) {
                        toggle_finding = Some(*idx);
                    }
                    inner.skip(8.0);
                }
                inner.y += 2.0;
            }
        }
        let line = model::sensitivity_line(&data.summary);
        if !line.is_empty() {
            let g = style::galley(ui, &line, 11.0, Weight::W400, style::text_3(), 0.2);
            let h = g.size().y;
            ui.painter().galley(Pos2::new(inner.x, inner.y), g, style::text_3());
            inner.y += h + 10.0;
        }
        // jump chips
        let mut groups_with: Vec<(String, usize)> = data
            .groups
            .iter()
            .map(|g| (g.clone(), data.plots.iter().filter(|p| &p.group == g).count()))
            .filter(|g| g.1 > 0)
            .collect();
        if data.groups.len() > 1 {
            let (mut x, mut y) = (inner.x, inner.y);
            let mut line_h = 0.0f32;
            for (g, _) in &groups_with {
                let b = Button::new(g, Variant::Secondary).small();
                let (w, h) = (b.width(ui), b.height());
                if x > inner.x && x + w > inner.x + inner.w {
                    x = inner.x;
                    y += line_h + 6.0;
                    line_h = 0.0;
                }
                if b.show(
                    ui,
                    Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h)),
                    ("chip", g.as_str()),
                ) {
                    jump = Some(g.clone());
                }
                x += w + 6.0;
                line_h = line_h.max(h);
            }
            inner.y = y + line_h + 10.0;
        }
        let rect = Rect::from_min_max(Pos2::new(f.x, top), Pos2::new(f.x + f.w, inner.y - 10.0 + 19.0));
        card::fill(ui.painter(), slot, rect, Look::Page);
        f.y = rect.bottom() + 12.0;

        if notable {
            note_press = notes::card(ui, f, &self.review.notes, placing, &self.review.notes_error);
        }
        // the plots, group by group
        let vh = ui.ctx().content_rect().height();
        let mut seen: Vec<usize> = Vec::new();
        for (g, count) in groups_with.drain(..) {
            self.review.group_y.insert(g.clone(), f.y - content_top);
            let t = style::galley(ui, &g.to_uppercase(), 12.0, Weight::W700, style::text_1(), 0.8);
            let c = style::galley(ui, &model::plot_count(count), 10.5, Weight::W400, style::text_3(), 0.0);
            let h = t.size().y;
            ui.painter().galley(Pos2::new(f.x, f.y + 6.0), t, style::text_1());
            ui.painter().galley(
                Pos2::new(f.x + f.w - c.size().x, f.y + 6.0 + (h - c.size().y)),
                c,
                style::text_3(),
            );
            let y = f.y + 6.0 + h + 5.0;
            ui.painter().hline(
                egui::Rangef::new(f.x, f.x + f.w),
                y + 0.5,
                Stroke::new(1.0, style::border_soft()),
            );
            f.y = y + 1.0 + 12.0;
            let idxs: Vec<usize> = data
                .plots
                .iter()
                .enumerate()
                .filter(|(_, p)| p.group == g)
                .map(|(i, _)| i)
                .collect();
            for i in idxs {
                seen.push(i);
                let did = plot_card(
                    ui,
                    f,
                    data,
                    i,
                    vh,
                    &self.review.server,
                    imagery,
                    &marks,
                    placing,
                    notable,
                );
                arm |= did.0;
                placed = placed.or(did.1);
            }
        }
        // a plot in no group is still drawn
        for i in 0..data.plots.len() {
            if !seen.contains(&i) {
                let did = plot_card(
                    ui,
                    f,
                    data,
                    i,
                    vh,
                    &self.review.server,
                    imagery,
                    &marks,
                    placing,
                    notable,
                );
                arm |= did.0;
                placed = placed.or(did.1);
            }
        }
        // the aircraft's own messages
        let mut new_filter: Option<String> = None;
        messages_card(ui, f, &data.messages, &self.review.msg_filter, &mut new_filter);

        if let Some(i) = toggle_finding {
            if !self.review.open.remove(&i) {
                self.review.open.insert(i);
            }
        }
        if let Some(act) = note_press {
            self.review.pressed(ui.ctx(), act);
        }
        if arm {
            self.review.placing = !placing;
        }
        if let Some(at) = placed {
            self.review.place(at);
        }
        if toggle_notes {
            self.review.notes_open = !self.review.notes_open;
        }
        if let Some(v) = new_filter {
            self.review.msg_filter = v;
        }
        if let Some(g) = jump {
            if let Some(y) = self.review.group_y.get(&g) {
                self.scroll_to = Some((*y - 12.0).max(0.0));
            }
        }
    }
}

/// One finding: icon, headline with its time and mode, and the reasoning
/// when it is open. Returns true when the headline was pressed.
fn finding_row(ui: &mut egui::Ui, f: &mut Form, fnd: &Value, open: bool) -> bool {
    let level = fnd.get("level").and_then(Value::as_str).unwrap_or("ok");
    let (color, fill, line) = level_colors(level);
    let text = fnd.get("text").and_then(Value::as_str).unwrap_or("");
    let detail = fnd.get("detail").and_then(Value::as_str).filter(|d| !d.is_empty());
    let when = fnd.get("t").and_then(Value::as_f64);
    let mode = fnd.get("mode").and_then(Value::as_str).filter(|m| !m.is_empty());
    let inner_w = f.w - 20.0 - 14.0 - 8.0;
    let g = kit::wrapped_weight(ui, text, 12.0, Weight::W400, color, inner_w - 24.0, 1.5);
    let mut head_h = g.size().y;
    let tg = when.map(|t| style::galley_mono(ui, &model::clock_text(t), 10.0, color));
    let mg = mode.zip(when).map(|(m, _)| {
        Chip::tag(m.to_uppercase(), 9.0, Weight::W700, 0.4, color)
            .border(mode.map_or(style::border_soft(), |n| hexc(model::mode_color(n))))
    });
    head_h = head_h.max(14.0);
    let dg = detail.map(|d| kit::wrapped_weight(ui, d, 11.5, Weight::W400, color, inner_w - 12.0, 1.6));
    let detail_h = if open {
        dg.as_ref().map_or(0.0, |d| 4.0 + 2.0 + d.size().y)
    } else {
        0.0
    };
    let h = 16.0 + 2.0 + head_h + detail_h;
    let r = f.rect(h);
    card::paint(ui.painter(), r, Look::custom(fill, line, style::RADIUS_BTN));
    let icon = match level {
        "ok" => "circle-check",
        "note" => "info",
        _ => "triangle-alert",
    };
    crate::ui::icons::paint(
        ui,
        icon,
        Rect::from_min_size(Pos2::new(r.left() + 11.0, r.top() + 10.0), Vec2::splat(14.0)),
        color,
    );
    let tx = r.left() + 11.0 + 14.0 + 8.0;
    let head = Rect::from_min_size(Pos2::new(tx, r.top() + 9.0), Vec2::new(r.right() - tx - 10.0, head_h));
    let resp = ui.interact(
        head,
        ui.scope_id().with(("finding", text, when.map(|t| t as i64))),
        if detail.is_some() {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let tw = g.size().x.min(inner_w - 24.0);
    ui.painter().galley(head.min, g, color);
    let mut hx = head.left() + tw + 8.0;
    let by = head.top() + 3.0;
    if let Some(t) = tg {
        let w = t.size().x;
        ui.painter().galley(Pos2::new(hx, by), t, color);
        hx += w + 8.0;
    }
    if let Some(m) = mg {
        let rr = m.paint(ui, Pos2::new(hx, by - 1.0));
        hx += rr.width() + 8.0;
    }
    if detail.is_some() {
        crate::ui::icons::paint(
            ui,
            if open { "chevron-up" } else { "chevron-down" },
            Rect::from_center_size(
                Pos2::new((hx + 6.5).min(r.right() - 18.0), head.top() + 9.0),
                Vec2::splat(13.0),
            ),
            color,
        );
    }
    if let (true, Some(d)) = (open, dg) {
        let y = head.bottom() + 6.0;
        ui.painter()
            .vline(tx + 1.0, y..=y + d.size().y, Stroke::new(2.0, color));
        ui.painter()
            .galley(Pos2::new(tx + 12.0, y), d, color.gamma_multiply(0.88));
    }
    f.y = r.bottom();
    resp.clicked()
}

/// One plot in its card. A track with an origin also has the Chart /
/// Satellite / Speed switch in the head (`appendPlot`, `trackMapView`), a time plot
/// the button that sets a note. Returns whether that was pressed, and the
/// moment chosen.
#[allow(clippy::too_many_arguments)]
fn plot_card(
    ui: &mut egui::Ui,
    f: &mut Form,
    data: &mut ReviewData,
    i: usize,
    vh: f32,
    server: &crate::net::http::Server,
    imagery: &Imagery,
    marks: &[Mark],
    placing: bool,
    notable: bool,
) -> (bool, Option<(f64, f64)>) {
    let mut did = (false, None);
    let p = data.plots[i].clone();
    let slot = card::reserve(ui.painter());
    let top = f.y;
    let mut inner = Form::new(f.x + 19.0, top + 19.0, f.w - 38.0);
    let mappable = trackmap::mappable(&p);
    if mappable {
        let view = &mut data.views[i];
        let speed = Some(trackmap::knows_speed(&p));
        if let Some(v) = tracks::head(ui, &mut inner, &p.title, view.shown, speed, &format!("trackview{i}")) {
            view.shown = v;
        }
    } else {
        let (_, th) = form::head_title(ui, Pos2::new(inner.x, inner.y), &p.title);
        if notable && p.is_time() {
            did.0 = notes::plot_button(ui, inner.x + inner.w, inner.y + th / 2.0 - 4.0, placing, i);
        }
        inner.y += th + 8.0;
    }
    let h = if p.equal { 460.0f32.min(vh * 0.7) } else { 268.0 };
    let rect = inner.rect(h);
    let show_map = mappable && data.views[i].shown != tracks::View::Chart;
    if show_map {
        let view = &mut data.views[i];
        let map = view
            .map
            .get_or_insert_with(|| TrackMap::new(ui.ctx(), server, imagery.sources, imagery.layer, &p));
        map.by_speed = view.shown == tracks::View::Speed;
        if ui.is_rect_visible(rect) {
            map.show(ui, rect, i, imagery.units);
        }
        inner.y += h;
        if let Some(scale) = map.speed_scale() {
            inner.skip(8.0);
            inner.y += speed::key(ui, Pos2::new(inner.x, inner.y), scale, imagery.units);
        } else {
            tracks::key(ui, &mut inner, &map.key(), false);
        }
    } else {
        if ui.is_rect_visible(rect) {
            let bands = if p.is_time() { data.bands.clone() } else { Vec::new() };
            let time = p.is_time();
            let extras = Extras {
                marks: if time { marks } else { &[] },
                placing: placing && time,
                ..Extras::default()
            };
            did.1 = plot::show(ui, rect, &p, &bands, &mut data.states[i], i, &extras).placed;
        }
        inner.y += h;
    }
    if !p.note.is_empty() {
        inner.skip(8.0);
        form::note(ui, &mut inner, &p.note);
    }
    let r = Rect::from_min_max(Pos2::new(f.x, top), Pos2::new(f.x + f.w, inner.y + 19.0));
    card::fill(ui.painter(), slot, r, Look::Page);
    f.y = r.bottom() + 12.0;
    did
}

/// The colour of a message's severity.
pub fn message_color(level: &str) -> egui::Color32 {
    match level {
        "warning" => style::warning(),
        "critical" | "error" | "emergency" | "alert" => style::critical(),
        "info" => style::nav(),
        "notice" => style::healthy(),
        _ => style::text_3(),
    }
}

/// The aircraft's own commentary with a severity filter.
fn messages_card(ui: &mut egui::Ui, f: &mut Form, messages: &[Value], filter: &str, new_filter: &mut Option<String>) {
    let slot = card::reserve(ui.painter());
    let top = f.y;
    let mut inner = Form::new(f.x + 19.0, top + 19.0, f.w - 38.0);
    let (_, th) = form::head_title(ui, Pos2::new(inner.x, inner.y), "Flight log messages");
    let choices = [
        Choice::new("all", "All messages"),
        Choice::new("warning", "Warnings and worse"),
        Choice::new("error", "Errors only"),
    ];
    let sel = Rect::from_min_size(
        Pos2::new(inner.x + inner.w - 190.0, inner.y + (th - form::control_h()) / 2.0),
        Vec2::new(190.0, form::control_h()),
    );
    *new_filter = kit::select(
        ui,
        sel,
        &choices,
        filter,
        "",
        false,
        "Minimum message severity",
        "msgfilter",
    );
    inner.y += th.max(form::control_h()) + 10.0;
    let limit = model::message_limit(filter);
    let shown: Vec<&Value> = messages
        .iter()
        .filter(|m| model::message_rank(m.get("level").and_then(Value::as_str).unwrap_or("")) <= limit)
        .collect();
    let bottom = lists::list_box(
        ui,
        Pos2::new(inner.x, inner.y),
        inner.w,
        320.0,
        "messages",
        style::terminal_bg(),
        |ui, left, top, w| {
            if shown.is_empty() {
                let t = if messages.is_empty() {
                    "The aircraft logged no messages."
                } else {
                    "Nothing at that severity."
                };
                let g = style::galley_mono(ui, t, 11.5, style::text_3());
                let h = g.size().y + 8.0;
                ui.painter()
                    .galley(Pos2::new(left + 5.0, top + 4.0), g, style::text_3());
                return h;
            }
            let mut y = top + 3.0;
            for m in &shown {
                let level = m.get("level").and_then(Value::as_str).unwrap_or("info");
                let lc = message_color(level);
                let mut x = left + 5.0;
                if let Some(t) = m.get("t").and_then(Value::as_f64) {
                    let g = style::galley_mono(ui, &model::clock_text(t), 9.5, style::text_3());
                    ui.painter()
                        .galley(Pos2::new(x + 34.0 - g.size().x, y + 2.0), g, style::text_3());
                }
                x += 34.0 + 8.0;
                let lg = style::galley(ui, &level.to_uppercase(), 9.0, Weight::W700, lc, 0.5);
                ui.painter().galley(Pos2::new(x, y + 3.0), lg, lc);
                x += 44.0 + 8.0;
                let text = m.get("text").and_then(Value::as_str).unwrap_or("");
                let mut job = egui::text::LayoutJob::single_section(
                    text.to_string(),
                    egui::TextFormat {
                        font_id: style::mono(11.5),
                        color: style::terminal_text(),
                        line_height: Some(17.25),
                        ..Default::default()
                    },
                );
                job.wrap.max_width = (left + w - x - 5.0).max(40.0);
                job.wrap.break_anywhere = true;
                let g = ui.painter().layout_job(job);
                let h = g.size().y;
                ui.painter().galley(Pos2::new(x, y), g, style::terminal_text());
                y += h.max(17.25) + 2.0;
            }
            y - top + 3.0
        },
    );
    let r = Rect::from_min_max(Pos2::new(f.x, top), Pos2::new(f.x + f.w, bottom + 19.0));
    card::fill(ui.painter(), slot, r, Look::Page);
    f.y = r.bottom() + 12.0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload() -> Value {
        json!({
            "summary": {"name": "log_3.ulg", "duration_s": 100},
            "modes": [{"mode": "Manual", "start": 0, "end": 10}, {"mode": "Mission", "start": 10, "end": 100}],
            "findings": [
                {"level": "note", "text": "Logged at 250 Hz."},
                {"level": "ok", "text": "Healthy."},
                {"level": "critical", "text": "Motor 3 saturated.", "detail": "Why.", "t": 42.0, "mode": "Mission"},
                {"level": "warning", "text": "Vibration high."}],
            "groups": ["Position", "Motors"],
            "plots": [
                {"title": "Altitude", "group": "Position", "unit": "m", "series": [{"name": "alt", "x": [0, 1], "y": [1, 2]}]},
                {"title": "Thrust", "group": "Motors", "series": []},
                {"title": "Strays", "group": "Other", "series": []}],
            "messages": [{"level": "info", "text": "Armed", "t": 3.0}],
        })
    }

    #[test]
    fn a_review_is_read_into_its_parts() {
        let d = ReviewData::from_json(&payload());
        assert_eq!(d.plots.len(), 3);
        assert_eq!(d.states.len(), 3);
        assert_eq!(d.bands[1].label, "Mission");
        assert_eq!(d.bands[1].color, 0x45D483);
        // a group the backend did not list is still reached
        assert_eq!(d.groups, ["Position", "Motors", "Other"]);
        assert_eq!(d.messages.len(), 1);
    }

    #[test]
    fn findings_come_by_severity_with_the_notes_apart() {
        let d = ReviewData::from_json(&payload());
        let (shown, notes) = d.ranked();
        let levels: Vec<&str> = shown.iter().map(|(_, f)| f["level"].as_str().unwrap()).collect();
        assert_eq!(levels, ["critical", "warning", "ok"]);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].0, 0);
    }

    #[test]
    fn nothing_read_is_an_empty_review() {
        let d = ReviewData::from_json(&json!({}));
        assert!(d.plots.is_empty() && d.findings.is_empty() && d.groups.is_empty());
        assert_eq!(model::facts(&d.summary)[4].1, "none");
    }
}
