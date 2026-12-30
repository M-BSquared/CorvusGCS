//! The review's Plot view: the signals of the log at the left, their diagrams
//! at the right. A press adds or removes a signal; signals of one unit share a
//! diagram and all diagrams share one time axis. A selection can be kept as a
//! template and used on the next log.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use eframe::egui::{self, Pos2, Rect, Vec2};
use serde_json::{json, Value};

use super::lists;
use super::plot::{self, Extras, Mark, Plot, PlotState, Series};
use super::review::ReviewData;
use super::signals::{self, Details, Line, Scope, Source, MAX_SIGNALS};
use crate::i18n::tr_fmt;
use crate::net::bg::Pending;
use crate::net::http::{self, Server};
use crate::ui::card::{self, Look};
use crate::ui::field::TextField;
use crate::ui::form::{self, Form};
use crate::ui::kit::{self, Button, Choice, Variant};
use crate::ui::listrow;
use crate::ui::modal;
use crate::ui::segmented::{self, Segment};
use crate::ui::style::{self, Weight};

/// What marks a raw signal in a selection.
const RAW: &str = "raw:";
const LIST_W: f32 = 250.0;
const ROW_H: f32 = 26.0;
/// Under this width the list goes above the diagrams.
const SIDE_BY_SIDE: f32 = 640.0;

type Answer = Pending<Result<Value, String>>;

#[derive(Default)]
pub struct Plotting {
    /// The signals drawn, in the order they were picked.
    pub picked: Vec<String>,
    started: bool,
    search: String,
    all: bool,
    open: HashSet<String>,
    raw: HashMap<String, (Vec<f64>, Vec<f64>)>,
    raw_load: Option<(Vec<String>, Answer)>,
    pub view: Option<(f64, f64)>,
    pub diagrams: Vec<Plot>,
    states: Vec<PlotState>,
    cursor: Option<f64>,
    drawn: Vec<String>,
    templates: Vec<(String, Vec<String>)>,
    templates_load: Option<Answer>,
    templates_read: bool,
    template: String,
    naming: Option<String>,
    message: (String, bool),
}

/// One row of the signal list.
enum Row<'a> {
    Head(&'a str),
    /// A message that opens to its fields.
    Message(&'a str, u64, bool),
    Signal {
        key: String,
        name: &'a str,
        unit: &'a str,
        inset: bool,
    },
}

/// The rows of the list: the plain signals under what they belong to, or every
/// message of the log. A search opens what it finds.
fn rows<'a>(details: &'a Details, search: &str, all: bool, open: &HashSet<String>) -> Vec<Row<'a>> {
    let want = search.trim().to_lowercase();
    let hit = |text: &str| want.is_empty() || text.to_lowercase().contains(&want);
    let mut out = Vec::new();
    if all {
        for m in &details.raw {
            let whole = hit(&m.name);
            let fields: Vec<_> = m.fields.iter().filter(|f| whole || hit(&f.0)).collect();
            if fields.is_empty() {
                continue;
            }
            let shown = open.contains(&m.name) || (!want.is_empty() && !whole);
            out.push(Row::Message(&m.name, m.count, shown));
            if shown {
                out.extend(fields.into_iter().map(|(name, unit)| Row::Signal {
                    key: format!("{RAW}{}/{name}", m.name),
                    name,
                    unit,
                    inset: true,
                }));
            }
        }
        return out;
    }
    let mut group = None;
    for s in &details.signals {
        let head = if s.scope == Scope::Log {
            s.group.as_str()
        } else {
            "Common"
        };
        if !hit(&s.name) && !hit(&crate::i18n::tr(&s.name)) && !hit(head) {
            continue;
        }
        if group != Some(head) {
            out.push(Row::Head(head));
            group = Some(head);
        }
        out.push(Row::Signal {
            key: s.key.clone(),
            name: &s.name,
            unit: &s.unit,
            inset: false,
        });
    }
    out
}

/// Whether this log has the signal `key` of a selection.
fn known(details: &Details, key: &str) -> bool {
    match key.strip_prefix(RAW) {
        Some(raw) => details.raw_unit(raw).is_some(),
        None => details.signal(key).is_some(),
    }
}

/// How a signal reads in a sentence.
fn title(details: &Details, key: &str) -> String {
    match key.strip_prefix(RAW) {
        Some(raw) => raw.to_string(),
        None => details
            .signal(key)
            .map_or_else(|| key.trim_start_matches("plot:").to_string(), |s| s.name.clone()),
    }
}

