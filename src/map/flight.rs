//! The flight view on the map page: the 3D map from the aircraft or from
//! behind it, the bar that switches it, the small window that shows it
//! beside the map, and the controls of a mission flown before it is
//! uploaded. The camera, the model and the readouts are `map3d::fly`.

use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};
use serde_json::Value;

use crate::map::Map;
use crate::map3d::fly::{self, Mode, Pose, Preview};
use crate::map3d::{Layers3d, Map3d};

/// Lays the bar's buttons out from the left.
struct Row {
    x: f32,
    y: f32,
}

impl Row {
    fn next(&mut self, width: f32) -> Rect {
        let r = Rect::from_min_size(Pos2::new(self.x, self.y), Vec2::new(width, BAR_H));
        self.x += width + 4.0;
        r
    }
}
use crate::ui::icons;
use crate::ui::style::{self, Weight};
use crate::ui::tip::HoverTr;

/// Height of the bar's buttons.
const BAR_H: f32 = 30.0;
const INSET: f32 = 14.0;
/// The small window: its share of the map's width, within these sizes.
const PIP_SHARE: f32 = 0.32;
const PIP_MIN_W: f32 = 240.0;
const PIP_MAX_W: f32 = 440.0;
/// Room under the small window for the map's track button and credit.
const PIP_LIFT: f32 = 80.0;

impl Map {
    /// The main view's camera.
    pub fn fly_mode(&self) -> Mode {
        if !self.three_d() {
            return Mode::Map;
        }
        self.three.as_ref().map_or(Mode::Map, |t| t.flight.mode)
    }

    /// Puts the main view's camera in the aircraft, behind it, or back over
    /// the map. Flying turns 3D on; the small window closes, as the map now
    /// shows what it showed.
    pub fn set_fly_mode(&mut self, ctx: &egui::Context, mode: Mode) {
        if mode.flies() {
            self.ensure_three(ctx);
            self.leaving = false;
            if !self.three_d {
                self.set_three_d(true);
            }
            // With 3D on first, closing the window keeps the tiles it shared.
            self.set_pip(false);
        }
        if let Some(t) = self.three.as_mut() {
            t.set_flight_mode(mode);
            if mode.flies() {
                t.cam.pitch = t.cam.pitch.max(crate::map3d::camera::THREE_D_PITCH);
            }
        }
        if mode.flies() {
            self.follow = true;
        }
    }

    /// Opens or closes the small window with the flight view.
    pub fn set_pip(&mut self, on: bool) {
        self.pip_on = on;
        if on {
            return;
        }
        if let Some(mut p) = self.pip.take() {
            p.release();
        }
        // The main view kept the tiles for the small window: with the map flat
        // again nothing draws them any more.
        if !self.three_d {
            if let Some(t) = self.three.as_mut() {
                t.release();
            }
            crate::map3d::gpu::request_release();
        }
    }

    /// Flies `preview` in the main view, from behind the aircraft.
    pub fn start_preview(&mut self, ctx: &egui::Context, preview: Preview) {
        let start = preview.path.first().copied();
        self.preview = Some(preview);
        self.set_fly_mode(ctx, Mode::Chase);
        if let (Some(t), Some(s)) = (self.three.as_mut(), start) {
            if t.cam.fly.is_none() {
                t.look_at(s.lng, s.lat, 17.0);
            }
        }
    }

    /// Ends a preview and goes back to the flat map.
    pub fn stop_preview(&mut self, ctx: &egui::Context) {
        if self.preview.take().is_some() {
            self.set_fly_mode(ctx, Mode::Map);
            self.set_three_d(false);
        }
    }

    /// `CORVUS_GUI_FLY=chase`, `cockpit` or `pip`: opens the flight view once,
    /// for a look or a picture.
    pub(super) fn fly_from_env(&mut self, ctx: &egui::Context) {
        static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if self.view.is_none() || DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if let Ok(how) = std::env::var("CORVUS_GUI_FLY") {
            self.stage_flight(ctx, &how);
        }
    }

    /// The flight view by its name (`chase`, `cockpit`, `pip`), or `map` to leave it.
    pub fn stage_flight(&mut self, ctx: &egui::Context, how: &str) {
        match how {
            "chase" => self.set_fly_mode(ctx, Mode::Chase),
            "cockpit" => self.set_fly_mode(ctx, Mode::Cockpit),
            "pip" => self.pip_on = true,
            "map" => self.set_fly_mode(ctx, Mode::Map),
            _ => {}
        }
    }

