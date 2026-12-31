//! `.modal` (components.css): a centred card on a scrim, a title row with a
//! close button, a body and a row of actions at the right.

use egui::emath::GuiRounding as _;
use egui::{self, Pos2, Rect, Vec2};

use crate::ui::card;
use crate::ui::kit;
use crate::ui::style::{self, Weight};

/// `data-size`: the card's widest width.
#[derive(Clone, Copy)]
pub enum Size {
    Sm,
    Md,
    /// Room for four buttons in a row, in every language.
    Row,
    Lg,
}

impl Size {
    fn width(self) -> f32 {
        match self {
            Size::Sm => 360.0,
            Size::Md => 420.0,
            Size::Row => 360.0,
            Size::Lg => 560.0,
        }
    }
}

/// Draws the dialog `id` and returns true when it asked to close (the close
/// button, the scrim, Escape, X where no button says no). `body` draws into the
/// column `x .. x + w` from `y` and returns the bottom.
pub fn show(
    ctx: &egui::Context,
    id: &str,
    size: Size,
    title: &str,
    body: impl FnOnce(&mut egui::Ui, f32, f32, f32) -> f32,
) -> bool {
    show_toned(ctx, id, size, title, false, body)
}

/// `show` with the critical cue on the title (`.modal:has(.motor-calib-warning)
/// .modal-title`): a 3 px red border to its left and 10 px of padding, for the
/// dialog that carries a danger warning.
pub fn show_toned(
    ctx: &egui::Context,
    id: &str,
    size: Size,
    title: &str,
    danger: bool,
    body: impl FnOnce(&mut egui::Ui, f32, f32, f32) -> f32,
) -> bool {
    let screen = ctx.content_rect();
    let w = size.width().min(screen.width() - 32.0);
    let hkey = egui::Id::NULL.with(("modal-h", id));
    let last_h = ctx.data(|d| d.get_temp::<f32>(hkey)).unwrap_or(200.0);
    let top = ((screen.height() - last_h) / 2.0).max(16.0);
    let panel = Rect::from_min_size(Pos2::new(screen.center().x - w / 2.0, top), Vec2::new(w, last_h));
    let key = egui::Id::NULL.with(("modal", id));
    register(ctx, key, true);
    let mut close = false;
    let mut height = last_h;
    let rise = kit::enter(ctx, ("modal", id), 0.18);
    egui::Area::new(key)
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            kit::enter_layer(ui.ctx(), ui.layer_id(), rise);
            ui.set_opacity(rise);
            ui.set_clip_rect(screen);
            let scrim = ui.allocate_rect(screen, egui::Sense::click());
            backdrop(ui, id, screen);
            let head = Head {
                id,
                title,
                danger,
                closable: true,
            };
            let max_h = (screen.height() - 32.0).max(120.0);
            set_current(ui.ctx(), Some((key, true)));
            let (x_pressed, rect) = sheet(ui, &head, panel, max_h, body);
            set_current(ui.ctx(), None);
            close |= x_pressed;
            height = rect.height();
            if scrim.clicked() && !rect.contains(scrim.interact_pointer_pos().unwrap_or(Pos2::ZERO)) {
                close = true;
            }
        });
    ctx.data_mut(|d| d.insert_temp(hkey, height));
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        close = true;
    }
    // a lone "Close" or "Done" has no button for no: X closes, as Escape does
    if answer_key(ctx, key, egui::Key::X) {
        close = true;
    }
    close
}

/// How a question is put to the operator.
#[derive(Clone, Copy)]
pub struct Ask {
    /// A flight request: in the middle of the screen unless Settings say not.
    pub important: bool,
    /// Has a close button in the corner card.
    pub closable: bool,
}

impl Ask {
    /// A question that goes to the corner.
    pub const CORNER: Ask = Ask {
        important: false,
        closable: true,
    };
    /// One that stops the operator, while Settings ask for that.
    pub const IMPORTANT: Ask = Ask {
        important: true,
        closable: true,
    };
}

const CARD_GAP: f32 = 8.0;