impl Plotting {
    /// Drops what belongs to one log. The selection stays for the next.
    pub fn new_log(&mut self) {
        self.raw.clear();
        self.raw_load = None;
        self.view = None;
        self.cursor = None;
        self.diagrams.clear();
        self.states.clear();
        self.drawn.clear();
        self.message = (String::new(), false);
    }

    fn toggle(&mut self, key: &str) {
        self.message = (String::new(), false);
        if let Some(at) = self.picked.iter().position(|k| k == key) {
            self.picked.remove(at);
        } else if self.picked.len() < MAX_SIGNALS {
            self.picked.push(key.to_string());
        } else {
            let n = MAX_SIGNALS.to_string();
            self.message = (tr_fmt("At most {n} signals at once.", &[("n", &n)]), true);
        }
    }

    fn line(&self, data: &ReviewData, details: &Details, key: &str) -> Option<Line> {
        if let Some(raw) = key.strip_prefix(RAW) {
            let (x, y) = self.raw.get(raw)?;
            return Some(Line {
                series: Series {
                    name: raw.to_string(),
                    x: x.clone(),
                    y: y.clone(),
                    markers: false,
                    step: false,
                },
                unit: details.raw_unit(raw)?.to_string(),
                group: raw.split('/').next().unwrap_or("").to_string(),
            });
        }
        let s = details.signal(key)?;
        Some(Line {
            series: signals::samples(data, s)?,
            unit: s.unit.clone(),
            group: s.group.clone(),
        })
    }

    /// Takes the answers in, asks for raw signals not read yet, and lays the
    /// diagrams out again when the selection changed.
    fn update(&mut self, ctx: &egui::Context, data: &ReviewData, details: &Details, server: &Server, source: &Source) {
        if !self.started {
            self.started = true;
            if self.picked.is_empty() {
                self.picked = ["altitude"]
                    .iter()
                    .filter(|k| known(details, k))
                    .map(|k| k.to_string())
                    .collect();
            }
        }
        if let Some(answer) = self.raw_load.as_ref().and_then(|(_, p)| p.take()) {
            let asked = self.raw_load.take().map(|(k, _)| k).unwrap_or_default();
            // an answer without a signal still counts, or it is asked for forever
            for key in asked {
                self.raw.entry(key).or_default();
            }
            match answer {
                Ok(v) => {
                    for s in v.get("signals").and_then(Value::as_array).into_iter().flatten() {
                        let read = |k: &str| -> Vec<f64> {
                            let a = s.get(k).and_then(Value::as_array);
                            a.map(|a| a.iter().map(|n| n.as_f64().unwrap_or(f64::NAN)).collect())
                                .unwrap_or_default()
                        };
                        if let Some(key) = s.get("key").and_then(Value::as_str) {
                            self.raw.insert(key.to_string(), (read("x"), read("y")));
                        }
                    }
                }
                Err(e) => self.message = (e, true),
            }
            self.drawn.clear();
        }
        // what is no longer drawn is not kept
        if self.raw.len() > 2 * MAX_SIGNALS {
            let picked = &self.picked;
            self.raw
                .retain(|k, _| picked.iter().any(|p| p.strip_prefix(RAW) == Some(k)));
        }
        if self.raw_load.is_none() {
            let missing: Vec<String> = self
                .picked
                .iter()
                .filter_map(|k| k.strip_prefix(RAW))
                .filter(|k| !self.raw.contains_key(*k) && details.raw_unit(k).is_some())
                .map(String::from)
                .collect();
            if !missing.is_empty() {
                let (server, source, base, keys) = (server.clone(), source.clone(), details.base, missing.clone());
                let answer = Pending::spawn(ctx, move || signals::read_raw(&server, &source, base, &keys));
                self.raw_load = Some((missing, answer));
            }
        }
        let ready: Vec<String> = self
            .picked
            .iter()
            .filter(|k| k.strip_prefix(RAW).is_none_or(|r| self.raw.contains_key(r)))
            .cloned()
            .collect();
        if ready != self.drawn || (self.diagrams.is_empty() && !ready.is_empty()) {
            let lines = ready.iter().filter_map(|k| self.line(data, details, k)).collect();
            self.diagrams = signals::diagrams(lines);
            self.states = self.diagrams.iter().map(|_| PlotState::default()).collect();
            self.drawn = ready;
        }
    }

