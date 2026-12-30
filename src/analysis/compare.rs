//! The review's Compare view: up to four logs in one diagram, each in its own
//! colour, lined up at takeoff and moved by hand where that is not enough.
//! Under the diagrams stand the numbers that differ and the parameters that
//! were changed.

use std::time::Duration;

use corvus_core::logs::compare as rules;
use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};
use serde_json::Value;

use super::model;
use super::plot::{self, Extras, Mark, Plot, PlotState, Series};
use super::plotview::diagram;
use super::review::ReviewData;
use super::signals::{self, Anchor, Details, Note, Signal, Source};
use super::templates::{Template, Templates};
use super::trackmap::Imagery;
use super::tracks::Tracks;
use crate::i18n::{tr, tr_fmt};
use crate::net::bg::Pending;
use crate::net::http::Server;
use crate::ui::card::{self, Look};
use crate::ui::form::{self, Form};
use crate::ui::kit::{self, Button, Choice, Variant};
use crate::ui::style::{self, Weight};

pub use corvus_core::logs::compare::MAX_LOGS;
/// Changed parameters listed before the rest is asked for.
const PARAMS_SHOWN: usize = 25;

/// A log beside the one the review is open on.
struct Other {
    source: Source,
    load: Option<Pending<Result<Value, String>>>,
    error: String,
    data: Option<(ReviewData, Details, Vec<Note>)>,
    shift: f64,
}

/// One log as the comparison sees it.
#[derive(Clone, Copy)]
pub struct Log<'a> {
    pub label: &'a str,
    pub data: &'a ReviewData,
    pub details: &'a Details,
    pub notes: &'a [Note],
    /// Seconds this log was moved by hand.
    pub shift: f64,
    /// Its colour slot.
    pub slot: usize,
}

impl Log<'_> {
    /// A moment of this log on the shared time axis.
    pub fn shared(&self, t: f64) -> f64 {
        t - self.details.anchor.0 + self.shift
    }

    fn own(&self, t: f64) -> f64 {
        t + self.details.anchor.0 - self.shift
    }

    pub fn color(&self) -> Color32 {
        plot::series_color(self.slot)
    }
}

pub struct Comparing {
    others: Vec<Other>,
    pub picked: Vec<String>,
    pub view: Option<(f64, f64)>,
    pub diagrams: Vec<Diagram>,
    pub tracks: Tracks,
    states: Vec<PlotState>,
    stale: bool,
    cursor: Option<f64>,
    all_params: bool,
    /// The least severe message listed.
    severity: String,
    /// What a template asks for that cannot be drawn here.
    message: String,
}

/// One signal of several logs.
pub struct Diagram {
    pub plot: Plot,
    pub slots: Vec<usize>,
}

impl Default for Comparing {
    fn default() -> Comparing {
        Comparing {
            others: Vec::new(),
            picked: vec!["altitude".into()],
            view: None,
            diagrams: Vec::new(),
            tracks: Tracks::default(),
            states: Vec::new(),
            stale: true,
            cursor: None,
            all_params: false,
            severity: "all".into(),
            message: String::new(),
        }
    }
}

/// The signals at least two logs share, or all of the only one, the common
/// ones first.
pub fn offered<'a>(logs: &[Log<'a>]) -> Vec<&'a Signal> {
    let mut out: Vec<&Signal> = Vec::new();
    for (i, log) in logs.iter().enumerate() {
        for s in &log.details.signals {
            if out.iter().any(|o| o.key == s.key) {
                continue;
            }
            let shared = logs
                .iter()
                .enumerate()
                .any(|(j, o)| j != i && o.details.signal(&s.key).is_some() && log.details.comparable(s, o.details));
            if shared || logs.len() == 1 {
                out.push(s);
            }
        }
    }
    out.sort_by_key(|s| s.scope == signals::Scope::Log);
    out
}

/// The logs that can stand in one diagram for `key`: the first that has the
/// signal and every one comparable to it.
fn holding<'a>(logs: &[Log<'a>], key: &str) -> Vec<(Log<'a>, &'a Signal)> {
    let mut out: Vec<(Log<'a>, &'a Signal)> = Vec::new();
    for log in logs {
        if let Some(s) = log.details.signal(key) {
            if out
                .first()
                .is_none_or(|(first, _)| log.details.comparable(s, first.details))
            {
                out.push((*log, s));
            }
        }
    }
    out
}