/// A yes or no question: a card in the top right corner that leaves the rest
/// of the window usable, or for an important one the dialog of `show`. Returns
/// true when it was dismissed. A card asked about one vehicle is dismissed
/// when another one becomes the active one.
pub fn ask(
    ctx: &egui::Context,
    id: &str,
    size: Size,
    title: &str,
    how: Ask,
    body: impl FnOnce(&mut egui::Ui, f32, f32, f32) -> f32,
) -> bool {
    if how.important && important_centred(ctx) {
        return show(ctx, id, size, title, body);
    }
    let key = egui::Id::NULL.with(("modal", id));
    let slot = corner_id(ctx);
    let corner = corner(ctx);
    let (now_on, about_id) = (vehicle_id(), egui::Id::NULL.with(("ask-vehicle", id)));
    let vehicle: String = ctx.data(|d| d.get_temp(now_on)).unwrap_or_default();
    let about = ctx.data(|d| d.get_temp::<String>(about_id)).filter(|v| !v.is_empty());
    if how.closable && !vehicle.is_empty() && about.as_ref().is_some_and(|v| *v != vehicle) {
        ctx.data_mut(|d| d.remove::<String>(about_id));
        return true;
    }
    if about.is_none() {
        ctx.data_mut(|d| d.insert_temp(about_id, vehicle));
    }
    let screen = ctx.content_rect();
    let w = size.width().min(screen.width() - 24.0);
    let hkey = egui::Id::NULL.with(("ask-h", id));
    let last_h = ctx.data(|d| d.get_temp::<f32>(hkey)).unwrap_or(160.0);
    let top = corner.next.max(screen.top() + 10.0);
    let panel = Rect::from_min_size(Pos2::new(screen.right() - 12.0 - w, top), Vec2::new(w, last_h));
    register(ctx, key, false);
    let mut close = false;
    let mut answered = false;
    let mut height = last_h;
    let rise = kit::enter(ctx, ("ask", id), 0.18);
    egui::Area::new(key)
        .order(egui::Order::Tooltip)
        .fixed_pos(panel.min)
        .show(ctx, |ui| {
            kit::enter_layer(ui.ctx(), ui.layer_id(), rise);
            ui.set_opacity(rise);
            let head = Head {
                id,
                title,
                danger: false,
                closable: how.closable,
            };
            let max_h = (screen.bottom() - top - 12.0).max(160.0);
            set_current(ui.ctx(), Some((key, false)));
            set_answered(ui.ctx(), false);
            // Keeps the pointer off what lies under the card. Registered first:
            // a later widget lies on top, and this one would swallow every click.
            let back = Rect::from_min_size(panel.min, Vec2::new(panel.width(), last_h.min(max_h)));
            ui.interact(back.round_ui(), key.with("back"), egui::Sense::click_and_drag());
            let (x_pressed, rect) = sheet(ui, &head, panel, max_h, body);
            set_current(ui.ctx(), None);
            answered = was_answered(ui.ctx());
            close |= x_pressed;
            height = rect.height();
            ui.expand_to_include_rect(rect.round_ui());
        });
    ctx.data_mut(|d| {
        d.insert_temp(hkey, height);
        d.insert_temp(
            slot,
            Corner {
                next: top + height + CARD_GAP,
                ..corner
            },
        );
    });
    if how.closable && answer_key(ctx, key, egui::Key::X) {
        close = true;
    }
    // the next question under this id is asked about the vehicle of then
    if close || answered {
        ctx.data_mut(|d| d.remove::<String>(about_id));
    }
    close
}

struct Head<'a> {
    id: &'a str,
    title: &'a str,
    danger: bool,
    closable: bool,
}

