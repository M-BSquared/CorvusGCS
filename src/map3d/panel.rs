//! The 3D panel beside the map rail's cube button (`python/src/js/map.js`
//! `renderThreeDRows`, map.css `.three-d-popover`): the buildings switch with
//! its hint, and the list of elevation models. The rail opens it; what is
//! picked here is kept in the config like the web map keeps it.

use eframe::egui::{self, Pos2, Rect, Vec2};
use serde_json::Value;

use crate::map3d::{fly, Map3d};
use crate::ui::kit;
use crate::ui::menu;
use crate::ui::style::{self, Weight};

const WIDTH: f32 = 260.0;
const HINT: &str = "OpenStreetMap buildings and trees, kept for offline use. Relief is always shown. Own elevation profiles, GeoTIFF and surface model (DOM) data can be added in the settings.";

/// What the panel did this frame.
#[derive(Debug, Default, PartialEq)]
pub struct Out {
    /// A press outside it, or Escape.
    pub close: bool,
}

fn head(ui: &egui::Ui, x: f32, y: f32, text: &str) -> f32 {
    let g = style::galley(ui, &text.to_uppercase(), 10.0, Weight::W600, style::text_3(), 0.8);
    let h = g.size().y;
    ui.painter().galley(Pos2::new(x + 6.0, y + 4.0), g, style::text_3());
    y + 4.0 + h + 6.0
}

/// Draws the panel left of the rail button `anchor`.
pub fn show(ui: &mut egui::Ui, anchor: Rect, t: &mut Map3d, sources: &Value) -> Out {
    let rows = t.elevation_rows(sources);
    let hint_h = kit::wrapped_weight(ui, HINT, 10.5, Weight::W500, style::text_3(), WIDTH - 22.0, 1.4)
        .size()
        .y;
    let row_h = 7.0 * 2.0 + 12.0 * 1.21;
    let head_h = 4.0 + 10.0 * 1.21 + 6.0;
    let failed = crate::map3d::gpu::failure().map(|why| {
        kit::wrapped_weight(
            ui,
            &crate::map3d::failure_text(&why),
            10.5,
            Weight::W500,
            style::critical(),
            WIDTH - 22.0,
            1.4,
        )
    });
    let failed_h = failed.as_ref().map_or(0.0, |g| g.size().y + 6.0);
    let toggle_h = 2.0 + 22.0 + 6.0;
    let field_h = toggle_h * 2.0 + 6.0 + hint_h;
    let flight_h = head_h + toggle_h * 2.0 + 4.0;
    let h = 5.0
        + failed_h
        + head_h
        + field_h
        + flight_h
        + if rows.is_empty() {
            0.0
        } else {
            head_h + rows.len() as f32 * row_h
        }
        + 5.0;
    let menu = Rect::from_min_size(
        Pos2::new(anchor.left() - 7.0 - 8.0 - WIDTH, anchor.top() - 7.0),
        Vec2::new(WIDTH, h),
    );
    let ctx = ui.ctx().clone();
    let mut picked = None;
    let mut flip_buildings = false;
    let mut flip_trees = false;
    let mut sight = None;
    let mut warning = None;
    let mut out = Out::default();
    egui::Area::new(ui.scope_id().with("threed"))
        .order(egui::Order::Foreground)
        .fixed_pos(menu.min)
        .show(&ctx, |ui| {
            let painter = ui.painter().clone();
            style::glass_panel(&painter, "threed", menu, style::RADIUS, 0.6);
            ui.allocate_rect(menu, egui::Sense::hover());
            let x = menu.left() + 5.0;
            let mut y = menu.top() + 5.0;
            if let Some(g) = &failed {
                painter.galley(Pos2::new(x + 6.0, y + 4.0), g.clone(), style::critical());
                y += g.size().y + 6.0;
            }
            let mut y = head(ui, x, y, "3D mode");
            for (label, on, id, hit) in [
                ("Buildings", t.full, "threedbuildings", &mut flip_buildings),
                ("Trees", t.trees_on, "threedtrees", &mut flip_trees),
            ] {
                let lg = style::galley(ui, label, 12.0, Weight::W600, style::text_1(), 0.0);
                painter.galley(
                    Pos2::new(x + 6.0, y + 2.0 + (22.0 - lg.size().y) / 2.0),
                    lg,
                    style::text_1(),
                );
                if kit::switch(ui, Pos2::new(menu.right() - 5.0 - 6.0 - 38.0, y + 2.0), on, true, id) {
                    *hit = true;
                }
                y += toggle_h;
            }
            let hg = kit::wrapped_weight(ui, HINT, 10.5, Weight::W500, style::text_3(), WIDTH - 22.0, 1.4);
            painter.galley(Pos2::new(x + 6.0, y), hg.clone(), style::text_3());
            y += hg.size().y + 6.0;
            y = head(ui, x, y, "Onboard view");
            let sight_text = |m: f64| format!("{} km", m / 1000.0);
            let warn_text = |m: f64| format!("{m} m");
            for (label, list, now, text, out, id) in [
                (
                    "Sight",
                    &fly::SIGHTS[..],
                    t.flight.sight,
                    &sight_text as &dyn Fn(f64) -> String,
                    &mut sight,
                    "flysight",
                ),
                (
                    "Obstacle warning",
                    &fly::WARNINGS[..],
                    t.flight.warn,
                    &warn_text,
                    &mut warning,
                    "flywarn",
                ),
            ] {
                let lg = style::galley(ui, label, 12.0, Weight::W600, style::text_1(), 0.0);
                painter.galley(
                    Pos2::new(x + 6.0, y + 2.0 + (22.0 - lg.size().y) / 2.0),
                    lg,
                    style::text_1(),
                );
                if let Some(v) = stepper(ui, Pos2::new(menu.right() - 5.0 - 6.0, y + 2.0), list, now, text, id) {
                    *out = Some(v);
                }
                y += toggle_h;
            }
            y += 4.0;
            if !rows.is_empty() {
                y = head(ui, x, y, "Elevation");
                for (id, label) in &rows {
                    let r = Rect::from_min_size(Pos2::new(x, y), Vec2::new(WIDTH - 10.0, row_h));
                    let active = *id == t.choice || (t.choice.is_empty() && id == "auto");
                    if menu::row(ui, r, ("elev", id.as_str()), label, active, true, &menu::Look::SELECT) {
                        picked = Some(id.clone());
                    }
                    y += row_h;
                }
            }
            let outside = ui.input(|i| i.pointer.any_pressed())
                && !ui
                    .input(|i| i.pointer.interact_pos())
                    .is_some_and(|p| menu.contains(p) || anchor.contains(p));
            out.close = outside || ui.input(|i| i.key_pressed(egui::Key::Escape));
        });
    if let Some(id) = picked {
        t.set_choice(&id);
    }
    if flip_buildings {
        t.set_full(!t.full);
    }
    if flip_trees {
        t.set_trees(!t.trees_on);
    }
    if let Some(v) = sight {
        t.set_sight(v);
    }
    if let Some(v) = warning {
        t.set_warning(v);
    }
    out
}

