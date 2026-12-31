//! The printed review: summary, findings, notes, diagrams and, when other logs
//! are open beside it, the comparison, laid out on paper as a PDF. Drawn in the
//! light colours whatever theme is on, and every line of a diagram has a dash
//! of its own, so a black and white print reads as well.

use eframe::egui::{self, Pos2, Rect, Vec2};
use serde_json::Value;

use super::compare::{self, Log};
use super::model;
use super::notes;
use super::pdf::{fit, tint, width, wrap, Dash, Ink, Pdf, Picture, PAPER};
use super::plot::{self, Band, Mark, Plot};
use super::review::ReviewData;
use super::signals::{self, Note};
use crate::i18n::{tr, tr_fmt};
use crate::ui::card::{self, Look};
use crate::ui::form::{self, Form};
use crate::ui::kit::{Button, Variant};
use crate::ui::modal;
use crate::ui::style::{self, Weight};

/// The Corvus mark in its dark drawing, for white paper.
const MARK: &[u8] = include_bytes!("../../assets/CorvusGCS_logo_inverted.png");
/// The height of the band the logos stand in, and the most a company logo
/// takes of it.
const HEAD_H: f64 = 22.0;
const COMPANY: (f64, f64) = (110.0, HEAD_H);
const MARGIN: f64 = 42.0;
/// Room at the foot of a page for its number.
const FOOT: f64 = 28.0;
const INK: Ink = 0x12151a;
const SOFT: Ink = 0x4c555f;
const FAINT: Ink = 0x79828d;
const RULE: Ink = 0xd3d8df;
const HAIR: Ink = 0xe4e8ed;
/// The light theme's colours, in the order `plot::series_color` gives them.
const SERIES: [Ink; 5] = [0x0b6fc0, 0x0f8b50, 0xb07600, 0xd62b26, 0x1b1f26];
/// Points of one line on paper.
const COLUMNS: usize = 700;
/// Four diagrams to a page.
const PLOT_H: f64 = 118.0;
/// The height kept free for the notes at the top of a diagram.
const NOTE_ROW: f64 = 15.0;
/// Changed parameters printed at most.
const PARAMS: usize = 200;
/// Characters of the message written above the report.
const MESSAGE: usize = 4000;

/// What goes on paper.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Parts {
    pub summary: bool,
    pub notes: bool,
    pub plots: bool,
    pub own: bool,
    pub compare: bool,
}

/// The review as it is on the page.
pub struct Content<'a> {
    pub name: &'a str,
    /// What the operator wrote to go above the report; empty prints nothing.
    pub message: &'a str,
    pub data: &'a ReviewData,
    pub notes: &'a [Note],
    /// The Plot view's diagrams and the time they show.
    pub own: (&'a [Plot], Option<(f64, f64)>),
    /// The logs compared, their diagrams and the time they show. Empty without
    /// another log.
    pub logs: Vec<Log<'a>>,
    pub compared: (&'a [compare::Diagram], Option<(f64, f64)>),
    /// The flight paths over each other.
    pub track: Option<&'a compare::Diagram>,
    /// The company logo as the PNG the station keeps, if it has one.
    pub company: Option<&'a [u8]>,
}

/// The dialog's state.
pub struct Export {
    pub parts: Parts,
    pub message: String,
    /// What there is to choose from.
    has: Parts,
}

impl Export {
    pub fn new(notes: bool, own: bool, compare: bool) -> Export {
        let has = Parts {
            summary: true,
            notes,
            plots: true,
            own,
            compare,
        };
        Export {
            parts: has,
            message: String::new(),
            has,
        }
    }

    /// `Some(true)` asks for the file, `Some(false)` closes.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<bool> {
        let mut done = None;
        let closed = modal::show(ctx, "reviewpdf", modal::Size::Md, "Save as PDF", |ui, x, y, w| {
            let mut f = Form::new(x, y, w);
            message_field(ui, &mut f, &mut self.message);
            let (p, has) = (&mut self.parts, self.has);
            let rows: [(&str, &str, &mut bool, bool); 5] = [
                ("Summary and findings", "", &mut p.summary, true),
                (
                    "My notes",
                    "As a list, and marked in every diagram over time.",
                    &mut p.notes,
                    has.notes,
                ),
                ("All diagrams of the review", "", &mut p.plots, true),
                ("My diagrams from Plot", "", &mut p.own, has.own),
                (
                    "Comparison with the other logs",
                    "Diagrams, differences and changed parameters.",
                    &mut p.compare,
                    has.compare,
                ),
            ];
            for (i, (label, hint, on, there)) in rows.into_iter().enumerate() {
                if there {
                    if let Some(v) = form::switch(ui, &mut f, ("pdfpart", i), label, hint, *on) {
                        *on = v;
                    }
                }
            }
            f.skip(18.0);
            let any = p.summary || p.notes || p.plots || p.own || p.compare;
            let buttons = vec![
                Button::new("Cancel", Variant::Secondary),
                Button::new("Save PDF", Variant::Primary).icon("download").enabled(any),
            ];
            let (hit, bottom) = modal::actions(ui, f.x, f.y, f.w, buttons);
            done = hit.map(|i| i == 1);
            bottom
        });
        if closed && done.is_none() {
            done = Some(false);
        }
        done
    }
}