/// The sheet itself: title row, the body (scrolled when taller than `max_h`)
/// and the glass behind. Returns whether the close button was pressed and
/// where the sheet ended up.
fn sheet(
    ui: &mut egui::Ui,
    head: &Head<'_>,
    panel: Rect,
    max_h: f32,
    body: impl FnOnce(&mut egui::Ui, f32, f32, f32) -> f32,
) -> (bool, Rect) {
    let id = head.id;
    let w = panel.width();
    let mut close = false;
    let bg = ui.painter().add(egui::Shape::Noop);
    let (ix, iw) = (panel.left() + 20.0, w - 40.0);
    let mut cy = panel.top() + 20.0;
    let tg = style::galley(ui, head.title, 15.0, Weight::W700, style::text_1(), 0.3);
    let tx = if head.danger { ix + 3.0 + 10.0 } else { ix };
    if head.danger {
        ui.painter().rect_filled(
            Rect::from_min_size(Pos2::new(ix, cy), Vec2::new(3.0, tg.size().y)),
            0,
            style::critical(),
        );
    }
    ui.painter().galley(Pos2::new(tx, cy), tg.clone(), style::text_1());
    let xr = Rect::from_min_size(
        Pos2::new(ix + iw - 28.0, cy + tg.size().y / 2.0 - 14.0),
        Vec2::splat(28.0),
    );
    if head.closable && kit::icon_btn(ui, xr, "x", "Close", false, ("modalclose", id)) {
        close = true;
    }
    cy += tg.size().y.max(28.0) + 16.0 - (28.0 - tg.size().y).max(0.0) / 2.0;
    let body_top = cy;
    let view_h = (max_h - (body_top - panel.top()) - 20.0).max(60.0);
    let okey = egui::Id::NULL.with(("modal-scroll", id));
    let mut offset = ui.ctx().data(|d| d.get_temp::<f32>(okey)).unwrap_or(0.0);
    let outer = ui.clip_rect();
    ui.set_clip_rect(Rect::from_min_max(
        Pos2::new(panel.left(), body_top),
        Pos2::new(panel.right(), body_top + view_h),
    ));
    style::set_in_modal(true);
    let bottom = body(ui, ix, body_top - offset, iw);
    style::set_in_modal(false);
    ui.set_clip_rect(outer);
    let content_h = bottom - (body_top - offset);
    let overflow = (content_h - view_h).max(0.0);
    if overflow > 0.0 {
        let over = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| panel.contains(p));
        if over {
            offset -= ui.input(|i| i.smooth_scroll_delta.y);
        }
        offset = offset.clamp(0.0, overflow);
        cy = body_top + view_h;
    } else {
        offset = 0.0;
        cy = body_top + content_h;
    }
    ui.ctx().data_mut(|d| d.insert_temp(okey, offset));
    let rect = Rect::from_min_max(panel.min, Pos2::new(panel.right(), cy + 20.0));
    ui.painter().set(
        bg,
        card::window(("modal", id), rect, style::modal_fill(), style::tint(0.06)),
    );
    (close, rect)
}

/// Where the next corner card goes, and whose vehicle the window shows.
#[derive(Clone, Default)]
struct Corner {
    pass: u64,
    next: f32,
}

fn corner_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::NULL.with(("ask-corner", ctx.viewport_id()))
}

/// Called at the start of a frame, before anything asks: the first card goes
/// at `top`. `vehicle` is the active one.
pub fn begin_corner(ctx: &egui::Context, top: f32, vehicle: &str) {
    let corner = Corner {
        pass: ctx.cumulative_pass_nr(),
        next: top,
    };
    let (slot, about, vehicle) = (corner_id(ctx), vehicle_id(), vehicle.to_string());
    ctx.data_mut(|d| {
        d.insert_temp(slot, corner);
        d.insert_temp(about, vehicle);
    });
}

fn vehicle_id() -> egui::Id {
    egui::Id::NULL.with("ask-vehicle-now")
}

/// The corner of this pass; a window nothing began starts at its top.
fn corner(ctx: &egui::Context) -> Corner {
    let (slot, pass) = (corner_id(ctx), ctx.cumulative_pass_nr());
    let kept: Option<Corner> = ctx.data(|d| d.get_temp(slot));
    kept.filter(|c| c.pass == pass).unwrap_or(Corner { pass, next: 0.0 })
}

/// Below the last card asked in this frame: where the toasts go on.
pub fn corner_bottom(ctx: &egui::Context) -> f32 {
    corner(ctx).next
}

fn centred_id() -> egui::Id {
    egui::Id::NULL.with("ask-important-centred")
}

/// Settings: important questions in the middle of the screen (the default).
pub fn set_important_centred(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(centred_id(), on));
}

fn important_centred(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp(centred_id())).unwrap_or(true)
}

fn flying_id() -> egui::Id {
    egui::Id::NULL.with("ask-keys-flying")
}

/// Said by the manual control: W, A, S and D move the vehicle right now, so no
/// question takes them.
pub fn set_keys_flying(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(flying_id(), on));
}

fn keys_flying(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp(flying_id())).unwrap_or(false)
}

/// How long a question has to own the keys before Y counts, so that a press
/// meant for the one before it, or typed into the window, approves nothing.
const READ_SECS: f64 = 0.6;

/// The questions on screen. Y, X and Enter go to one of them: the last dialog
/// in the middle, or without one the top card.
#[derive(Clone, Default)]
struct Asking {
    pass: u64,
    drawn: Vec<(egui::Id, bool)>,
    owner: Option<egui::Id>,
    since: f64,
}

fn asking_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::NULL.with(("asking", ctx.viewport_id()))
}