    fn templates_poll(&mut self, ctx: &egui::Context, server: &Server) {
        if !self.templates_read {
            self.templates_read = true;
            let server = server.clone();
            self.templates_load = Some(Pending::spawn(ctx, move || {
                http::get_json(&server, "/api/logs/templates")
            }));
        }
        if let Some(answer) = self.templates_load.as_ref().and_then(Pending::take) {
            self.templates_load = None;
            match answer {
                Ok(v) => self.templates = templates_from(&v),
                Err(e) => self.message = (e, true),
            }
        }
    }

    fn change_templates(&mut self, ctx: &egui::Context, server: &Server, body: Value) {
        let server = server.clone();
        self.templates_load = Some(Pending::spawn(ctx, move || {
            http::post_json(&server, "/api/logs/templates", &body)
        }));
    }

    /// Draws a template's signals; one this log does not have is named.
    fn apply(&mut self, details: &Details, name: &str) {
        let Some((_, keys)) = self.templates.iter().find(|t| t.0 == name) else {
            return;
        };
        let missing: Vec<String> = keys
            .iter()
            .filter(|k| !known(details, k))
            .map(|k| title(details, k))
            .collect();
        self.picked = keys.clone();
        self.template = name.to_string();
        self.message = if missing.is_empty() {
            (String::new(), false)
        } else {
            let list = missing.join(", ");
            (tr_fmt("Not in this log: {signals}", &[("signals", &list)]), false)
        };
    }