pub fn diagrams(logs: &[Log<'_>], keys: &[String]) -> Vec<Diagram> {
    keys.iter()
        .filter_map(|key| {
            let held = holding(logs, key);
            let (_, signal) = held.first()?;
            let mut slots = Vec::new();
            let mut series: Vec<Series> = Vec::new();
            for (log, s) in &held {
                let Some(mut line) = signals::samples(log.data, s) else {
                    continue;
                };
                line.x.iter_mut().for_each(|x| *x = log.shared(*x));
                line.name = log.label.to_string();
                slots.push(log.slot);
                series.push(line);
            }
            Some(Diagram {
                plot: Plot {
                    title: signal.name.clone(),
                    group: String::new(),
                    unit: signal.unit.clone(),
                    xlabel: axis_title(logs).to_string(),
                    ylabel: String::new(),
                    equal: false,
                    threshold: None,
                    note: String::new(),
                    origin: None,
                    series,
                },
                slots,
            })
        })
        .collect()
}

/// What zero on the shared time axis is.
fn axis_title(logs: &[Log<'_>]) -> &'static str {
    let all = |a: Anchor| logs.iter().all(|l| l.details.anchor.1 == a);
    if all(Anchor::Takeoff) {
        "Time from takeoff (s)"
    } else if all(Anchor::Armed) {
        "Time from arming (s)"
    } else {
        "Time from the common start (s)"
    }
}

/// The notes of every log on the shared time axis, in the colour of their log.
pub fn marks(logs: &[Log<'_>]) -> Vec<Mark> {
    logs.iter()
        .flat_map(|log| {
            signals::marks(log.notes).into_iter().map(|mut m| {
                m.from = log.shared(m.from);
                m.to = log.shared(m.to);
                m.color = Some(log.color());
                m.text = format!("{}: {}", log.label, m.text);
                m
            })
        })
        .collect()
}

/// One line of a table: what it is, and the value of each log.
pub type Row = (String, Vec<String>);

/// The time a log was armed, or all of it when it never was.
fn flown(log: &Log<'_>) -> (f64, f64) {
    log.data.armed.unwrap_or((f64::MIN, f64::MAX))
}

/// The numbers of each log: over the time shown, else over the flight.
pub fn facts(logs: &[Log<'_>], view: Option<(f64, f64)>) -> Vec<Row> {
    let mut rows = Vec::new();
    if view.is_none() {
        let seconds = |key: &str| -> Vec<String> {
            let of = |l: &Log<'_>| l.data.summary.get(key).and_then(Value::as_f64);
            logs.iter()
                .map(|l| of(l).map_or("\u{2014}".into(), |s| format!("{s:.0} s")))
                .collect()
        };
        rows.push(("Duration".to_string(), seconds("duration_s")));
        rows.push(("Armed".to_string(), seconds("armed_s")));
    }
    for (name, key, how) in rules::FACTS {
        let held = holding(logs, key);
        let mut unit = "";
        let values: Vec<Option<f64>> = logs
            .iter()
            .map(|log| {
                let (_, s) = held.iter().find(|(l, _)| l.slot == log.slot)?;
                unit = &s.unit;
                let range = view.map_or_else(|| flown(log), |(a, b)| (log.own(a), log.own(b)));
                let line = signals::samples(log.data, s)?;
                rules::fact(&line.x, &line.y, range, how)
            })
            .collect();
        if values.iter().any(Option::is_some) {
            let cells = values
                .iter()
                .map(|v| v.map_or("\u{2014}".into(), |v| format!("{v:.1} {unit}")));
            rows.push((name.to_string(), cells.collect()));
        }
    }
    rows
}

/// A parameter's value as short as it can be read.
fn number(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e9 {
        return format!("{v:.0}");
    }
    let digits = (5 - v.abs().log10().floor() as i32).clamp(0, 9) as usize;
    let text = format!("{v:.digits$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    }
}

/// The parameters that differ between the first log and another of the same
/// autopilot. Both have to carry one for it to count as changed.
pub fn changed(logs: &[Log<'_>]) -> Vec<Row> {
    let Some(first) = logs.first() else {
        return Vec::new();
    };
    let same = |log: &Log<'_>| log.details.stack == first.details.stack;
    first
        .details
        .params
        .iter()
        .filter_map(|(name, value)| {
            let values: Vec<Option<f64>> = logs
                .iter()
                .map(|l| l.details.params.get(name).copied().filter(|_| same(l)))
                .collect();
            let any = values.iter().flatten().any(|v| rules::differ(*v, *value));
            let cells = values.iter().map(|v| v.map_or("\u{2014}".into(), number)).collect();
            any.then(|| (name.clone(), cells))
        })
        .collect()
}

/// Whether there is another log to hold the first one's parameters against.
pub fn params_comparable(logs: &[Log<'_>]) -> bool {
    logs.first().is_some_and(|f| {
        let has = |l: &Log<'_>| l.details.stack == f.details.stack && !l.details.params.is_empty();
        has(f) && logs[1..].iter().any(has)
    })
}

/// A log's anchor in words.
pub fn anchor_text(log: &Log<'_>) -> String {
    let t = format!("{:.1}", log.details.anchor.0);
    let text = match log.details.anchor.1 {
        Anchor::Takeoff => "Takeoff at {t} s",
        Anchor::Armed => "No takeoff found, armed at {t} s",
        Anchor::Start => "Never armed, start of the log",
    };
    tr_fmt(text, &[("t", &t)])
}

impl Comparing {
    /// All logs that are read, the open one first.
    pub fn logs<'a>(&'a self, main: Log<'a>, labels: &'a [String]) -> Vec<Log<'a>> {
        let mut out = vec![main];
        for (i, o) in self.others.iter().enumerate() {
            if let (Some((data, details, notes)), Some(label)) = (&o.data, labels.get(i)) {
                out.push(Log {
                    label,
                    data,
                    details,
                    notes,
                    shift: o.shift,
                    slot: i + 1,
                });
            }
        }
        out
    }

    pub fn labels(&self) -> Vec<String> {
        self.others.iter().map(|o| o.source.label()).collect()
    }

    /// Whether another log is read and there is something drawn to print.
    pub fn ready(&self) -> bool {
        !self.diagrams.is_empty() && self.others.iter().any(|o| o.data.is_some())
    }

    /// Shows the surroundings of a note of the open log in every log.
    pub fn focus(&mut self, main: &Log<'_>, range: (f64, f64)) {
        self.view = Some((main.shared(range.0), main.shared(range.1)));
    }

    /// Reads `others` beside the open log and draws what an AI client chose.
    pub fn present(
        &mut self,
        ctx: &egui::Context,
        server: &Server,
        others: Vec<Source>,
        signals: &[String],
        view: Option<(f64, f64)>,
    ) {
        for source in others {
            self.add(ctx, server, source);
        }
        if !signals.is_empty() {
            self.picked = signals.to_vec();
        }
        self.view = view;
        self.stale = true;
    }

    /// Draws a template's signals over its part of the flight. A raw signal is
    /// drawn in the Plot view only and is named.
    fn apply(&mut self, main: &Log<'_>, offered: &[Signal], t: &Template) {
        let (drawn, missing): (Vec<&String>, Vec<&String>) =
            t.signals.iter().partition(|k| offered.iter().any(|s| s.key == **k));
        self.picked = drawn.into_iter().cloned().collect();
        let mut said = Vec::new();
        let (raw, absent): (Vec<&str>, Vec<&str>) = missing
            .iter()
            .map(|k| k.as_str())
            .partition(|k| k.starts_with(super::plotview::RAW));
        for (keys, text) in [
            (raw, "Only in the Plot view: {signals}"),
            (absent, "Not in this log: {signals}"),
        ] {
            let bare = |k: &str| {
                k.trim_start_matches(super::plotview::RAW)
                    .trim_start_matches("plot:")
                    .to_string()
            };
            let list = keys.into_iter().map(bare).collect::<Vec<_>>().join(", ");
            if !list.is_empty() {
                said.push(tr_fmt(text, &[("signals", &list)]));
            }
        }
        match t.range(main.details) {
            Ok(range) => self.view = range.map(|(a, b)| (main.shared(a), main.shared(b))),
            Err(why) => {
                self.view = None;
                said.push(why);
            }
        }
        self.message = said.join(". ");
        self.stale = true;
    }

    fn add(&mut self, ctx: &egui::Context, server: &Server, source: Source) {
        if self.others.len() + 1 >= MAX_LOGS || self.others.iter().any(|o| o.source == source) {
            return;
        }
        let (server, from) = (server.clone(), source.clone());
        self.others.push(Other {
            source,
            load: Some(Pending::spawn(ctx, move || signals::read_all(&server, &from))),
            error: String::new(),
            data: None,
            shift: 0.0,
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        for o in &mut self.others {
            if let Some(answer) = o.load.as_ref().and_then(Pending::take) {
                o.load = None;
                self.stale = true;
                match answer {
                    Ok(v) => {
                        o.data = Some((
                            ReviewData::from_json(&v["review"]),
                            Details::from_json(&v["details"]),
                            signals::notes_from(&v["notes"]),
                        ));
                    }
                    Err(e) => o.error = e,
                }
            }
        }
        if self.others.iter().any(|o| o.load.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// Draws the view. `saved` and `tlogs` are what can be added.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        f: &mut Form,
        main: Log<'_>,
        source: &Source,
        server: &Server,
        saved: &[String],
        tlogs: &[String],
        templates: &mut Templates,
        imagery: &Imagery,
    ) {
        self.poll(ui.ctx());
        self.logs_card(ui, f, &main, source, server, saved, tlogs);
        let labels = self.labels();
        let logs = self.logs(main, &labels);
        let offered: Vec<Signal> = offered(&logs).into_iter().cloned().collect();
        if self.stale {
            let drawn = diagrams(&logs, &self.picked);
            self.states = drawn.iter().map(|_| PlotState::default()).collect();
            let mut tracks = std::mem::take(&mut self.tracks);
            tracks.update(&self.logs(main, &labels));
            self.tracks = tracks;
            self.diagrams = drawn;
            self.stale = false;
        }
        self.templates_row(ui, f, &main, &offered, server, templates);
        self.signals_row(ui, f, &offered);
        let labels = self.labels();
        let marks = marks(&self.logs(main, &labels));
        let plots: Vec<(f64, f64)> = self
            .diagrams
            .iter()
            .filter_map(|d| signals::span(std::slice::from_ref(&d.plot)))
            .collect();
        let whole = plots.into_iter().reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)));
        let mut cursor = None;
        if let Some(time) = self.view.or(whole) {
            for (i, d) in self.diagrams.iter().enumerate() {
                let title = tr(&d.plot.title).to_uppercase();
                let g = style::galley(ui, &title, 11.0, Weight::W700, style::text_2(), 0.6);
                let h = g.size().y;
                ui.painter().galley(Pos2::new(f.x + 2.0, f.y), g, style::text_2());
                f.y += h + 6.0;
                let colors: Vec<Color32> = d.slots.iter().map(|s| plot::series_color(*s)).collect();
                let extras = Extras {
                    marks: &marks,
                    time: Some(time),
                    placing: false,
                    colors: &colors,
                    cursor: self.cursor,
                };
                let out = diagram(ui, f, &d.plot, &[], &mut self.states[i], ("compare", i), &extras);
                cursor = cursor.or(out.cursor);
                if let Some(view) = out.zoomed {
                    self.view = view;
                }
            }
        }
        self.cursor = cursor;
        if self.logs(main, &labels).len() < 2 {
            return;
        }
        if self.tracks.show(ui, f, server, imagery, self.view.is_some()) {
            self.stale = true;
            ui.ctx().request_repaint();
        }
        let logs = self.logs(main, &labels);
        let view = self.view;
        let rows = facts(&logs, view);
        let note = match view {
            Some((a, b)) => tr_fmt(
                "Over the time shown, {from} to {to} s.",
                &[("from", &format!("{a:.1}")), ("to", &format!("{b:.1}"))],
            ),
            None => tr("Over the time each vehicle was armed.").into_owned(),
        };
        table_card(ui, f, "Differences", &note, &logs, &rows, false);
        let mut flip = false;
        let rows = changed(&logs);
        let total = rows.len();
        let shown = if self.all_params {
            total
        } else {
            total.min(PARAMS_SHOWN)
        };
        let note = if !params_comparable(&logs) {
            "Only logs of the same autopilot that carry their parameters can be compared here."
        } else if total == 0 {
            "No parameter differs."
        } else {
            ""
        };
        table_card(ui, f, "Changed parameters", note, &logs, &rows[..shown], true);
        if total > PARAMS_SHOWN {
            let n = total.to_string();
            let label = if self.all_params {
                tr("Show fewer").into_owned()
            } else {
                tr_fmt("Show all {n}", &[("n", &n)])
            };
            let b = Button::new(&label, Variant::Secondary).small();
            let r = Rect::from_min_size(Pos2::new(f.x, f.y), Vec2::new(b.width(ui), b.height()));
            if b.show(ui, r, "compareparams") {
                flip = true;
            }
            f.y = r.bottom() + 12.0;
        }
        let picked = messages_card(ui, f, &logs, view, &self.severity);
        self.all_params ^= flip;
        if let Some(v) = picked {
            self.severity = v;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn logs_card(
        &mut self,
        ui: &mut egui::Ui,
        f: &mut Form,
        main: &Log<'_>,
        source: &Source,
        server: &Server,
        saved: &[String],
        tlogs: &[String],
    ) {
        let slot = card::reserve(ui.painter());
        let top = f.y;
        let mut inner = Form::new(f.x + 19.0, top + 19.0, f.w - 38.0);
        let (_, th) = form::head_title(ui, Pos2::new(inner.x, inner.y), "Logs compared");
        inner.y += th + 10.0;
        log_row(ui, &mut inner, 0, main.label, &anchor_text(main), false);
        let labels = self.labels();
        let mut gone = None;
        let mut moved = false;
        for (i, label) in labels.iter().enumerate() {
            let (note, error) = {
                let o = &self.others[i];
                match (&o.data, o.load.is_some()) {
                    (Some((data, details, notes)), _) => {
                        let log = Log {
                            label,
                            data,
                            details,
                            notes,
                            shift: o.shift,
                            slot: i + 1,
                        };
                        (anchor_text(&log), false)
                    }
                    (None, true) => (tr("Reading…").into_owned(), false),
                    (None, false) => (o.error.clone(), true),
                }
            };
            let row = log_row(ui, &mut inner, i + 1, label, &note, error);
            let o = &mut self.others[i];
            let r = Rect::from_min_size(Pos2::new(row.right() - 28.0, row.center().y - 14.0), Vec2::splat(28.0));
            if kit::icon_btn(ui, r, "x", "Remove from the comparison", false, ("compareremove", i)) {
                gone = Some(i);
            }
            if o.data.is_some() {
                moved |= shift_control(ui, r.left() - 8.0, row.center().y, &mut o.shift, i);
            }
        }
        if let Some(i) = gone {
            self.others.remove(i);
            self.stale = true;
        }
        self.stale |= moved;
        inner.y += 6.0;
        if self.others.len() + 1 < MAX_LOGS {
            let free = |s: &Source| s != source && self.others.iter().all(|o| o.source != *s);
            let logs = saved.iter().map(|n| Source::Saved(n.clone())).filter(free);
            let recordings = tlogs.iter().map(|n| Source::Tlog(n.clone())).filter(free);
            let choices: Vec<(Choice, Source)> = logs
                .chain(recordings)
                .enumerate()
                .map(|(i, s)| (Choice::new(i.to_string(), s.label()), s))
                .collect();
            let list: Vec<Choice> = choices.iter().map(|c| c.0.clone()).collect();
            let browse = Button::new("Open from this computer", Variant::Ghost)
                .icon("folder-open")
                .small();
            let (bw, bh) = (browse.width(ui), browse.height());
            let h = form::control_h();
            let sel = Rect::from_min_size(
                Pos2::new(inner.x, inner.y),
                Vec2::new((inner.w - bw - 8.0).min(320.0), h),
            );
            let hint = if list.is_empty() {
                "No other logs here yet"
            } else {
                "Add a log"
            };
            if let Some(v) = kit::select(ui, sel, &list, "", hint, false, "Log to compare with", "compareadd") {
                if let Some((_, s)) = choices.into_iter().find(|c| c.0.value == v) {
                    self.add(ui.ctx(), server, s);
                }
            }
            let at = Pos2::new(sel.right() + 8.0, inner.y + (h - bh) / 2.0);
            if browse.show(ui, Rect::from_min_size(at, Vec2::new(bw, bh)), "comparebrowse") {
                let filter = crate::ui::filepicker::Filter {
                    name: "Flight log",
                    extensions: &["ulg", "bin", "ULG", "BIN"],
                };
                if let Some(p) = crate::ui::filepicker::pick_file("Open a flight log", Some(filter), None) {
                    self.add(ui.ctx(), server, Source::File(p.to_string_lossy().into_owned()));
                }
            }
            inner.y += h;
        } else {
            form::note(ui, &mut inner, "Four logs are the most one diagram can show clearly.");
        }
        let r = Rect::from_min_max(Pos2::new(f.x, top), Pos2::new(f.x + f.w, inner.y + 19.0));
        card::fill(ui.painter(), slot, r, Look::Page);
        f.y = r.bottom() + 12.0;
    }

    /// The saved selections, and the button that adds this one.
    fn templates_row(
        &mut self,
        ui: &mut egui::Ui,
        f: &mut Form,
        main: &Log<'_>,
        offered: &[Signal],
        server: &Server,
        templates: &mut Templates,
    ) {
        let h = form::control_h();
        let (x, chosen) = templates.row(ui, (f.x, f.y), (f.w, h), server, "comparetemplate");
        if let Some(t) = chosen {
            self.apply(main, offered, &t);
        }
        let b = Button::new("Save as template", Variant::Secondary)
            .icon("save")
            .small()
            .enabled(!self.picked.is_empty());
        let at = Pos2::new(x, f.y + (h - b.height()) / 2.0);
        let r = Rect::from_min_size(at, Vec2::new(b.width(ui), b.height()));
        if b.show(ui, r, "comparesave") {
            let shown = self.view.map(|(a, b)| (main.own(a), main.own(b)));
            templates.ask(self.picked.clone(), shown, main.details, |k| {
                offered.iter().any(|s| s.key == k)
            });
        }
        f.y += h + 8.0;
        templates.trouble(ui, f);
        if !self.message.is_empty() {
            let g = kit::wrapped(ui, &self.message, 11.5, style::text_2(), f.w);
            let gh = g.size().y;
            ui.painter().galley(Pos2::new(f.x, f.y), g, style::text_2());
            f.y += gh + 8.0;
        }
    }

    /// The common signals as switches, the others of these logs in a list.
    fn signals_row(&mut self, ui: &mut egui::Ui, f: &mut Form, offered: &[Signal]) {
        let mut toggle: Option<String> = None;
        let (mut x, mut line_h) = (f.x, 0.0f32);
        let mut place = |f: &mut Form, w: f32, h: f32| {
            if x > f.x && x + w > f.x + f.w {
                x = f.x;
                f.y += line_h + 6.0;
                line_h = 0.0;
            }
            let r = Rect::from_min_size(Pos2::new(x, f.y), Vec2::new(w, h));
            x += w + 6.0;
            line_h = line_h.max(h);
            r
        };
        let on = |k: &str| self.picked.iter().any(|p| p == k);
        for s in offered.iter().filter(|s| s.scope != signals::Scope::Log || on(&s.key)) {
            let variant = if on(&s.key) {
                Variant::Primary
            } else {
                Variant::Secondary
            };
            let b = Button::new(&s.name, variant).small();
            let r = place(f, b.width(ui), b.height());
            if b.show(ui, r, ("comparesignal", s.key.as_str())) {
                toggle = Some(s.key.clone());
            }
        }
        let more: Vec<Choice> = offered
            .iter()
            .filter(|s| s.scope == signals::Scope::Log && !on(&s.key))
            .map(|s| Choice::new(s.key.clone(), format!("{} \u{b7} {}", tr(&s.group), tr(&s.name))))
            .collect();
        if !more.is_empty() {
            let r = place(f, 200.0, 26.0);
            let picked = kit::select(ui, r, &more, "", "More signals", false, "More signals", "comparemore");
            toggle = picked.or(toggle);
        }
        if self.view.is_some() {
            let b = Button::new("Show the whole flight", Variant::Secondary)
                .icon("maximize-2")
                .small();
            let r = place(f, b.width(ui), b.height());
            if b.show(ui, r, "comparewhole") {
                self.view = None;
            }
        }
        f.y += line_h + 12.0;
        if let Some(key) = toggle {
            if let Some(at) = self.picked.iter().position(|k| *k == key) {
                self.picked.remove(at);
            } else {
                self.picked.push(key);
            }
            self.message.clear();
            self.stale = true;
        }
    }
}

/// One log in the list: its colour, its name and what it is lined up at.
fn log_row(ui: &mut egui::Ui, f: &mut Form, slot: usize, label: &str, note: &str, error: bool) -> Rect {
    let r = f.rect(34.0);
    let color = plot::series_color(slot);
    ui.painter()
        .circle_filled(Pos2::new(r.left() + 6.0, r.center().y), 5.0, color);
    // the shift control and the remove button of the row stand at its right
    let end = if slot == 0 {
        r.right()
    } else {
        r.right() - SHIFT_W - 44.0
    };
    let clip = Rect::from_min_max(r.min, Pos2::new(end, r.bottom()));
    let p = ui.painter_at(clip);
    let g = style::galley_mono(ui, label, 12.0, style::text_1());
    p.galley(Pos2::new(r.left() + 20.0, r.top() + 2.0), g, style::text_1());
    let ink = if error { style::critical() } else { style::text_3() };
    let g = style::galley(ui, note, 11.0, Weight::W400, ink, 0.0);
    p.galley(Pos2::new(r.left() + 20.0, r.top() + 18.0), g, ink);
    f.y = r.bottom() + 4.0;
    r
}

const SHIFT_W: f32 = 28.0 * 4.0 + 64.0;

/// Moves a log in time by a second or a tenth. Returns whether it moved.
fn shift_control(ui: &mut egui::Ui, right: f32, mid: f32, shift: &mut f64, id: usize) -> bool {
    let mut x = right - SHIFT_W;
    let before = *shift;
    let button = |ui: &mut egui::Ui, x: &mut f32, icon: &'static str, title: &str, by: f64, shift: &mut f64| {
        let r = Rect::from_min_size(Pos2::new(*x, mid - 14.0), Vec2::splat(28.0));
        if kit::icon_btn(ui, r, icon, title, false, ("compareshift", id, title.to_string())) {
            *shift = ((*shift + by) * 10.0).round() / 10.0;
        }
        *x += 28.0;
    };
    button(ui, &mut x, "chevron-left", "One second earlier", -1.0, shift);
    button(ui, &mut x, "minus", "A tenth of a second earlier", -0.1, shift);
    let g = style::galley_mono(ui, &format!("{:+.1} s", *shift + 0.0), 11.5, style::text_1());
    ui.painter()
        .galley(Pos2::new(x + 32.0, mid) - g.size() / 2.0, g, style::text_1());
    x += 64.0;
    button(ui, &mut x, "plus", "A tenth of a second later", 0.1, shift);
    button(ui, &mut x, "chevron-right", "One second later", 1.0, shift);
    *shift != before
}

/// The messages of one moment: its second on the shared time axis, and what
/// each log says there.
type Moment<'a> = (Option<i64>, Vec<Vec<&'a Value>>);

/// What the logs say, second by second, one column per log: `view` limits it
/// to the time shown, `severity` to that and worse.
fn moments<'a>(logs: &[Log<'a>], view: Option<(f64, f64)>, severity: &str) -> Vec<Moment<'a>> {
    let limit = model::message_limit(severity);
    let mut rows: std::collections::BTreeMap<Option<i64>, Vec<Vec<&'a Value>>> = Default::default();
    for (i, log) in logs.iter().enumerate() {
        for m in &log.data.messages {
            if model::message_rank(m.get("level").and_then(Value::as_str).unwrap_or("")) > limit {
                continue;
            }
            let at = m.get("t").and_then(Value::as_f64).map(|t| log.shared(t));
            if view.is_some_and(|(a, b)| at.is_none_or(|t| t < a || t > b)) {
                continue;
            }
            let row = rows
                .entry(at.map(|t| t.floor() as i64))
                .or_insert_with(|| vec![Vec::new(); logs.len()]);
            row[i].push(m);
        }
    }
    rows.into_iter().collect()
}

/// The messages of the logs side by side, in one list. Returns the severity
/// picked.
fn messages_card(
    ui: &mut egui::Ui,
    f: &mut Form,
    logs: &[Log<'_>],
    view: Option<(f64, f64)>,
    severity: &str,
) -> Option<String> {
    const TIME_W: f32 = 46.0;
    let slot = card::reserve(ui.painter());
    let top = f.y;
    let mut inner = Form::new(f.x + 19.0, top + 19.0, f.w - 38.0);
    let (_, th) = form::head_title(ui, Pos2::new(inner.x, inner.y), "Flight log messages");
    let choices = [
        Choice::new("all", "All messages"),
        Choice::new("warning", "Warnings and worse"),
        Choice::new("error", "Errors only"),
    ];
    let h = form::control_h();
    let sel = Rect::from_min_size(
        Pos2::new(inner.x + inner.w - 190.0, inner.y + (th - h) / 2.0),
        Vec2::new(190.0, h),
    );
    let hint = "Minimum message severity";
    let picked = kit::select(ui, sel, &choices, severity, "", false, hint, "comparemsgfilter");
    inner.y += th.max(h) + 10.0;
    let rows = moments(logs, view, severity);
    let col = (inner.w - TIME_W - 12.0) / logs.len() as f32;
    let left_of = |left: f32, i: usize| left + TIME_W + col * i as f32;
    for (i, log) in logs.iter().enumerate() {
        let label = crate::ui::pathfield::fit_middle(log.label, col - 26.0, |t| {
            style::galley_mono(ui, t, 11.0, style::text_2()).size().x
        });
        let g = style::galley_mono(ui, &label, 11.0, style::text_2());
        let at = Pos2::new(left_of(inner.x, i), inner.y);
        ui.painter()
            .circle_filled(Pos2::new(at.x + 9.0, at.y + g.size().y / 2.0), 4.0, log.color());
        ui.painter().galley(Pos2::new(at.x + 18.0, at.y), g, style::text_2());
    }
    inner.y += 22.0;
    let bottom = super::lists::list_box(
        ui,
        Pos2::new(inner.x, inner.y),
        inner.w,
        380.0,
        "comparemessages",
        style::terminal_bg(),
        |ui, left, top, _| {
            if rows.is_empty() {
                let text = if view.is_some() {
                    "No messages in the time shown."
                } else {
                    "No messages at that severity."
                };
                let g = style::galley(ui, text, 11.5, Weight::W400, style::text_3(), 0.0);
                let h = g.size().y + 12.0;
                ui.painter()
                    .galley(Pos2::new(left + 6.0, top + 6.0), g, style::text_3());
                return h;
            }
            let mut y = top + 4.0;
            for (second, cells) in &rows {
                let start = y;
                let mut end = y + 17.0;
                for (i, cell) in cells.iter().enumerate() {
                    let x = left_of(left, i);
                    let mut cy = start;
                    for m in cell {
                        let level = m.get("level").and_then(Value::as_str).unwrap_or("info");
                        let text = m.get("text").and_then(Value::as_str).unwrap_or("");
                        let ink = style::terminal_text();
                        let mut job = egui::text::LayoutJob::single_section(
                            text.to_string(),
                            egui::TextFormat {
                                font_id: style::mono(11.0),
                                color: ink,
                                line_height: Some(16.0),
                                ..Default::default()
                            },
                        );
                        job.wrap.max_width = (col - 26.0).max(40.0);
                        job.wrap.break_anywhere = true;
                        let g = ui.ctx().fonts_mut(|f| f.layout_job(job));
                        let h = g.size().y;
                        // the bar has the colour of the severity
                        let bar = Rect::from_min_size(Pos2::new(x + 8.0, cy + 2.0), Vec2::new(3.0, h - 4.0));
                        ui.painter().rect_filled(bar, 1, super::review::message_color(level));
                        ui.painter().galley(Pos2::new(x + 18.0, cy), g, ink);
                        cy += h + 2.0;
                    }
                    end = end.max(cy);
                }
                let time = second.map_or("\u{2014}".to_string(), |s| format!("{s:+} s"));
                let g = style::galley_mono(ui, &time, 10.0, style::text_3());
                ui.painter().galley(
                    Pos2::new(left + TIME_W - 4.0 - g.size().x, start + 2.0),
                    g,
                    style::text_3(),
                );
                y = end + 3.0;
                ui.painter().hline(
                    egui::Rangef::new(left + 4.0, left_of(left, logs.len())),
                    y,
                    Stroke::new(1.0, style::border_soft().gamma_multiply(0.5)),
                );
                y += 3.0;
            }
            for i in 0..logs.len() {
                ui.painter().vline(
                    left_of(left, i),
                    egui::Rangef::new(top, y),
                    Stroke::new(1.0, style::border_soft()),
                );
            }
            y - top + 4.0
        },
    );
    let r = Rect::from_min_max(Pos2::new(f.x, top), Pos2::new(f.x + f.w, bottom + 19.0));
    card::fill(ui.painter(), slot, r, Look::Page);
    f.y = r.bottom() + 12.0;
    picked
}

/// A table with one column per log. A cell that differs from the first log's
/// is set in bold when `mark` is on.
fn table_card(ui: &mut egui::Ui, f: &mut Form, title: &str, note: &str, logs: &[Log<'_>], rows: &[Row], mark: bool) {
    let slot = card::reserve(ui.painter());
    let top = f.y;
    let mut inner = Form::new(f.x + 19.0, top + 19.0, f.w - 38.0);
    let (_, th) = form::head_title(ui, Pos2::new(inner.x, inner.y), title);
    inner.y += th + 10.0;
    if !note.is_empty() {
        form::note(ui, &mut inner, note);
        inner.y += 8.0;
    }
    if !rows.is_empty() {
        let name_w = inner.w * 0.34;
        let col = (inner.w - name_w) / logs.len() as f32;
        let right = |i: usize| inner.x + name_w + col * (i as f32 + 1.0);
        for (i, log) in logs.iter().enumerate() {
            let label = crate::ui::pathfield::fit_middle(log.label, col - 26.0, |t| {
                style::galley_mono(ui, t, 11.0, style::text_2()).size().x
            });
            let g = style::galley_mono(ui, &label, 11.0, style::text_2());
            let x = right(i) - g.size().x;
            let y = inner.y + g.size().y / 2.0;
            ui.painter().circle_filled(Pos2::new(x - 9.0, y), 4.0, log.color());
            ui.painter().galley(Pos2::new(x, inner.y), g, style::text_2());
        }
        inner.y += 22.0;
        for (name, cells) in rows {
            let row = inner.rect(26.0);
            inner.y = row.bottom();
            if !ui.is_rect_visible(row) {
                continue;
            }
            ui.painter()
                .hline(row.x_range(), row.top(), Stroke::new(1.0, style::border_soft()));
            let g = if mark {
                style::galley_mono(ui, name, 11.0, style::text_1())
            } else {
                style::galley(ui, name, 12.0, Weight::W400, style::text_1(), 0.0)
            };
            let clip = Rect::from_min_max(row.min, Pos2::new(row.left() + name_w, row.bottom()));
            ui.painter_at(clip).galley(
                Pos2::new(row.left(), row.center().y - g.size().y / 2.0),
                g,
                style::text_1(),
            );
            for (i, cell) in cells.iter().enumerate() {
                let differs = mark && i > 0 && cells.first() != Some(cell) && cell != "\u{2014}";
                let ink = if differs || !mark {
                    style::text_1()
                } else {
                    style::text_3()
                };
                let g = style::galley_mono(ui, cell, 11.5, ink);
                ui.painter().galley(
                    Pos2::new(right(i) - g.size().x, row.center().y - g.size().y / 2.0),
                    g,
                    ink,
                );
            }
        }
    }
    let r = Rect::from_min_max(Pos2::new(f.x, top), Pos2::new(f.x + f.w, inner.y + 19.0));
    card::fill(ui.painter(), slot, r, Look::Page);
    f.y = r.bottom() + 12.0;
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::analysis::signals::tests::details;
    use serde_json::json;

    pub fn data(peak: f64) -> ReviewData {
        ReviewData::from_json(&json!({
            "summary": {"duration_s": 60, "armed_s": 40},
            "armed": [{"start": 10, "end": 50}],
            "plots": [
                {"title": "Altitude", "series": [
                    {"name": "Altitude (local)", "x": [0, 12.5, 30, 55], "y": [0, 1, peak, 99]}]},
                {"title": "Vibration", "series": [{"name": "Accel IMU 0", "x": [0, 30], "y": [1, 5]}]}],
        }))
    }

    pub fn log<'a>(data: &'a ReviewData, details: &'a Details, slot: usize, shift: f64) -> Log<'a> {
        Log {
            label: "log",
            data,
            details,
            notes: &[],
            shift,
            slot,
        }
    }

    #[test]
    fn logs_meet_at_takeoff_and_can_be_moved() {
        let (a, b) = (data(20.0), data(30.0));
        let d = Details::from_json(&details("PX4", "log"));
        let logs = [log(&a, &d, 0, 0.0), log(&b, &d, 1, 2.0)];
        let drawn = diagrams(&logs, &["altitude".into(), "nothing".into()]);
        assert_eq!(drawn.len(), 1);
        assert_eq!(drawn[0].plot.xlabel, "Time from takeoff (s)");
        assert_eq!(drawn[0].plot.series[0].x[1], 0.0);
        assert_eq!(drawn[0].plot.series[1].x[1], 2.0);
        assert_eq!(logs[1].own(logs[1].shared(33.0)), 33.0);
    }

    #[test]
    fn only_what_means_the_same_is_offered() {
        let (a, b) = (data(20.0), data(30.0));
        let px4 = Details::from_json(&details("PX4", "log"));
        let ardu = Details::from_json(&details("ArduPilot", "log"));
        let keys = |logs: &[Log<'_>]| offered(logs).iter().map(|s| s.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&[log(&a, &px4, 0, 0.0), log(&b, &ardu, 1, 0.0)]), ["altitude"]);
        assert_eq!(keys(&[log(&a, &px4, 0, 0.0), log(&b, &px4, 1, 0.0)]).len(), 3);
        assert_eq!(keys(&[log(&a, &px4, 0, 0.0)]).len(), 3);
        let mixed = [log(&a, &px4, 0, 0.0), log(&b, &ardu, 1, 0.0)];
        assert_eq!(diagrams(&mixed, &["vibration".into()])[0].slots, [0]);
    }

    #[test]
    fn the_numbers_are_of_the_flight_or_of_the_time_shown() {
        let (a, b) = (data(20.0), data(30.0));
        let d = Details::from_json(&details("PX4", "log"));
        let logs = [log(&a, &d, 0, 0.0), log(&b, &d, 1, 0.0)];
        let cell = |rows: &[Row], name: &str| rows.iter().find(|r| r.0 == name).map(|r| r.1.clone());
        let rows = facts(&logs, None);
        // the 99 m after landing are not part of the flight
        assert_eq!(cell(&rows, "Highest altitude").unwrap(), ["20.0 m", "30.0 m"]);
        assert_eq!(cell(&rows, "Duration").unwrap(), ["60 s", "60 s"]);
        assert_eq!(cell(&rows, "Peak current"), None);
        let rows = facts(&logs, Some((-1.0, 1.0)));
        assert_eq!(cell(&rows, "Highest altitude").unwrap(), ["1.0 m", "1.0 m"]);
        assert_eq!(cell(&rows, "Duration"), None);
    }

    #[test]
    fn a_template_draws_what_the_logs_share_around_its_moment() {
        let a = data(20.0);
        let mut d = Details::from_json(&details("PX4", "log"));
        d.moments = [("impact".to_string(), 42.5)].into();
        let main = log(&a, &d, 0, 0.0);
        let offered: Vec<Signal> = offered(&[log(&a, &d, 0, 0.0)]).into_iter().cloned().collect();
        let t = Template {
            name: "Impact".into(),
            signals: ["altitude", "raw:IMU#0/GyrX", "nothing"].map(String::from).into(),
            description: String::new(),
            window: Some(crate::analysis::templates::Window {
                from: -10.0,
                to: 5.0,
                around: "impact".into(),
            }),
        };
        let mut c = Comparing::default();
        c.apply(&main, &offered, &t);
        assert_eq!(c.picked, ["altitude"]);
        assert_eq!(c.view, Some((main.shared(32.5), main.shared(47.5))));
        assert_eq!(c.message, "Only in the Plot view: IMU#0/GyrX. Not in this log: nothing");
    }

    #[test]
    fn a_changed_parameter_needs_both_logs_and_one_autopilot() {
        let a = data(20.0);
        let first = Details::from_json(&details("PX4", "log"));
        let mut second = first.clone();
        second.params = [("A", 1.000_000_1), ("B", 2.5), ("C", 9.0)]
            .map(|(k, v)| (k.to_string(), v))
            .into();
        let rows = changed(&[log(&a, &first, 0, 0.0), log(&a, &second, 1, 0.0)]);
        assert_eq!(rows, [("B".to_string(), vec!["2".to_string(), "2.5".to_string()])]);
        second.stack = "ArduPilot".into();
        let mixed = [log(&a, &first, 0, 0.0), log(&a, &second, 1, 0.0)];
        assert!(changed(&mixed).is_empty() && !params_comparable(&mixed));
    }

    #[test]
    fn messages_of_one_moment_stand_in_one_row() {
        let with = |list: Value| ReviewData::from_json(&json!({"messages": list}));
        let a = with(json!([{"t": 12.6, "level": "info", "text": "Takeoff"},
                            {"t": 20.0, "level": "error", "text": "EKF"}, {"level": "info", "text": "no time"}]));
        let b = with(json!([{"t": 13.2, "level": "warning", "text": "Wind"}]));
        let d = Details::from_json(&details("PX4", "log"));
        // the anchor is 12.5 s, and the second log was moved back by half a second
        let logs = [log(&a, &d, 0, 0.0), log(&b, &d, 1, -0.5)];
        let rows = |view, severity: &str| -> Vec<(Option<i64>, Vec<usize>)> {
            let all = moments(&logs, view, severity);
            all.into_iter()
                .map(|(t, c)| (t, c.iter().map(Vec::len).collect()))
                .collect()
        };
        let all = [(None, vec![1, 0]), (Some(0), vec![1, 1]), (Some(7), vec![1, 0])];
        assert_eq!(rows(None, "all"), all);
        assert_eq!(rows(None, "error"), [(Some(7), vec![1, 0])]);
        assert_eq!(rows(Some((-1.0, 1.0)), "all"), [(Some(0), vec![1, 1])]);
    }

    #[test]
    fn a_parameter_reads_short() {
        assert_eq!(number(3.0), "3");
        assert_eq!(number(0.150_000_005_96), "0.15");
        assert_eq!(number(-1_234.567_8), "-1234.57");
        assert_eq!(number(0.000_123_4), "0.0001234");
        assert_eq!(number(0.0), "0");
    }
}