fn register(ctx: &egui::Context, id: egui::Id, centred: bool) {
    let (pass, time) = (ctx.cumulative_pass_nr(), ctx.input(|i| i.time));
    let key = asking_id(ctx);
    let mut a: Asking = ctx.data(|d| d.get_temp(key)).unwrap_or_default();
    if a.pass != pass {
        let owner = (a.pass + 1 == pass)
            .then(|| {
                let middle = a.drawn.iter().rev().find(|q| q.1);
                middle.or(a.drawn.first()).map(|q| q.0)
            })
            .flatten();
        if owner != a.owner {
            a.owner = owner;
            a.since = time;
        }
        a.pass = pass;
        a.drawn.clear();
        // the hints and the keys follow one pass behind what is drawn
        if a.owner.is_none() {
            ctx.request_repaint();
        }
    }
    a.drawn.push((id, centred));
    ctx.data_mut(|d| d.insert_temp(key, a));
}

fn asking(ctx: &egui::Context) -> Asking {
    let slot = asking_id(ctx);
    ctx.data(|d| d.get_temp(slot)).unwrap_or_default()
}

/// The question whose body is being drawn: `(id, in the middle)`.
fn current(ctx: &egui::Context) -> Option<(egui::Id, bool)> {
    ctx.data(|d| d.get_temp::<Option<(egui::Id, bool)>>(egui::Id::NULL.with("asking-current")))
        .flatten()
}

fn set_current(ctx: &egui::Context, q: Option<(egui::Id, bool)>) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::NULL.with("asking-current"), q));
}

fn set_answered(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::NULL.with("asking-answered"), on));
}

fn was_answered(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp(egui::Id::NULL.with("asking-answered")))
        .unwrap_or(false)
}

/// Whether Y and X belong to the question `id` now.
fn has_keys(ctx: &egui::Context, id: egui::Id) -> bool {
    asking(ctx).owner == Some(id) && !ctx.egui_wants_keyboard_input()
}

/// Takes a fresh press of `key` for the question `id`, so it answers one only.
fn answer_key(ctx: &egui::Context, id: egui::Id, key: egui::Key) -> bool {
    if !has_keys(ctx, id) {
        return false;
    }
    ctx.input_mut(|i| {
        let before = i.events.len();
        i.events.retain(|e| {
            !matches!(e, egui::Event::Key { key: k, pressed: true, repeat: false, modifiers, .. }
                if *k == key && modifiers.is_none())
        });
        before != i.events.len()
    })
}

/// `.modal-overlay`: the scene under the dialog blurred 8 px and dimmed.
pub fn backdrop(ui: &egui::Ui, id: &str, screen: Rect) {
    use std::hash::{BuildHasher, BuildHasherDefault};
    let key = BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default().hash_one(("modal-scrim", id));
    let blur = crate::ui::frost::Filter {
        blur: 8.0,
        saturate: 1.0,
        brightness: 1.0,
    };
    ui.painter().add(crate::ui::frost::copy_shape(screen, key, blur));
    ui.painter()
        .add(crate::ui::frost::draw_shape(screen, key, 0.into(), blur));
    ui.painter().rect_filled(screen, 0, style::scrim());
}