    /// Draws the view. Returns whether the note button was pressed, and the
    /// moment chosen for a note.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        f: &mut Form,
        data: &ReviewData,
        details: &Details,
        server: &Server,
        source: &Source,
        marks: &[Mark],
        placing: bool,
    ) -> (bool, Option<(f64, f64)>) {
        self.update(ui.ctx(), data, details, server, source);
        self.templates_poll(ui.ctx(), server);
        if self.raw_load.is_some() || self.templates_load.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        let arm = self.toolbar(ui, f, details, server, placing);
        let top = f.y;
        let side = f.w >= SIDE_BY_SIDE;
        let list_w = if side { LIST_W } else { f.w };
        let list_h = if side {
            (ui.ctx().content_rect().height() - 220.0).clamp(280.0, 640.0)
        } else {
            220.0
        };
        let list_bottom = self.list(
            ui,
            Rect::from_min_size(Pos2::new(f.x, top), Vec2::new(list_w, list_h)),
            details,
        );
        let mut right = if side {
            Form::new(f.x + LIST_W + 12.0, top, f.w - LIST_W - 12.0)
        } else {
            Form::new(f.x, list_bottom + 12.0, f.w)
        };
        let placed = self.draw(ui, &mut right, data, marks, placing);
        f.y = right.y.max(list_bottom + 12.0);
        self.name_dialog(ui.ctx(), server);
        (arm, placed)
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, f: &mut Form, details: &Details, server: &Server, placing: bool) -> bool {
        let h = form::control_h();
        let mut x = f.x;
        if !self.templates.is_empty() {
            let choices: Vec<Choice> = self
                .templates
                .iter()
                .map(|t| Choice::new(t.0.clone(), t.0.clone()))
                .collect();
            let sel = Rect::from_min_size(Pos2::new(x, f.y), Vec2::new(200.0f32.min(f.w), h));
            let current = self.template.clone();
            let picked = kit::select(
                ui,
                sel,
                &choices,
                &current,
                "Templates",
                false,
                "Saved selections",
                "plottemplate",
            );
            if let Some(name) = picked {
                self.apply(details, &name);
            }
            x = sel.right() + 8.0;
            if !self.template.is_empty() {
                let r = Rect::from_min_size(Pos2::new(x, f.y + (h - 28.0) / 2.0), Vec2::splat(28.0));
                if kit::icon_btn(ui, r, "trash-2", "Delete this template", false, "templatedelete") {
                    let gone = std::mem::take(&mut self.template);
                    self.change_templates(ui.ctx(), server, json!({"remove": gone}));
                }
                x = r.right() + 8.0;
            }
        }
        let mut hit = [false; 4];
        let buttons = [
            ("Save as template", "save", !self.picked.is_empty()),
            ("Clear", "x", !self.picked.is_empty()),
            (
                if placing { "Cancel" } else { "Add note" },
                if placing { "x" } else { "pin" },
                !self.diagrams.is_empty(),
            ),
            ("Show the whole flight", "maximize-2", self.view.is_some()),
        ];
        for (i, (label, icon, on)) in buttons.into_iter().enumerate() {
            if i == 3 && !on {
                continue;
            }
            let b = Button::new(label, Variant::Secondary).icon(icon).small().enabled(on);
            let (w, bh) = (b.width(ui), b.height());
            if x > f.x && x + w > f.x + f.w {
                x = f.x;
                f.y += h + 6.0;
            }
            hit[i] = b.show(
                ui,
                Rect::from_min_size(Pos2::new(x, f.y + (h - bh) / 2.0), Vec2::new(w, bh)),
                ("plottool", i),
            );
            x += w + 8.0;
        }
        if hit[0] {
            self.naming = Some(self.template.clone());
        }
        if hit[1] {
            self.picked.clear();
            self.template.clear();
            self.message = (String::new(), false);
        }
        if hit[3] {
            self.view = None;
        }
        f.y += h + 10.0;
        if placing {
            form::note(ui, f, "Press a moment in any time plot, or drag over a stretch.");
            f.y += 10.0;
        }
        if !self.message.0.is_empty() {
            let color = if self.message.1 {
                style::critical()
            } else {
                style::text_2()
            };
            let g = kit::wrapped_weight(ui, &self.message.0, 11.5, Weight::W400, color, f.w, 1.5);
            let gh = g.size().y;
            ui.painter().galley(Pos2::new(f.x, f.y), g, color);
            f.y += gh + 10.0;
        }
        hit[2]
    }

    /// The signal list in `area`; returns its bottom.
    fn list(&mut self, ui: &mut egui::Ui, area: Rect, details: &Details) -> f32 {
        let segs = [Segment::new("Simple"), Segment::new("All signals")];
        let opts = segmented::Opts::stretched(area.width());
        let (strip, pressed) = segmented::show(ui, area.min, &segs, usize::from(self.all), "plotsignals", opts);
        if let Some(i) = pressed {
            self.all = i == 1;
        }
        let field = Rect::from_min_size(
            Pos2::new(area.left(), strip.bottom() + 8.0),
            Vec2::new(area.width(), form::control_h()),
        );
        TextField::new(&mut self.search)
            .hint("Search signals")
            .icon("search", 13.0, 10.0, 7.0)
            .show(ui, field, "plotsearch");
        let rows = rows(details, &self.search, self.all, &self.open);
        let at = Pos2::new(area.left(), field.bottom() + 8.0);
        let picked = self.picked.clone();
        let (mut toggle, mut fold) = (None, None);
        let bottom = lists::list_box(
            ui,
            at,
            area.width(),
            (area.bottom() - at.y).max(120.0),
            if self.all { "signalsall" } else { "signals" },
            style::surface_1(),
            |ui, left, top, w| {
                if rows.is_empty() {
                    let g = style::galley(ui, "No signal found.", 11.5, Weight::W400, style::text_3(), 0.0);
                    let h = g.size().y + 12.0;
                    ui.painter()
                        .galley(Pos2::new(left + 6.0, top + 6.0), g, style::text_3());
                    return h;
                }
                for (i, row) in rows.iter().enumerate() {
                    let r = Rect::from_min_size(Pos2::new(left, top + i as f32 * ROW_H), Vec2::new(w, ROW_H));
                    if !ui.is_rect_visible(r) {
                        continue;
                    }
                    match row {
                        Row::Head(name) => {
                            let name = crate::i18n::tr(name).to_uppercase();
                            let g = style::galley(ui, &name, 9.5, Weight::W700, style::text_3(), 0.6);
                            let y = r.bottom() - g.size().y - 4.0;
                            ui.painter_at(r).galley(Pos2::new(left + 6.0, y), g, style::text_3());
                        }
                        Row::Message(name, count, shown) => {
                            if message_row(ui, r, name, *count, *shown) {
                                fold = Some(name.to_string());
                            }
                        }
                        Row::Signal { key, name, unit, inset } => {
                            if signal_row(ui, r, key, name, unit, *inset, picked.contains(key)) {
                                toggle = Some(key.clone());
                            }
                        }
                    }
                }
                rows.len() as f32 * ROW_H
            },
        );
        if let Some(name) = fold {
            if !self.open.remove(&name) {
                self.open.insert(name);
            }
        }
        if let Some(key) = toggle {
            self.toggle(&key);
        }
        bottom
    }

    fn draw(
        &mut self,
        ui: &mut egui::Ui,
        f: &mut Form,
        data: &ReviewData,
        marks: &[Mark],
        placing: bool,
    ) -> Option<(f64, f64)> {
        if self.raw_load.is_some() {
            let g = style::galley(
                ui,
                "Reading the signal from the log\u{2026}",
                11.5,
                Weight::W400,
                style::text_3(),
                0.0,
            );
            let h = g.size().y;
            ui.painter().galley(Pos2::new(f.x, f.y), g, style::text_3());
            f.y += h + 10.0;
        }
        if self.diagrams.is_empty() {
            if self.raw_load.is_none() {
                form::box_note(
                    ui,
                    f,
                    "Pick a signal on the left to draw it. Signals with the same unit share a diagram.",
                    crate::ui::message::Tone::Plain,
                );
                f.y += 12.0;
            }
            return None;
        }
        let time = self.view.or_else(|| signals::span(&self.diagrams))?;
        let mut cursor = None;
        let mut placed = None;
        for (i, p) in self.diagrams.iter().enumerate() {
            let extras = Extras {
                marks,
                time: Some(time),
                placing,
                colors: &[],
                cursor: self.cursor,
            };
            let out = diagram(ui, f, p, &data.bands, &mut self.states[i], ("free", i), &extras);
            cursor = cursor.or(out.cursor);
            placed = placed.or(out.placed);
            if let Some(view) = out.zoomed {
                self.view = view;
            }
        }
        self.cursor = cursor;
        placed
    }

    fn name_dialog(&mut self, ctx: &egui::Context, server: &Server) {
        let Some(name) = self.naming.as_mut() else {
            return;
        };
        let (mut save, mut cancel) = (false, false);
        let closed = modal::show(
            ctx,
            "plottemplate",
            modal::Size::Sm,
            "Save as template",
            |ui, x, y, w| {
                let mut f = Form::new(x, y, w);
                form::note(ui, &mut f, "The same signals are then one press away for every log.");
                f.skip(12.0);
                let r = f.rect(form::control_h());
                let field = TextField::new(name)
                    .hint("Name, for example Vibration check")
                    .show(ui, r, "templatename");
                if field.gained_focus() || !ui.memory(|m| m.focused().is_some()) {
                    field.request_focus();
                }
                f.y = r.bottom() + 18.0;
                let buttons = vec![
                    Button::new("Cancel", Variant::Secondary),
                    Button::new("Save", Variant::Primary).enabled(!name.trim().is_empty()),
                ];
                let (hit, bottom) = modal::actions(ui, f.x, f.y, f.w, buttons);
                match hit {
                    Some(0) => cancel = true,
                    Some(1) => save = true,
                    _ => {}
                }
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                save |= enter && !cancel && !name.trim().is_empty();
                bottom
            },
        );
        if save {
            let name = name.trim().to_string();
            let body = json!({"name": name, "signals": self.picked});
            self.template = name;
            self.change_templates(ctx, server, body);
        }
        if save || cancel || closed {
            self.naming = None;
        }
    }
}