/// A value of `list` between a step back and a step on, its right edge at
/// `right`; the value picked when a step is pressed.
fn stepper(ui: &egui::Ui, right: Pos2, list: &[f64], now: f64, text: &dyn Fn(f64) -> String, id: &str) -> Option<f64> {
    let i = list
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1 - now).abs().total_cmp(&(b.1 - now).abs()))
        .map_or(0, |(i, _)| i);
    let b = 22.0;
    let value_w = 58.0;
    let more = Rect::from_min_size(Pos2::new(right.x - b, right.y), Vec2::splat(b));
    let value = Rect::from_min_size(Pos2::new(more.left() - value_w, right.y), Vec2::new(value_w, b));
    let less = Rect::from_min_size(Pos2::new(value.left() - b, right.y), Vec2::splat(b));
    let painter = ui.painter();
    let g = style::galley(ui, &text(now), 12.0, Weight::W600, style::text_1(), 0.0);
    painter.galley(value.center() - g.size() / 2.0, g, style::text_1());
    let mut picked = None;
    for (r, icon, to, key) in [
        (less, "minus", i.checked_sub(1), "less"),
        (more, "plus", Some(i + 1).filter(|j| *j < list.len()), "more"),
    ] {
        let resp = ui.interact(r, ui.scope_id().with((id, key)), egui::Sense::click());
        let live = to.is_some();
        let fill = if resp.hovered() && live {
            style::surface_hover()
        } else {
            style::surface_3()
        };
        painter.rect_filled(r, style::RADIUS_BTN, fill);
        let color = if live { style::text_1() } else { style::text_disabled() };
        crate::ui::icons::paint(ui, icon, Rect::from_center_size(r.center(), Vec2::splat(13.0)), color);
        if resp.clicked() {
            picked = to.and_then(|j| list.get(j).copied());
        }
    }
    picked
}
