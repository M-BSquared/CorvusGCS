//! The operator's notes on a log: the card that lists them and the dialog that
//! writes one. They are kept by the backend under the log's own fingerprint.

use eframe::egui::{self, Pos2, Rect, Vec2};

use super::model;
use super::signals::Note;
use crate::i18n::tr_fmt;
use crate::ui::card::{self, Look};
use crate::ui::field::TextField;
use crate::ui::form::{self, Form};
use crate::ui::kit::{self, Button, Variant};
use crate::ui::modal;
use crate::ui::style::{self, Weight};

/// A note being written.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    /// The note it changes; `None` writes a new one.
    pub id: Option<i64>,
    pub from: f64,
    pub to: f64,
    pub text: String,
}

/// What was pressed in the card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pressed {
    Add,
    Edit(i64),
    Remove(i64),
    Compare(i64),
}

/// The moment or the stretch of a note.
pub fn when(from: f64, to: f64) -> String {
    let precise = |t: f64| format!("{}.{}", model::clock_text(t.floor()), ((t.max(0.0) * 10.0) as i64) % 10);
    if to - from < 0.05 {
        return precise(from);
    }
    tr_fmt("{from} to {to}", &[("from", &precise(from)), ("to", &precise(to))])
}

/// The card of notes. `placing` says the next press in a plot sets one.
pub fn card(ui: &mut egui::Ui, f: &mut Form, notes: &[Note], placing: bool, error: &str) -> Option<Pressed> {
    let mut pressed = None;
    let slot = card::reserve(ui.painter());
    let top = f.y;
    let mut inner = Form::new(f.x + 19.0, top + 19.0, f.w - 38.0);
    let (_, th) = form::head_title(ui, Pos2::new(inner.x, inner.y), "Notes");
    let add = Button::new(if placing { "Cancel" } else { "Add note" }, Variant::Secondary)
        .icon(if placing { "x" } else { "pin" })
        .small();
    let (bw, bh) = (add.width(ui), add.height());
    let at = Pos2::new(inner.x + inner.w - bw, inner.y + (th - bh) / 2.0);
    if add.show(ui, Rect::from_min_size(at, Vec2::new(bw, bh)), "noteadd") {
        pressed = Some(Pressed::Add);
    }
    inner.y += th.max(bh) + 10.0;
    let line = |ui: &egui::Ui, inner: &mut Form, text: &str, color: egui::Color32| {
        let g = kit::wrapped_weight(ui, text, 11.5, Weight::W400, color, inner.w, 1.5);
        let h = g.size().y;
        ui.painter().galley(Pos2::new(inner.x, inner.y), g, color);
        inner.y += h + 8.0;
    };
    if !error.is_empty() {
        line(ui, &mut inner, error, style::critical());
    }
    if placing {
        line(
            ui,
            &mut inner,
            "Press a moment in any time plot, or drag over a stretch.",
            style::text_2(),
        );
    } else if notes.is_empty() {
        line(
            ui,
            &mut inner,
            "Mark a moment in this log and say what happened there. Notes stay on this computer, and the log is not changed.",
            style::text_3(),
        );
    }
    for (i, n) in notes.iter().enumerate() {
        let compare = Button::new("Compare this moment", Variant::Ghost)
            .icon("layers")
            .small();
        let (cw, ch) = (compare.width(ui), compare.height());
        let tools = cw + 8.0 + 28.0 + 4.0 + 28.0;
        let t = style::galley_mono(ui, &when(n.from, n.to), 11.0, style::text_2());
        let tx = inner.x + 26.0;
        let words_x = tx + t.size().x.max(48.0) + 12.0;
        let words_w = (inner.x + inner.w - tools - 12.0 - words_x).max(120.0);
        let g = kit::wrapped_weight(ui, &n.text, 12.0, Weight::W400, style::text_1(), words_w, 1.5);
        let h = g.size().y.max(28.0);
        let mid = inner.y + h / 2.0;
        ui.painter()
            .circle_filled(Pos2::new(inner.x + 8.0, mid), 8.0, style::accent());
        let num = style::galley_mono(ui, &(i + 1).to_string(), 10.0, style::text_inverted());
        ui.painter().galley(
            Pos2::new(inner.x + 8.0, mid) - num.size() / 2.0,
            num,
            style::text_inverted(),
        );
        ui.painter()
            .galley(Pos2::new(tx, mid - t.size().y / 2.0), t, style::text_2());
        ui.painter()
            .galley(Pos2::new(words_x, mid - g.size().y / 2.0), g, style::text_1());
        let mut x = inner.x + inner.w - tools;
        let r = Rect::from_min_size(Pos2::new(x, mid - ch / 2.0), Vec2::new(cw, ch));
        if compare.show(ui, r, ("notecompare", n.id)) {
            pressed = Some(Pressed::Compare(n.id));
        }
        x += cw + 8.0;
        for (icon, title, act) in [
            ("pencil", "Edit note", Pressed::Edit(n.id)),
            ("trash-2", "Delete note", Pressed::Remove(n.id)),
        ] {
            let r = Rect::from_min_size(Pos2::new(x, mid - 14.0), Vec2::splat(28.0));
            if kit::icon_btn(ui, r, icon, title, false, (icon, n.id)) {
                pressed = Some(act);
            }
            x += 32.0;
        }
        inner.y += h + 8.0;
    }
    let r = Rect::from_min_max(Pos2::new(f.x, top), Pos2::new(f.x + f.w, inner.y - 8.0 + 19.0));
    card::fill(ui.painter(), slot, r, Look::Page);
    f.y = r.bottom() + 12.0;
    pressed
}