fn templates_from(v: &Value) -> Vec<(String, Vec<String>)> {
    let one = |t: &Value| {
        let signals = t.get("signals")?.as_array()?;
        Some((
            t.get("name")?.as_str()?.to_string(),
            signals.iter().filter_map(Value::as_str).map(String::from).collect(),
        ))
    };
    v.get("templates")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(one).collect())
        .unwrap_or_default()
}

/// A diagram in a card of its own.
pub fn diagram(
    ui: &mut egui::Ui,
    f: &mut Form,
    p: &Plot,
    bands: &[plot::Band],
    state: &mut PlotState,
    id: impl std::hash::Hash + std::fmt::Debug,
    extras: &Extras<'_>,
) -> plot::Outcome {
    let r = f.rect(268.0 + 24.0);
    card::paint(ui.painter(), r, Look::Page);
    f.y = r.bottom() + 12.0;
    if !ui.is_rect_visible(r) {
        return plot::Outcome::default();
    }
    plot::show(ui, r.shrink(12.0), p, bands, state, id, extras)
}

fn message_row(ui: &mut egui::Ui, r: Rect, name: &str, count: u64, open: bool) -> bool {
    let resp = ui.interact(r, ui.scope_id().with(("rawmessage", name)), egui::Sense::click());
    listrow::paint(ui.painter(), r, 4, listrow::Mark::of(false, resp.hovered()));
    let icon = Rect::from_center_size(Pos2::new(r.left() + 11.0, r.center().y), Vec2::splat(12.0));
    let chevron = if open { "chevron-down" } else { "chevron-right" };
    crate::ui::icons::paint(ui, chevron, icon, style::text_3());
    let c = style::galley_mono(ui, &count.to_string(), 9.5, style::text_3());
    let end = r.right() - 6.0 - c.size().x;
    ui.painter()
        .galley(Pos2::new(end, r.center().y - c.size().y / 2.0), c, style::text_3());
    let g = style::galley_mono(ui, name, 11.0, style::text_1());
    let clip = Rect::from_min_max(r.min, Pos2::new(end - 6.0, r.bottom()));
    ui.painter_at(clip).galley(
        Pos2::new(r.left() + 22.0, r.center().y - g.size().y / 2.0),
        g,
        style::text_1(),
    );
    resp.on_hover_text(name).clicked()
}