/// A row of buttons at the right of `x .. x + w`, the last one rightmost:
/// `.modal-actions`. Returns the index pressed and the bottom.
///
/// Inside a question, Y presses the default button and X the one that says no
/// (the one marked `reject`, else the first quiet one). Enter is the default
/// button too, but not on a corner card, which must not take the Enter typed
/// somewhere else in the window.
pub fn actions(ui: &mut egui::Ui, x: f32, y: f32, w: f32, mut buttons: Vec<kit::Button<'_>>) -> (Option<usize>, f32) {
    let ctx = ui.ctx().clone();
    let question = current(&ctx);
    let default = buttons
        .iter()
        .rposition(|b| b.enabled && matches!(b.variant, kit::Variant::Primary | kit::Variant::Danger));
    let quiet = |b: &kit::Button<'_>| b.enabled && !matches!(b.variant, kit::Variant::Primary | kit::Variant::Danger);
    let reject = buttons
        .iter()
        .position(|b| b.enabled && b.rejects)
        .or_else(|| buttons.iter().position(quiet));
    let mut shortcuts = Vec::new();
    if question.is_some_and(|(id, _)| has_keys(&ctx, id)) {
        // W, A, S and D fly the vehicle while the keyboard sticks are live
        let flying = keys_flying(&ctx);
        for (i, b) in buttons.iter_mut().enumerate() {
            let flies = |k: egui::Key| matches!(k, egui::Key::W | egui::Key::A | egui::Key::S | egui::Key::D);
            if let Some((k, letter)) = b.shortcut.filter(|(k, _)| b.enabled && !(flying && flies(*k))) {
                b.hint = letter;
                shortcuts.push((i, k));
            }
        }
        if let Some(i) = default {
            buttons[i].hint = "Y";
        }
        if let Some(i) = reject {
            buttons[i].hint = "X";
        }
    }
    // one row: where the labels are long the buttons give up their padding
    let wide: f32 = buttons.iter().map(|b| b.width(ui) + 10.0).sum::<f32>() - 10.0;
    let gap = if wide > w { 8.0 } else { 10.0 };
    if wide > w {
        for b in &mut buttons {
            let tall = b.pad.map_or(if b.small { 7.0 } else { 10.0 }, |p| p.0);
            b.pad = Some((tall, 6.0));
        }
    }
    let sizes: Vec<(f32, f32)> = buttons.iter().map(|b| (b.width(ui), b.height())).collect();
    let mut right = x + w;
    let mut hit = None;
    let h = sizes.iter().map(|s| s.1).fold(0.0, f32::max);
    for (i, b) in buttons.into_iter().enumerate().rev() {
        let (bw, bh) = sizes[i];
        right -= bw;
        if b.show(
            ui,
            Rect::from_min_size(Pos2::new(right, y + (h - bh) / 2.0), Vec2::new(bw, bh)),
            ("modalbtn", i),
        ) {
            hit = Some(i);
        }
        right -= gap;
    }
    if hit.is_none() {
        let enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let takes_enter = match question {
            None => true,
            Some((id, middle)) => middle && asking(&ctx).owner.is_none_or(|o| o == id),
        };
        if enter && takes_enter {
            hit = default;
        }
    }
    if let Some((id, _)) = question {
        if hit.is_none() && default.is_some() && answer_key(&ctx, id, egui::Key::Y) {
            let read = ctx.input(|i| i.time) - asking(&ctx).since >= READ_SECS;
            hit = default.filter(|_| read);
        }
        if hit.is_none() && reject.is_some() && answer_key(&ctx, id, egui::Key::X) {
            hit = reject;
        }
        for (i, k) in shortcuts {
            if hit.is_none() && answer_key(&ctx, id, k) {
                let read = ctx.input(|i| i.time) - asking(&ctx).since >= READ_SECS;
                hit = read.then_some(i);
            }
        }
    }
    if hit.is_some() {
        set_answered(&ctx, true);
    }
    (hit, y + h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: egui::Key, repeat: bool, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers,
        }
    }

    struct Window {
        ctx: egui::Context,
        time: f64,
        /// A third button with a key of its own.
        extra: Option<egui::Key>,
        /// The middle of the last question's "Yes".
        yes: Pos2,
        /// Where the corner ended in the last frame.
        below: f32,
    }

    impl Window {
        fn new() -> Window {
            let ctx = egui::Context::default();
            crate::ui::fonts::install(&ctx);
            Window {
                ctx,
                time: 0.0,
                extra: None,
                yes: Pos2::ZERO,
                below: 0.0,
            }
        }

        /// One frame with the questions of `asks` on screen; what each one hit.
        fn frame(&mut self, events: Vec<egui::Event>, asks: &[(&str, Ask)]) -> Vec<Option<usize>> {
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut hits = vec![None; asks.len()];
            let extra = self.extra;
            let mut out = self.ctx.run_ui(input, |ui| {
                begin_corner(ui.ctx(), 40.0, "one");
                for (k, (id, how)) in asks.iter().enumerate() {
                    ask(ui.ctx(), id, Size::Sm, "Sure?", *how, |ui, x, y, w| {
                        let mut buttons = vec![
                            kit::Button::new("No", kit::Variant::Secondary),
                            kit::Button::new("Yes", kit::Variant::Primary),
                        ];
                        if let Some(k) = extra {
                            buttons.push(kit::Button::new("Other", kit::Variant::Secondary).key(k, "S"));
                        }
                        self.yes = Pos2::new(x + w - 15.0, y + 15.0);
                        let (hit, bottom) = actions(ui, x, y, w, buttons);
                        hits[k] = hit;
                        bottom
                    });
                }
                self.below = corner_bottom(ui.ctx());
            });
            out.textures_delta.clear();
            hits
        }

        fn settle(&mut self, asks: &[(&str, Ask)]) {
            for _ in 0..10 {
                self.frame(Vec::new(), asks);
            }
        }
    }

    /// Pressed and let go.
    fn key(k: egui::Key) -> Vec<egui::Event> {
        let mut up = press(k, false, egui::Modifiers::NONE);
        if let egui::Event::Key { pressed, .. } = &mut up {
            *pressed = false;
        }
        vec![press(k, false, egui::Modifiers::NONE), up]
    }

    #[test]
    fn y_says_yes_and_x_says_no() {
        for how in [Ask::CORNER, Ask::IMPORTANT] {
            let mut w = Window::new();
            w.settle(&[("a", how)]);
            assert_eq!(w.frame(key(egui::Key::Y), &[("a", how)]), [Some(1)]);
            assert_eq!(w.frame(key(egui::Key::X), &[("a", how)]), [Some(0)]);
        }
    }

    #[test]
    fn the_mouse_presses_a_button_of_a_card_and_of_a_dialog() {
        for how in [Ask::CORNER, Ask::IMPORTANT] {
            let mut w = Window::new();
            let asks = [("a", how)];
            w.settle(&asks);
            let at = w.yes;
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            w.frame(vec![egui::Event::PointerMoved(at)], &asks);
            w.frame(vec![button(true)], &asks);
            assert_eq!(
                w.frame(vec![button(false)], &asks),
                [Some(1)],
                "important: {}",
                how.important
            );
        }
    }

    #[test]
    fn a_button_has_its_own_key_unless_that_key_flies() {
        let mut w = Window::new();
        let asks = [("a", Ask::CORNER)];
        w.extra = Some(egui::Key::S);
        w.settle(&asks);
        assert_eq!(w.frame(key(egui::Key::S), &asks), [Some(2)]);
        set_keys_flying(&w.ctx, true);
        assert_eq!(w.frame(key(egui::Key::S), &asks), [None]);
    }

    #[test]
    fn a_held_or_modified_key_answers_nothing() {
        let asks = [("a", Ask::CORNER)];
        let mut w = Window::new();
        w.settle(&asks);
        // held down: the second event is the keyboard repeating it
        let down = vec![press(egui::Key::Y, false, egui::Modifiers::NONE)];
        assert_eq!(w.frame(down.clone(), &asks), [Some(1)]);
        assert_eq!(w.frame(down, &asks), [None]);
        w.frame(key(egui::Key::Y).split_off(1), &asks);
        let ctrl = vec![press(egui::Key::Y, false, egui::Modifiers::CTRL)];
        assert_eq!(w.frame(ctrl, &asks), [None]);
    }

    #[test]
    fn y_waits_until_the_question_could_be_read_and_x_does_not() {
        let asks = [("a", Ask::CORNER)];
        let mut w = Window::new();
        w.frame(Vec::new(), &asks);
        w.frame(Vec::new(), &asks);
        assert_eq!(w.frame(key(egui::Key::Y), &asks), [None]);
        assert_eq!(w.frame(key(egui::Key::X), &asks), [Some(0)]);
    }

    #[test]
    fn one_press_answers_one_question_the_dialog_first() {
        let asks = [("top", Ask::CORNER), ("second", Ask::CORNER)];
        let mut w = Window::new();
        w.settle(&asks);
        assert_eq!(w.frame(key(egui::Key::Y), &asks), [Some(1), None]);
        let asks = [("middle", Ask::IMPORTANT), ("card", Ask::CORNER)];
        w.settle(&asks);
        assert_eq!(w.frame(key(egui::Key::Y), &asks), [Some(1), None]);
    }

    #[test]
    fn enter_is_not_an_answer_to_a_corner_card() {
        let mut w = Window::new();
        w.settle(&[("a", Ask::CORNER)]);
        assert_eq!(w.frame(key(egui::Key::Enter), &[("a", Ask::CORNER)]), [None]);
        w.settle(&[("b", Ask::IMPORTANT)]);
        assert_eq!(w.frame(key(egui::Key::Enter), &[("b", Ask::IMPORTANT)]), [Some(1)]);
    }

    #[test]
    fn an_important_question_goes_to_the_corner_when_settings_say_so() {
        let mut w = Window::new();
        set_important_centred(&w.ctx, false);
        w.settle(&[("a", Ask::IMPORTANT)]);
        assert_eq!(w.frame(key(egui::Key::Enter), &[("a", Ask::IMPORTANT)]), [None]);
        assert!(w.below > 40.0);
    }
}