    /// The aircraft the main view flies with this frame: the previewed plan,
    /// moved on by its clock, or the flown aircraft.
    pub(super) fn flight_pose(&mut self, state: &Value, dt: f64) -> Option<Pose> {
        let Some(p) = self.preview.as_mut() else {
            return Pose::from_state(state);
        };
        p.advance(dt);
        let start = p.path.first().copied()?;
        let ground = self.three.as_ref().and_then(|t| t.ground_height(start.lng, start.lat));
        let amsl = p.start_amsl.or(ground)?;
        p.pose(amsl)
    }

    /// The bar along the bottom of the flight view: cockpit or chase, the
    /// small window and back to the map; a preview's play, speed and clock.
    pub(super) fn fly_bar(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        let mode = self.fly_mode();
        let preview = self.preview.is_some();
        let seg_w = 78.0;
        let icon_w = BAR_H;
        let clock_w = if preview {
            4.0 * icon_w + 180.0 + 96.0 + 16.0
        } else {
            0.0
        };
        let w = clock_w + 2.0 * seg_w + if preview { 0.0 } else { icon_w + 6.0 } + icon_w + 6.0 + 20.0;
        let bar = Rect::from_center_size(
            Pos2::new(
                rect.center().x,
                rect.bottom() - self.bottom_lift - INSET - 30.0 - BAR_H / 2.0 - 6.0,
            ),
            Vec2::new(w.min(rect.width() - 2.0 * INSET), BAR_H + 12.0),
        );
        let painter = ui.painter_at(rect);
        style::glass_panel(&painter, "flybar", bar, style::RADIUS, 0.6);
        ui.interact(bar, ui.scope_id().with("flybar"), egui::Sense::click_and_drag());
        let mut row = Row {
            x: bar.left() + 6.0,
            y: bar.top() + 6.0,
        };
        if let Some(p) = self.preview.as_mut() {
            let play = row.next(icon_w);
            let icon = if p.playing { "pause" } else { "play" };
            let tip = if p.playing { "Pause" } else { "Play" };
            if icon_button(ui, play, icon, false, tip) {
                if !p.playing && p.t >= p.duration() {
                    p.t = 0.0;
                }
                p.playing = !p.playing;
            }
            let rate = row.next(icon_w + 8.0);
            if text_button(ui, rate, &format!("{}×", p.rate), false, "Playback speed") {
                let i = fly::RATES.iter().position(|r| *r == p.rate).unwrap_or(0);
                p.rate = fly::RATES[(i + 1) % fly::RATES.len()];
            }
            let track = row.next(180.0);
            if let Some(t) = scrub(ui, track, p.t, p.duration()) {
                p.t = t;
            }
            let clock = row.next(96.0);
            painter.text(
                clock.center(),
                egui::Align2::CENTER_CENTER,
                format!("{} / {}", clock_text(p.t), clock_text(p.duration())),
                style::font(11.5, Weight::W600),
                style::text_1(),
            );
            if p.playing {
                ctx.request_repaint();
            }
            row.x += 6.0;
        }
        for (m, label) in [(Mode::Cockpit, "Cockpit"), (Mode::Chase, "Chase")] {
            let r = row.next(seg_w);
            let tip = if m == Mode::Cockpit {
                "From the aircraft"
            } else {
                "From behind the aircraft"
            };
            if text_button(ui, r, label, mode == m, tip) && mode != m {
                self.set_fly_mode(&ctx, m);
            }
        }
        row.x += 6.0;
        if !preview {
            let small = row.next(icon_w);
            if icon_button(ui, small, "minimize-2", false, "Small window beside the map") {
                self.set_fly_mode(&ctx, Mode::Map);
                self.pip_on = true;
            }
        }
        let close = row.next(icon_w);
        let tip = if preview { "End the preview" } else { "Back to the map" };
        if icon_button(ui, close, "x", false, tip) {
            if preview {
                self.stop_preview(&ctx);
            } else {
                self.set_fly_mode(&ctx, Mode::Map);
            }
        }
    }