/// The box for the text above the report. Enter is a new line in it, not the
/// dialog's Save.
fn message_field(ui: &mut egui::Ui, f: &mut Form, text: &mut String) {
    form::note(ui, f, "Message above the report");
    f.skip(6.0);
    let r = f.rect(76.0);
    let id = egui::Id::NULL.with("pdfmessage");
    let focused = ui.memory(|m| m.has_focus(id));
    let line = if focused { style::accent() } else { style::border() };
    card::paint(
        ui.painter(),
        r,
        Look::custom(style::input(0.6), line, style::RADIUS_BTN),
    );
    let inner = r.shrink2(Vec2::new(10.0, 8.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
    child.set_clip_rect(inner.intersect(ui.clip_rect()));
    egui::ScrollArea::vertical()
        .id_salt("pdfmessagescroll")
        .auto_shrink([false, false])
        .show(&mut child, |ui| {
            let edit = egui::TextEdit::multiline(text)
                .id(id)
                .frame(egui::Frame::NONE)
                .font(style::font(12.0, Weight::W400))
                .text_color(style::text_1())
                .hint_text(egui::RichText::new(tr("Optional")).color(style::text_3()))
                .char_limit(MESSAGE)
                .desired_width(inner.width())
                .min_size(inner.size());
            ui.add(edit);
        });
    if focused {
        ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
    }
    f.y = r.bottom() + 14.0;
}

/// The name offered for the file of the log `name`.
pub fn file_name(name: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    format!("{stem}_review.pdf")
}

/// Where the next thing goes on the page.
struct Sheet {
    pdf: Pdf,
    x: f64,
    y: f64,
    w: f64,
    bottom: f64,
}

impl Sheet {
    fn new() -> Sheet {
        let (w, h) = PAPER;
        Sheet {
            pdf: Pdf::new(),
            x: MARGIN,
            y: MARGIN,
            w: w - 2.0 * MARGIN,
            bottom: h - MARGIN - FOOT,
        }
    }

    /// Starts a new page when `h` does not fit on this one.
    fn room(&mut self, h: f64) {
        if self.y + h > self.bottom && self.y > MARGIN {
            self.pdf.page();
            self.y = MARGIN;
        }
    }

    /// A section's title, kept with the `next` points under it.
    fn title(&mut self, text: &str, next: f64) {
        self.room(34.0 + next);
        if self.y > MARGIN {
            self.y += 12.0;
        }
        self.pdf.text(self.x, self.y + 11.0, 12.0, true, INK, &tr(text));
        self.pdf.area(self.x, self.y + 17.0, self.w, 0.6, RULE);
        self.y += 27.0;
    }

    fn paragraph(&mut self, inset: f64, size: f64, bold: bool, ink: Ink, text: &str) {
        for line in wrap(text, size, bold, self.w - inset) {
            self.room(size * 1.4);
            self.pdf.text(self.x + inset, self.y + size, size, bold, ink, &line);
            self.y += size * 1.4;
        }
    }

    /// A numbered disc, as the notes have in the diagrams.
    fn number(&mut self, x: f64, y: f64, number: &str, ink: Ink) {
        self.pdf.disc(x, y, 5.6, ink);
        let w = width(number, 7.0, true);
        self.pdf.text(x - w / 2.0, y + 2.5, 7.0, true, 0xffffff, number);
    }
}

/// The head of the first page: Corvus on the left, the company on the right.
fn letterhead(s: &mut Sheet, company: Option<&[u8]>) {
    let mut x = s.x;
    if let Some(mark) = Picture::png(MARK) {
        let (w, h) = mark.fitted(HEAD_H * 1.3, HEAD_H);
        s.pdf.picture(x, s.y + (HEAD_H - h) / 2.0, w, h, mark);
        x += w + 7.0;
    }
    s.pdf.text(x, s.y + 11.0, 10.0, true, INK, "CORVUS GCS");
    s.pdf.text(x, s.y + 20.0, 6.5, false, FAINT, "Ground Control Station");
    if let Some(logo) = company.and_then(Picture::png) {
        let (w, h) = logo.fitted(COMPANY.0, COMPANY.1);
        s.pdf.picture(s.x + s.w - w, s.y + (HEAD_H - h) / 2.0, w, h, logo);
    }
    s.y += HEAD_H + 7.0;
    s.pdf.area(s.x, s.y, s.w, 0.8, INK);
    s.y += 18.0;
}

/// Lays the review out and returns the file.
pub fn build(content: &Content<'_>, parts: &Parts, version: &str) -> Vec<u8> {
    let mut s = Sheet::new();
    letterhead(&mut s, content.company);
    let heading = tr("Flight Review");
    s.pdf.text(s.x, s.y + 15.0, 16.0, true, INK, &heading);
    s.y += 22.0;
    let name = fit(content.name, 11.0, false, s.w);
    s.pdf.text(s.x, s.y + 9.0, 11.0, false, SOFT, &name);
    s.y += 22.0;
    let message = content.message.trim();
    if !message.is_empty() {
        s.paragraph(0.0, 10.0, false, INK, message);
        s.y += 12.0;
    }
    if parts.summary {
        summary(&mut s, content.data);
        findings(&mut s, content.data);
    }
    let marks = if parts.notes {
        signals::marks(content.notes)
    } else {
        Vec::new()
    };
    if parts.notes && !content.notes.is_empty() {
        s.title("Notes", 20.0);
        for (i, n) in content.notes.iter().enumerate() {
            note_row(&mut s, &(i + 1).to_string(), INK, &notes::when(n.from, n.to), &n.text);
        }
    }
    if parts.own {
        for (i, p) in content.own.0.iter().enumerate() {
            if i == 0 {
                s.title("My diagrams", height(p) + 62.0);
            }
            diagram(&mut s, p, &content.data.bands, &marks, content.own.1, &[]);
        }
    }
    if parts.compare && content.logs.len() > 1 {
        comparison(&mut s, content, parts.notes);
    }
    if parts.plots {
        for group in &content.data.groups {
            let plots: Vec<&Plot> = content.data.plots.iter().filter(|p| p.group == *group).collect();
            if plots.iter().all(|p| p.extent().is_none()) {
                continue;
            }
            let first = plots.iter().find(|p| p.extent().is_some());
            s.title(group, first.map_or(0.0, |p| height(p)) + 62.0);
            for p in plots {
                let own = if p.is_time() { marks.as_slice() } else { &[] };
                diagram(&mut s, p, &content.data.bands, own, None, &[]);
            }
        }
    }
    let stamp = format!("Corvus GCS {version}").trim_end().to_string();
    let count = s.pdf.pages();
    for page in 0..count {
        s.pdf.select(page);
        let y = s.bottom + FOOT;
        let left = fit(&format!("{stamp}  \u{b7}  {}", content.name), 8.0, false, s.w - 90.0);
        s.pdf.text(s.x, y, 8.0, false, FAINT, &left);
        let (n, of) = ((page + 1).to_string(), count.to_string());
        let right = tr_fmt("Page {n} of {count}", &[("n", &n), ("count", &of)]);
        s.pdf
            .text(s.x + s.w - width(&right, 8.0, false), y, 8.0, false, FAINT, &right);
    }
    let title = format!("{heading}: {}", content.name);
    s.pdf.finish(&title, &stamp)
}

fn summary(s: &mut Sheet, data: &ReviewData) {
    let facts = model::facts(&data.summary);
    let col = s.w / facts.len().max(1) as f64;
    s.room(34.0);
    for (i, (name, value)) in facts.iter().enumerate() {
        let x = s.x + col * i as f64;
        s.pdf
            .text(x, s.y + 7.0, 7.5, true, FAINT, &fit(&tr(name), 7.5, true, col - 6.0));
        s.pdf.text(
            x,
            s.y + 19.0,
            10.0,
            false,
            INK,
            &fit(&tr(value), 10.0, false, col - 6.0),
        );
    }
    s.y += 30.0;
    let (Some(first), Some(last)) = (data.bands.first(), data.bands.last()) else {
        return;
    };
    let (start, span) = (first.start, (last.end - first.start).max(0.001));
    let at = |t: f64| s.x + (t - start) / span * s.w;
    let bars: Vec<(f64, f64, &Band)> = data.bands.iter().map(|b| (at(b.start), at(b.end), b)).collect();
    s.room(50.0);
    for (a, b, band) in bars {
        s.pdf.area(a, s.y, (b - a).max(0.6), 14.0, tint(band.color, 0.6));
        let label = tr(&band.label);
        if width(&label, 7.5, true) + 8.0 < b - a {
            let x = (a + b - width(&label, 7.5, true)) / 2.0;
            s.pdf.text(x, s.y + 9.8, 7.5, true, INK, &label);
        }
    }
    s.y += 24.0;
    for i in 0..=4 {
        let text = model::clock_text(start + span * f64::from(i) / 4.0);
        let x = s.x + (s.w - width(&text, 7.5, false)) * f64::from(i) / 4.0;
        s.pdf.text(x, s.y, 7.5, false, FAINT, &text);
    }
    s.y += 12.0;
    // the short modes have no room for their name in the strip
    let totals: Vec<String> = model::mode_totals(&data.modes)
        .iter()
        .map(|(m, t)| format!("{} {t:.0} s", tr(m)))
        .collect();
    s.paragraph(0.0, 8.5, false, SOFT, &totals.join("   \u{b7}   "));
}

fn findings(s: &mut Sheet, data: &ReviewData) {
    s.title("Findings", 30.0);
    let (shown, rest) = data.ranked();
    let mut refers = false;
    for (_, finding) in shown.iter().chain(&rest) {
        let text = |k: &str| finding.get(k).and_then(Value::as_str).unwrap_or("");
        let ink = match text("level") {
            "critical" => 0xd62b26,
            "warning" => 0xb07600,
            "ok" => 0x0f8b50,
            _ => FAINT,
        };
        let mut head = tr(text("text")).into_owned();
        if let Some(t) = finding.get("t").and_then(Value::as_f64) {
            head = format!("{head}  ({})", model::clock_text(t));
        }
        let lines = wrap(&head, 10.0, true, s.w - 14.0).len() as f64;
        s.room(lines * 14.0 + 16.0);
        s.pdf.disc(s.x + 4.0, s.y + 6.6, 3.0, ink);
        s.paragraph(14.0, 10.0, true, INK, &head);
        if !text("detail").is_empty() {
            s.paragraph(14.0, 8.5, false, SOFT, &tr(text("detail")));
            refers |= ["messages below", "of this page"]
                .iter()
                .any(|w| text("detail").contains(w));
        }
        s.y += 5.0;
    }
    if refers {
        // the page has the messages under the findings, the paper does not
        let note = tr("The messages mentioned here are listed in the Flight Review of Corvus GCS, not in this report.");
        s.paragraph(14.0, 8.5, false, FAINT, &note);
    }
}

fn note_row(s: &mut Sheet, number: &str, ink: Ink, when: &str, text: &str) {
    let inset = 22.0 + width(when, 9.0, false).max(46.0) + 10.0;
    s.room(16.0);
    s.number(s.x + 6.0, s.y + 6.0, number, ink);
    s.pdf.text(s.x + 22.0, s.y + 9.0, 9.0, false, SOFT, when);
    s.paragraph(inset, 9.5, false, INK, text);
    s.y += 4.0;
}

fn comparison(s: &mut Sheet, content: &Content<'_>, with_notes: bool) {
    let logs = &content.logs;
    s.title("Comparison", 60.0);
    for log in logs {
        s.room(26.0);
        let ink = SERIES[log.slot % SERIES.len()];
        s.pdf.line(
            &[(s.x, s.y + 6.0), (s.x + 26.0, s.y + 6.0)],
            1.6,
            ink,
            Dash::of(log.slot),
        );
        let name = fit(log.label, 10.0, true, s.w - 36.0);
        s.pdf.text(s.x + 34.0, s.y + 9.0, 10.0, true, INK, &name);
        let mut note = compare::anchor_text(log);
        if log.shift != 0.0 {
            let by = format!("{:+.1}", log.shift);
            note = format!("{note}  \u{b7}  {}", tr_fmt("moved by {t} s", &[("t", &by)]));
        }
        s.pdf.text(s.x + 34.0, s.y + 20.0, 8.5, false, SOFT, &note);
        s.y += 27.0;
    }
    s.y += 6.0;
    let marks = if with_notes { compare::marks(logs) } else { Vec::new() };
    for d in content.compared.0 {
        diagram(s, &d.plot, &[], &marks, content.compared.1, &d.slots);
    }
    if let Some(d) = content.track {
        diagram(s, &d.plot, &[], &[], None, &d.slots);
    }
    if with_notes {
        for log in &logs[1..] {
            for (i, n) in log.notes.iter().enumerate() {
                let text = format!("{}: {}", log.label, n.text);
                let ink = SERIES[log.slot % SERIES.len()];
                note_row(s, &(i + 1).to_string(), ink, &notes::when(n.from, n.to), &text);
            }
        }
    }
    let note = match content.compared.1 {
        Some((a, b)) => tr_fmt(
            "Over the time shown, {from} to {to} s.",
            &[("from", &format!("{a:.1}")), ("to", &format!("{b:.1}"))],
        ),
        None => tr("Over the time each vehicle was armed.").into_owned(),
    };
    table(s, "Differences", &note, logs, &compare::facts(logs, content.compared.1));
    let rows = compare::changed(logs);
    if !rows.is_empty() {
        let note = if rows.len() > PARAMS {
            let (n, all) = (PARAMS.to_string(), rows.len().to_string());
            tr_fmt("Showing {n} of {all} parameters.", &[("n", &n), ("all", &all)])
        } else {
            String::new()
        };
        table(s, "Changed parameters", &note, logs, &rows[..rows.len().min(PARAMS)]);
    }
}

fn table(s: &mut Sheet, title: &str, note: &str, logs: &[Log<'_>], rows: &[compare::Row]) {
    s.title(title, 60.0);
    if !note.is_empty() {
        s.paragraph(0.0, 8.5, false, SOFT, note);
        s.y += 4.0;
    }
    let name_w = s.w * 0.34;
    let col = (s.w - name_w) / logs.len() as f64;
    let head = |s: &mut Sheet| {
        for (i, log) in logs.iter().enumerate() {
            let label = fit(log.label, 8.0, true, col - 14.0);
            let x = s.x + name_w + col * (i as f64 + 1.0) - width(&label, 8.0, true);
            s.pdf.disc(x - 6.0, s.y + 5.2, 2.4, SERIES[log.slot % SERIES.len()]);
            s.pdf.text(x, s.y + 8.0, 8.0, true, SOFT, &label);
        }
        s.y += 13.0;
    };
    head(s);
    for (name, cells) in rows {
        if s.y + 15.0 > s.bottom {
            s.room(f64::INFINITY);
            head(s);
        }
        s.pdf.area(s.x, s.y, s.w, 0.5, HAIR);
        let name = fit(&tr(name), 9.0, false, name_w - 6.0);
        s.pdf.text(s.x, s.y + 10.5, 9.0, false, INK, &name);
        for (i, cell) in cells.iter().enumerate() {
            let cell = fit(cell, 9.0, false, col - 6.0);
            let x = s.x + name_w + col * (i as f64 + 1.0) - width(&cell, 9.0, false);
            s.pdf.text(x, s.y + 10.5, 9.0, false, INK, &cell);
        }
        s.y += 15.0;
    }
    s.y += 6.0;
}

/// The height of a diagram's axes. A track is drawn to scale and needs more.
fn height(p: &Plot) -> f64 {
    if p.equal {
        300.0
    } else {
        PLOT_H
    }
}

/// One diagram: title, legend, the axes and its lines. `slots` are the colours
/// of the lines when they are not in the usual order.
fn diagram(s: &mut Sheet, p: &Plot, bands: &[Band], marks: &[Mark], view: Option<(f64, f64)>, slots: &[usize]) {
    let Some((x0, x1, y0, y1)) = p.extent() else {
        return;
    };
    let height = height(p);
    let slot = |i: usize| slots.get(i).copied().unwrap_or(i);
    let ink = |i: usize| SERIES[slot(i) % SERIES.len()];
    // the legend may need more than one row
    let mut legend: Vec<(usize, f64, usize, String)> = Vec::new();
    let (mut lx, mut row) = (0.0, 0);
    for (i, line) in p.series.iter().enumerate() {
        let name = fit(&tr(&line.name), 8.0, false, s.w - 40.0);
        let w = 24.0 + width(&name, 8.0, false) + 14.0;
        if lx > 0.0 && lx + w > s.w {
            lx = 0.0;
            row += 1;
        }
        legend.push((i, lx, row, name));
        lx += w;
    }
    let legend_h = (row + 1) as f64 * 11.0;
    s.room(16.0 + legend_h + height + 34.0);
    let unit = if p.ylabel.is_empty() { &p.unit } else { &p.ylabel };
    let title = fit(&tr(&p.title), 10.0, true, s.w - 110.0);
    s.pdf.text(s.x, s.y + 9.0, 10.0, true, INK, &title);
    let unit = tr(unit).into_owned();
    s.pdf.text(
        s.x + s.w - width(&unit, 8.0, false),
        s.y + 9.0,
        8.0,
        false,
        FAINT,
        &unit,
    );
    s.y += 14.0;
    for (i, x, row, name) in legend {
        let y = s.y + row as f64 * 11.0 + 5.0;
        if p.series[i].markers {
            s.pdf.disc(s.x + x + 9.0, y, 1.8, ink(i));
        } else {
            s.pdf
                .line(&[(s.x + x, y), (s.x + x + 19.0, y)], 1.4, ink(i), Dash::of(slot(i)));
        }
        s.pdf.text(s.x + x + 24.0, y + 2.8, 8.0, false, SOFT, &name);
    }
    s.y += legend_h + 4.0;
    let (left, top, w, h) = (s.x + 38.0, s.y, s.w - 38.0, height);
    let mut xr = view.unwrap_or_else(|| plot::axis_range(x0, x1, false));
    let mut yr = plot::axis_range(y0, y1, true);
    if view.is_some() {
        let seen = p.series.iter().flat_map(|l| l.x.iter().zip(&l.y));
        let seen = seen.filter(|(x, y)| **x >= xr.0 && **x <= xr.1 && y.is_finite());
        let (lo, hi) = seen.fold((f64::MAX, f64::MIN), |a, (_, y)| (a.0.min(*y), a.1.max(*y)));
        if lo <= hi {
            yr = plot::axis_range(lo, hi, true);
        }
    }
    if p.equal {
        (xr, yr) = plot::equalize(plot::axis_range(x0, x1, true), yr, w as f32, h as f32);
    }
    if marks.iter().any(|m| m.to >= xr.0 && m.from <= xr.1) {
        // the notes stand above the lines, not on them
        yr.1 += (yr.1 - yr.0) * NOTE_ROW / (h - NOTE_ROW);
    }
    let px = |x: f64| left + (x - xr.0) / (xr.1 - xr.0) * w;
    let py = |y: f64| top + h - (y - yr.0) / (yr.1 - yr.0) * h;
    s.pdf.clip(left, top, w, h);
    if p.is_time() {
        for b in bands {
            let (a, e) = (px(b.start).max(left), px(b.end).min(left + w));
            if e > a {
                s.pdf.area(a, top, e - a, h, tint(b.color, 0.13));
            }
        }
    }
    for m in marks.iter().filter(|m| m.to > m.from) {
        let (a, e) = (px(m.from).max(left), px(m.to).min(left + w));
        if e > a {
            s.pdf.area(a, top, e - a, h, 0xe2e6ec);
        }
    }
    s.pdf.unclip();
    let (xt, xstep) = plot::nice_ticks(xr.0, xr.1, 8);
    let (yt, ystep) = y_ticks(yr, if p.equal { 7 } else { 4 });
    for t in xt {
        s.pdf.area(px(t), top, 0.4, h, RULE);
        let label = plot::tick_label(t, xstep);
        let x = px(t) - width(&label, 7.5, false) / 2.0;
        s.pdf.text(x, top + h + 9.5, 7.5, false, FAINT, &label);
    }
    for t in yt {
        s.pdf.area(left, py(t), w, 0.4, RULE);
        let label = plot::tick_label(t, ystep);
        let x = left - 5.0 - width(&label, 7.5, false);
        s.pdf.text(x, py(t) + 2.6, 7.5, false, FAINT, &label);
    }
    s.pdf.frame(left, top, w, h, RULE);
    s.pdf.clip(left, top, w, h);
    if let Some(t) = p.threshold {
        s.pdf
            .line(&[(left, py(t)), (left + w, py(t))], 0.8, 0xd62b26, Dash::Dotted);
    }
    for (i, line) in p.series.iter().enumerate() {
        let n = line.x.len().min(line.y.len());
        let part = if p.is_time() || view.is_some() {
            plot::within(&line.x[..n], xr)
        } else {
            0..n
        };
        let mut points = plot::reduce(&line.x[part.clone()], &line.y[part], COLUMNS);
        if line.step {
            points = plot::stepped(&points);
        }
        let points: Vec<(f64, f64)> = points.into_iter().map(|(x, y)| (px(x), py(y))).collect();
        if line.markers {
            for (x, y) in points.iter().filter(|p| p.0.is_finite() && p.1.is_finite()) {
                s.pdf.disc(*x, *y, 1.3, ink(i));
            }
        } else {
            s.pdf.line(&points, 0.9, ink(i), Dash::of(slot(i)));
        }
    }
    if p.is_time() {
        for b in bands {
            let (a, e) = (px(b.start).max(left), px(b.end).min(left + w));
            let label = tr(&b.label);
            let wide = width(&label, 6.5, false);
            if wide + 6.0 < e - a {
                // on its own ground, or a grid line strikes it through
                let ground = tint(b.color, 0.13);
                s.pdf.area(a + 2.0, top + h - 10.0, wide + 2.0, 8.0, ground);
                s.pdf.text(a + 3.0, top + h - 4.0, 6.5, false, SOFT, &label);
            }
        }
    }
    for m in marks {
        let x = px(m.from);
        s.pdf.line(&[(x, top), (x, top + h)], 0.8, INK, Dash::Dashed);
    }
    s.pdf.unclip();
    let mut seen: Vec<(f64, &Mark)> = marks
        .iter()
        .filter(|m| m.to >= xr.0 && m.from <= xr.1)
        .map(|m| (px(m.from).clamp(left + 6.0, left + w - 6.0), m))
        .collect();
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut y = top + 7.0;
    for (i, (x, m)) in seen.iter().enumerate() {
        // two close together stand one under the other
        let close = i > 0 && x - seen[i - 1].0 < 13.0;
        y = if close && y + 20.0 < top + h {
            y + 12.5
        } else {
            top + 7.0
        };
        // a compared log's note has the colour of its log
        let own = m
            .color
            .and_then(|c| (0..SERIES.len()).find(|i| plot::series_color(*i) == c));
        s.number(*x, y, &m.number, own.map_or(INK, |i| SERIES[i]));
        let next = seen[i + 1..].iter().map(|n| n.0).find(|n| n - x >= 13.0);
        let free = next.map_or(left + w, |n| n - 6.0) - x - 12.0;
        if free > 30.0 {
            let text = fit(&m.text, 6.5, false, free.min(190.0));
            s.pdf.text(x + 8.0, y + 2.4, 6.5, false, INK, &text);
        }
    }
    let axis = if p.xlabel.is_empty() { "Time (s)" } else { &p.xlabel };
    let axis = tr(axis);
    let x = left + (w - width(&axis, 8.0, false)) / 2.0;
    s.pdf.text(x, top + h + 20.0, 8.0, false, SOFT, &axis);
    s.y = top + h + 32.0;
}

/// The numbers of the upright axis. One alone gives no scale, so the steps get
/// finer until there are two.
fn y_ticks(range: (f64, f64), target: usize) -> (Vec<f64>, f64) {
    let found = plot::nice_ticks(range.0, range.1, target);
    if found.0.len() > 1 {
        return found;
    }
    plot::nice_ticks(range.0, range.1, target * 2)
}

/// The button at the right of the review's tabs. Returns whether it was
/// pressed.
pub fn button(ui: &mut egui::Ui, right: f32, mid: f32) -> bool {
    let b = Button::new("Save as PDF", Variant::Secondary).icon("download").small();
    let (w, h) = (b.width(ui), b.height());
    let r = Rect::from_min_size(Pos2::new(right - w, mid - h / 2.0), Vec2::new(w, h));
    b.show(ui, r, "reviewpdf")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::compare::tests::{data, log};
    use crate::analysis::signals::tests::details;
    use crate::analysis::signals::Details;

    fn pages(file: &[u8]) -> usize {
        String::from_utf8_lossy(file).matches("/Type /Page ").count()
    }

    #[test]
    fn the_parts_asked_for_are_on_paper() {
        let (a, b) = (data(20.0), data(30.0));
        let d = Details::from_json(&details("PX4", "log"));
        let logs = vec![log(&a, &d, 0, 0.0), log(&b, &d, 1, 1.5)];
        let compared = compare::diagrams(&logs, &["altitude".into(), "vibration".into()]);
        let notes = [Note {
            id: 1,
            from: 12.0,
            to: 15.0,
            text: "Lots of words. ".repeat(400),
        }];
        let content = Content {
            name: "a.ulg",
            message: "",
            data: &a,
            notes: &notes,
            own: (&a.plots, Some((10.0, 20.0))),
            logs,
            compared: (&compared, None),
            track: compared.first(),
            company: Some(MARK),
        };
        let all = Export::new(true, true, true).parts;
        let none = Parts {
            summary: false,
            notes: false,
            plots: false,
            own: false,
            compare: false,
        };
        let full = build(&content, &all, "1");
        assert!(full.starts_with(b"%PDF-") && full.ends_with(b"%%EOF\n"));
        // a long text runs over the page, it is not cut
        assert!(pages(&full) >= 4, "{}", pages(&full));
        assert_eq!(pages(&build(&content, &none, "1")), 1);
        assert!(pages(&build(&content, &Parts { compare: true, ..none }, "1")) >= 1);
    }

    #[test]
    fn an_upright_axis_has_more_than_one_number() {
        for range in [
            (-11.0, 11.0),
            (-33.0, 33.0),
            (-1.1, 1.1),
            (0.0, 7.0),
            (4.9, 5.1),
            (-47.0, 47.0),
        ] {
            assert!(y_ticks(range, 4).0.len() > 1, "{range:?}");
        }
    }

    #[test]
    fn a_message_goes_above_the_report() {
        let empty = ReviewData::from_json(&Value::Null);
        let long = "Flown in gusty wind. ".repeat(600);
        let print = |message: &str| {
            let content = Content {
                name: "a.ulg",
                message,
                data: &empty,
                notes: &[],
                own: (&[], None),
                logs: Vec::new(),
                compared: (&[], None),
                track: None,
                company: None,
            };
            build(&content, &Export::new(false, false, false).parts, "1")
        };
        assert!(Export::new(false, false, false).message.is_empty());
        assert_eq!(print(""), print(" \n "));
        assert!(pages(&print(&long)) > pages(&print("")));
    }

    #[test]
    fn a_log_without_anything_still_prints() {
        let empty = ReviewData::from_json(&Value::Null);
        let content = Content {
            name: "",
            message: "",
            data: &empty,
            notes: &[],
            own: (&[], None),
            logs: Vec::new(),
            compared: (&[], None),
            track: None,
            company: Some(b"not a picture"),
        };
        assert_eq!(pages(&build(&content, &Export::new(true, true, true).parts, "1")), 1);
    }

    #[test]
    fn the_file_is_named_after_the_log() {
        assert_eq!(file_name("00000012.BIN"), "00000012_review.pdf");
        assert_eq!(file_name("log.old.ulg"), "log.old_review.pdf");
    }
}