/// The dialog of a note. `Some(true)` saves it, `Some(false)` drops it.
pub fn dialog(ctx: &egui::Context, draft: &mut Draft) -> Option<bool> {
    let mut done = None;
    let title = if draft.id.is_some() { "Edit note" } else { "New note" };
    let closed = modal::show(ctx, "lognote", modal::Size::Md, title, |ui, x, y, w| {
        let mut f = Form::new(x, y, w);
        form::note(ui, &mut f, &when(draft.from, draft.to));
        f.skip(10.0);
        let r = f.rect(form::control_h());
        let field = TextField::new(&mut draft.text)
            .hint("What happened here?")
            .show(ui, r, "notetext");
        if !ui.memory(|m| m.focused().is_some()) {
            field.request_focus();
        }
        f.y = r.bottom() + 18.0;
        let buttons = vec![
            Button::new("Cancel", Variant::Secondary),
            Button::new("Save", Variant::Primary).enabled(!draft.text.trim().is_empty()),
        ];
        let (hit, bottom) = modal::actions(ui, f.x, f.y, f.w, buttons);
        done = hit.map(|i| i == 1);
        if !draft.text.trim().is_empty() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            done = Some(true);
        }
        bottom
    });
    if closed && done.is_none() {
        done = Some(false);
    }
    done
}

/// The small switch in the head of a time plot that starts a note there.
pub fn plot_button(ui: &mut egui::Ui, right: f32, mid: f32, placing: bool, id: usize) -> bool {
    let r = Rect::from_min_size(Pos2::new(right - 28.0, mid - 14.0), Vec2::splat(28.0));
    kit::icon_btn(ui, r, "pin", "Add note", placing, ("plotnote", id))
}

/// The part of the time axis shown for a note: the stretch with room around
/// it, or ten seconds to either side of a moment.
pub fn surroundings(n: &Note) -> (f64, f64) {
    let room = ((n.to - n.from) * 0.5).max(10.0);
    (n.from - room, n.to + room)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moment_and_a_stretch_read_as_times() {
        assert_eq!(when(64.25, 64.25), "1:04.2");
        assert_eq!(when(5.0, 12.5), "0:05.0 to 0:12.5");
    }

    #[test]
    fn a_note_is_shown_with_room_around_it() {
        let n = |from, to| Note {
            id: 1,
            from,
            to,
            text: String::new(),
        };
        assert_eq!(surroundings(&n(44.0, 44.0)), (34.0, 54.0));
        assert_eq!(surroundings(&n(100.0, 160.0)), (70.0, 190.0));
    }
}