fn signal_row(ui: &mut egui::Ui, r: Rect, key: &str, name: &str, unit: &str, inset: bool, picked: bool) -> bool {
    let resp = ui.interact(r, ui.scope_id().with(("signal", key)), egui::Sense::click());
    listrow::paint(ui.painter(), r, 4, listrow::Mark::of(picked, resp.hovered()));
    let left = r.left() + if inset { 22.0 } else { 6.0 };
    let icon = Rect::from_center_size(Pos2::new(left + 6.0, r.center().y), Vec2::splat(12.0));
    if picked {
        crate::ui::icons::paint(ui, "check", icon, style::text_1());
    } else if resp.hovered() {
        crate::ui::icons::paint(ui, "plus", icon, style::text_3());
    }
    let u = style::galley_mono(ui, unit, 9.5, style::text_3());
    let end = r.right() - 6.0 - u.size().x;
    ui.painter()
        .galley(Pos2::new(end, r.center().y - u.size().y / 2.0), u, style::text_3());
    let g = if inset {
        style::galley_mono(ui, name, 11.0, style::text_1())
    } else {
        style::galley(ui, name, 12.0, Weight::W400, style::text_1(), 0.0)
    };
    let clip = Rect::from_min_max(r.min, Pos2::new(end - 6.0, r.bottom()));
    ui.painter_at(clip).galley(
        Pos2::new(left + 18.0, r.center().y - g.size().y / 2.0),
        g,
        style::text_1(),
    );
    resp.on_hover_text(crate::i18n::tr(name)).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::signals::tests::details;

    fn log() -> Details {
        Details::from_json(&details("PX4", "log"))
    }

    fn count(rows: &[Row<'_>]) -> (usize, usize, usize) {
        let of = |f: fn(&Row<'_>) -> bool| rows.iter().filter(|r| f(r)).count();
        (
            of(|r| matches!(r, Row::Head(_))),
            of(|r| matches!(r, Row::Message(..))),
            of(|r| matches!(r, Row::Signal { .. })),
        )
    }

    #[test]
    fn the_list_shows_plain_names_or_every_message() {
        let d = log();
        let mut open = HashSet::new();
        assert_eq!(count(&rows(&d, "", false, &open)), (2, 0, 3));
        assert_eq!(count(&rows(&d, "vibr", false, &open)), (1, 0, 1));
        assert_eq!(count(&rows(&d, "", true, &open)), (0, 1, 0));
        // a search opens the message a field was found in
        assert_eq!(count(&rows(&d, "gyr", true, &open)), (0, 1, 1));
        open.insert("IMU#1".to_string());
        assert_eq!(count(&rows(&d, "", true, &open)), (0, 1, 1));
        assert_eq!(count(&rows(&d, "nothing", true, &open)), (0, 0, 0));
    }

    #[test]
    fn a_press_adds_a_signal_and_another_removes_it() {
        let mut p = Plotting::default();
        p.toggle("altitude");
        p.toggle("roll");
        p.toggle("altitude");
        assert_eq!(p.picked, ["roll"]);
        for i in 0..MAX_SIGNALS {
            p.toggle(&format!("s{i}"));
        }
        assert_eq!(p.picked.len(), MAX_SIGNALS);
        assert!(p.message.1);
    }

    #[test]
    fn a_template_names_what_this_log_does_not_have() {
        let mut p = Plotting {
            templates: templates_from(&json!({"templates": [
                {"name": "Mine", "signals": ["altitude", "raw:IMU#1/GyrX", "raw:ESC#0/RPM"]}, {"name": "bad"}]})),
            ..Plotting::default()
        };
        assert_eq!(p.templates.len(), 1);
        p.apply(&log(), "Mine");
        assert_eq!(p.picked.len(), 3);
        assert_eq!(p.message, ("Not in this log: ESC#0/RPM".to_string(), false));
    }
}