    /// The small window: the flight view of the flown aircraft at the
    /// bottom left of the map, with its own camera. Drawn while the main
    /// view is not flying itself.
    pub(super) fn show_pip(&mut self, ui: &mut egui::Ui, rect: Rect, state: &Value) {
        if !self.pip_on || self.planner || self.fly_mode().flies() || self.preview.is_some() {
            return;
        }
        if crate::map3d::gpu::failure().is_some() {
            return;
        }
        let w = (rect.width() * PIP_SHARE)
            .clamp(PIP_MIN_W, PIP_MAX_W)
            .min(rect.width() - 2.0 * INSET);
        let h = (w * 0.62).min(rect.height() - PIP_LIFT - 2.0 * INSET);
        if w < 160.0 || h < 100.0 {
            return;
        }
        let win = Rect::from_min_size(
            Pos2::new(rect.left() + INSET, rect.bottom() - PIP_LIFT - h),
            Vec2::new(w, h),
        );
        let ctx = ui.ctx().clone();
        let (_, max_zoom) = super::describe(&self.sources, &self.source);
        let shapes = self.three_shapes();
        let units = self.measure.units;
        let color = self.others.flown_color.unwrap_or_else(style::vehicle);
        let pose = Pose::from_state(state);
        // The small window reads the world from the main view's caches, made
        // for it here when the map has not been in 3D yet: nothing is fetched,
        // held or uploaded twice, and closing it stops no fetching.
        self.ensure_three(&ctx);
        let Some(main) = self.three.as_mut() else {
            return;
        };
        main.set_source(&self.source, max_zoom);
        main.follow_sources(&self.sources);
        let main = &*main;
        let pip = self.pip.get_or_insert_with(|| {
            let mut t = Map3d::sharing(main);
            t.set_flight_mode(Mode::Chase);
            t
        });
        pip.share_feeds(main);
        pip.flight.sight = main.flight.sight;
        pip.flight.warn_on = main.flight.warn_on;
        pip.flight.warn = main.flight.warn;
        let painter = ui.painter_at(rect);
        painter.rect_filled(win.expand(2.0), 10, Color32::from_black_alpha(90));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(win).id_salt("flypip"));
        child.set_clip_rect(win.intersect(ui.clip_rect()));
        let empty = crate::data::track::Track::default();
        pip.show(
            &mut child,
            win,
            &Layers3d {
                track: &empty,
                home: None,
                vehicle: None,
                heading: 0.0,
                height: 0.0,
                shapes: &shapes,
                vehicle_color: color,
                track_color: color,
                past_colors: Vec::new(),
                in_air: false,
                by_speed: None,
                track_width: 1.0,
                allow_pan: false,
                pose,
                units,
                room: (0.0, 0.0),
            },
        );
        if let Some(main) = self.three.as_mut() {
            main.adopt_features(pip);
        }
        painter.rect_stroke(win, 8, Stroke::new(1.0, style::border()), egui::StrokeKind::Outside);
        let b = 24.0;
        let close = Rect::from_min_size(Pos2::new(win.right() - b - 6.0, win.top() + 6.0), Vec2::splat(b));
        let grow = close.translate(Vec2::new(-(b + 4.0), 0.0));
        let swap = Rect::from_min_size(Pos2::new(win.left() + 6.0, win.top() + 6.0), Vec2::new(64.0, b));
        let mode = pip.flight.mode;
        let (label, other) = if mode == Mode::Chase {
            ("Chase", Mode::Cockpit)
        } else {
            ("Cockpit", Mode::Chase)
        };
        if text_button(ui, swap, label, true, "Switch between cockpit and chase") {
            pip.set_flight_mode(other);
        }
        let grown = icon_button(ui, grow, "maximize-2", false, "Show the onboard view on the whole map");
        let closed = icon_button(ui, close, "x", false, "Close the small window");
        if grown {
            self.set_fly_mode(&ctx, mode);
        } else if closed {
            self.set_pip(false);
        }
    }
}

/// `m:ss` of a number of seconds.
fn clock_text(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn button_look(active: bool, hovered: bool) -> (Color32, Color32) {
    if active {
        (style::accent_dark(), style::text_1())
    } else if hovered {
        (style::surface_hover(), style::text_1())
    } else {
        (Color32::TRANSPARENT, style::text_2())
    }
}

fn icon_button(ui: &egui::Ui, r: Rect, icon: &str, active: bool, tip: &str) -> bool {
    let resp = ui
        .interact(r, ui.scope_id().with(("flybtn", icon, tip)), egui::Sense::click())
        .on_hover_tr(tip);
    let (fill, color) = button_look(active, resp.hovered());
    let painter = ui.painter();
    painter.rect_filled(r, style::RADIUS_BTN, fill);
    icons::paint(ui, icon, Rect::from_center_size(r.center(), Vec2::splat(16.0)), color);
    resp.clicked()
}

fn text_button(ui: &egui::Ui, r: Rect, label: &str, active: bool, tip: &str) -> bool {
    let resp = ui
        .interact(r, ui.scope_id().with(("flytxt", label, tip)), egui::Sense::click())
        .on_hover_tr(tip);
    let (fill, color) = button_look(active, resp.hovered());
    let painter = ui.painter();
    let fill = if fill == Color32::TRANSPARENT && active {
        style::accent_dark()
    } else if fill == Color32::TRANSPARENT {
        Color32::from_black_alpha(60)
    } else {
        fill
    };
    painter.rect_filled(r, style::RADIUS_BTN, fill);
    let g = style::galley(ui, label, 12.0, Weight::W600, color, 0.0);
    painter.galley(r.center() - g.size() / 2.0, g, color);
    resp.clicked()
}

/// A slider over `0..total` seconds; the new time while it is dragged or clicked.
fn scrub(ui: &egui::Ui, r: Rect, t: f64, total: f64) -> Option<f64> {
    let resp = ui.interact(r, ui.scope_id().with("flyscrub"), egui::Sense::click_and_drag());
    let painter = ui.painter();
    let line = Rect::from_center_size(r.center(), Vec2::new(r.width() - 12.0, 4.0));
    painter.rect_filled(line, 2, style::surface_3());
    let f = if total > 0.0 {
        (t / total).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let done = Rect::from_min_max(line.min, Pos2::new(line.left() + line.width() * f, line.bottom()));
    painter.rect_filled(done, 2, style::accent());
    let knob = Pos2::new(line.left() + line.width() * f, line.center().y);
    painter.circle_filled(
        knob,
        if resp.hovered() || resp.dragged() { 7.0 } else { 6.0 },
        style::text_1(),
    );
    if resp.dragged() || resp.clicked() {
        let p = resp.interact_pointer_pos()?;
        let f = ((p.x - line.left()) / line.width().max(1.0)).clamp(0.0, 1.0);
        return Some(f64::from(f) * total);
    }
    None
}

/// The mission page's button that flies the plan in the flight view: a
/// glass pill right of the button that deletes the route, `lift` above
/// where that sits. True when pressed.
pub fn preview_button(ui: &mut egui::Ui, area: Rect, lift: f32) -> bool {
    let h = 25.0;
    let g = style::galley(ui, "Preview flight", 11.5, Weight::W600, style::text_1(), 0.0);
    let r = Rect::from_min_size(
        Pos2::new(
            area.left() + INSET + 25.0 + 8.0,
            area.bottom() - lift - INSET - 30.0 - h,
        ),
        Vec2::new(g.size().x + 16.0 + 14.0 + 6.0, h),
    );
    let resp = ui
        .interact(r, ui.scope_id().with("flypreview"), egui::Sense::click())
        .on_hover_tr("Fly the planned route in 3D before uploading it");
    let painter = ui.painter().clone();
    style::glass_panel(&painter, "flypreview", r, 255u8, 0.75);
    if resp.hovered() {
        painter.rect_filled(r, 255, style::surface_hover());
    }
    icons::paint(
        ui,
        "play",
        Rect::from_center_size(Pos2::new(r.left() + 8.0 + 7.0, r.center().y), Vec2::splat(13.0)),
        style::accent_bright(),
    );
    painter.galley(
        Pos2::new(r.left() + 8.0 + 14.0 + 6.0, r.center().y - g.size().y / 2.0),
        g,
        style::text_1(),
    );
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_window(ctx: &egui::Context) -> Map {
        let mut m = crate::map::tests::test_map();
        m.ensure_three(ctx);
        let main = m.three.as_ref().expect("made above");
        main.hold_tile_for_test();
        m.pip = Some(Map3d::sharing(main));
        m.pip_on = true;
        m
    }

    #[test]
    fn closing_the_small_window_over_3d_keeps_the_tiles_the_map_draws() {
        let ctx = egui::Context::default();
        let mut m = with_window(&ctx);
        m.three_d = true;
        m.set_pip(false);
        assert!(m.pip.is_none() && !m.pip_on);
        assert_eq!(m.three.as_ref().map(Map3d::held_tiles), Some(1));
    }

    #[test]
    fn closing_the_small_window_over_the_flat_map_lets_go_of_its_tiles() {
        let ctx = egui::Context::default();
        let mut m = with_window(&ctx);
        m.set_pip(false);
        assert_eq!(m.three.as_ref().map(Map3d::held_tiles), Some(0));
        assert!(crate::map3d::gpu::release_pending());
    }

    #[test]
    fn growing_the_small_window_keeps_its_tiles_for_the_whole_map() {
        let ctx = egui::Context::default();
        let mut m = with_window(&ctx);
        m.set_fly_mode(&ctx, Mode::Chase);
        assert!(m.three_d && m.pip.is_none() && !m.pip_on);
        assert_eq!(m.three.as_ref().map(Map3d::held_tiles), Some(1));
        assert_eq!(m.fly_mode(), Mode::Chase);
    }

    #[test]
    fn leaving_the_page_frees_both_views_and_opens_the_window_again_on_return() {
        let ctx = egui::Context::default();
        let mut m = with_window(&ctx);
        m.release_three_d();
        assert!(m.pip.is_none() && m.pip_on);
        assert_eq!(m.three.as_ref().map(Map3d::held_tiles), Some(0));
    }

    #[test]
    fn the_clock_reads_minutes_and_seconds() {
        assert_eq!(clock_text(0.0), "0:00");
        assert_eq!(clock_text(64.4), "1:04");
        assert_eq!(clock_text(-3.0), "0:00");
        assert_eq!(clock_text(3600.0), "60:00");
    }
}
