//! The plugins' shapes on the map: painted in two passes (areas under the
//! track, marks over everything) and answering the pointer for markers,
//! buttons and `pick_point`, on the flat map and on the tilted one alike.

use eframe::egui::{self, Pos2, Rect};
use walkers::Projector;

use super::shapes::{self, Kind, Shape};
use super::MapEvent;

/// Every plugin's shapes, flat, with what the pointer has done to them.
#[derive(Default)]
pub struct Layer {
    /// The plugins' shapes, then what an AI client drew.
    shapes: Vec<Shape>,
    plugins: usize,
    /// The plugin waiting for a click on the map.
    pub pick: Option<&'static str>,
    events: Vec<(&'static str, MapEvent)>,
    /// The pointer was on a marker or button of a plugin at the last paint.
    hovering: bool,
    /// The pointer hovered a draggable marker at the last paint.
    draggable_hot: bool,
    /// A draggable marker is currently being dragged.
    dragging: bool,
    /// Owner and key of the marker under the pointer at the last paint.
    hot_marker: Option<(&'static str, String)>,
}

impl Layer {
    pub fn set(&mut self, shapes: Vec<Shape>) {
        let drawn = self.shapes.split_off(self.plugins.min(self.shapes.len()));
        self.plugins = shapes.len();
        self.shapes = shapes;
        self.shapes.extend(drawn);
    }

    /// What an AI client drew.
    pub fn set_drawn(&mut self, shapes: Vec<Shape>) {
        self.shapes.truncate(self.plugins);
        self.shapes.extend(shapes);
    }

    pub fn shapes(&self) -> &[Shape] {
        &self.shapes
    }

    /// Whether a double click now would be a marker's, so the map must not zoom on it.
    pub fn hovering(&self) -> bool {
        self.hovering
    }

    /// Whether hovering or dragging a draggable plugin marker should keep the
    /// underlying map from panning.
    pub fn suppress_map_pan(&self) -> bool {
        self.draggable_hot || self.dragging
    }

    /// Emits `MapEvent::Delete` for a selected or hovered plugin marker when Delete
    /// or Backspace is pressed outside text fields.
    pub fn handle_delete_key(&mut self, ui: &egui::Ui) -> bool {
        if ui.ctx().egui_wants_keyboard_input()
            || !ui.input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
        {
            return false;
        }
        let selected = self.shapes.iter().find_map(|s| match &s.kind {
            Kind::Marker { selected: true, .. } if s.visible => Some((s.owner, s.key.clone())),
            _ => None,
        });
        let target = selected.or_else(|| self.hot_marker.clone());
        if let Some((owner, key)) = target {
            self.events.push((owner, MapEvent::Delete(key)));
            true
        } else {
            false
        }
    }

    /// Drops any pending `pick_point` request and notifies that plugin.
    pub fn cancel_pick(&mut self) {
        if let Some(owner) = self.pick.take() {
            self.events.push((owner, MapEvent::PickCancelled));
        }
    }

    /// Emits `MapEvent::Deselect` once per plugin that has a visible selected marker.
    pub fn deselect(&mut self) -> bool {
        let mut owners: Vec<&'static str> = Vec::new();
        for s in &self.shapes {
            if !s.visible {
                continue;
            }
            if matches!(s.kind, Kind::Marker { selected: true, .. }) && !owners.contains(&s.owner) {
                owners.push(s.owner);
            }
        }
        let any = !owners.is_empty();
        for owner in owners {
            self.events.push((owner, MapEvent::Deselect));
        }
        any
    }

    /// What happened since the last call, for the registry to hand on.
    pub fn take_events(&mut self) -> Vec<(&'static str, MapEvent)> {
        std::mem::take(&mut self.events)
    }

    /// Paints visible markers and buttons without pointer interaction (e.g. while measuring).
    pub fn paint_marks(&mut self, ui: &mut egui::Ui, rect: Rect, project: shapes::Project<'_>) {
        self.hovering = false;
        self.draggable_hot = false;
        self.dragging = false;
        self.hot_marker = None;
        shapes::paint_marks(ui, &ui.painter_at(rect), project, &self.shapes, None);
    }

    /// Lines and areas, under the flown track.
    pub fn paint_areas(&self, painter: &egui::Painter, projector: &Projector, rect: Rect) {
        let project = |p: [f64; 2]| Some(to_screen(projector, rect, p));
        shapes::paint_areas(painter, &project, &self.shapes);
    }

    /// Text, markers and buttons over the aircraft, and the pointer on them.
    /// True when a press on the map was meant for a plugin.
    pub fn marks(&mut self, ui: &mut egui::Ui, response: &egui::Response, projector: &Projector, rect: Rect) -> bool {
        let project = |p: [f64; 2]| Some(to_screen(projector, rect, p));
        let unproject = |p: Pos2| {
            let c = projector.unproject(p.to_vec2());
            Some([c.x(), c.y()])
        };
        let clicked = response.clicked().then(|| response.interact_pointer_pos()).flatten();
        self.marks_with(ui, rect, &project, &unproject, clicked, response.secondary_clicked())
    }

    /// The same on any map: `project` gives where a place is on the screen
    /// (`None` where it is not seen, behind a hill or the camera) and
    /// `unproject` the place under a screen point (`None` for the sky).
    /// `clicked` is where a press-and-release landed on the map itself.
    pub fn marks_with(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        project: shapes::Project<'_>,
        unproject: &dyn Fn(Pos2) -> Option<[f64; 2]>,
        clicked: Option<Pos2>,
        secondary_clicked: bool,
    ) -> bool {
        let mut hot: Option<String> = None;
        let mut hot_marker: Option<(&'static str, String)> = None;
        let mut draggable_hot = false;
        let mut dragging = false;
        let mut taken = false;
        if self.pick.is_none() {
            for s in self.shapes.iter().filter(|s| s.visible) {
                let (at, draggable, clickable, is_marker) = match &s.kind {
                    Kind::Marker {
                        at,
                        draggable,
                        clickable,
                        ..
                    } => (*at, *draggable, *clickable, true),
                    Kind::Button { at, disabled, .. } if !disabled => (*at, false, true, false),
                    _ => continue,
                };
                let Some(on_screen) = project(at) else { continue };
                let area = match &s.kind {
                    Kind::Marker { size, .. } => shapes::marker_rect(on_screen, *size),
                    Kind::Button { text, size, .. } => shapes::button_rect(ui, on_screen, text, *size),
                    _ => continue,
                };
                let id = ui.scope_id().with(("plugin-shape", s.owner, &s.key));
                let active_drag = ui.ctx().dragged_id() == Some(id);
                if !(draggable || clickable) || (!active_drag && !rect.intersects(area)) {
                    continue;
                }
                let sense = if draggable {
                    egui::Sense::click_and_drag()
                } else {
                    egui::Sense::click()
                };
                let h = ui.interact(area, id, sense);
                let grab_id = id.with("grab");
                if h.hovered() {
                    hot = Some(s.key.clone());
                    if is_marker {
                        hot_marker = Some((s.owner, s.key.clone()));
                    }
                    if draggable {
                        draggable_hot = true;
                    }
                    ui.ctx().set_cursor_icon(if h.dragged() {
                        egui::CursorIcon::Grabbing
                    } else if draggable {
                        egui::CursorIcon::Grab
                    } else {
                        egui::CursorIcon::PointingHand
                    });
                }
                if h.drag_started() {
                    if let Some(q) = h.interact_pointer_pos() {
                        ui.ctx().data_mut(|d| d.insert_temp(grab_id, on_screen - q));
                    }
                    dragging = true;
                    taken = true;
                }
                if h.dragged() {
                    let off: egui::Vec2 = ui.ctx().data(|d| d.get_temp(grab_id)).unwrap_or(egui::Vec2::ZERO);
                    if let Some(c) = h.interact_pointer_pos().and_then(|q| unproject(q + off)) {
                        self.events.push((s.owner, MapEvent::Drag(s.key.clone(), c)));
                    }
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    dragging = true;
                    taken = true;
                }
                if h.drag_stopped() {
                    // Let go over the sky: the marker stays where the last drag put it.
                    let off: egui::Vec2 = ui.ctx().data_mut(|d| d.get_temp(grab_id)).unwrap_or(egui::Vec2::ZERO);
                    ui.ctx().data_mut(|d| d.remove::<egui::Vec2>(grab_id));
                    let end = h
                        .interact_pointer_pos()
                        .or_else(|| ui.input(|i| i.pointer.latest_pos()))
                        .and_then(|q| unproject(q + off))
                        .unwrap_or(at);
                    self.events.push((s.owner, MapEvent::DragEnd(s.key.clone(), end)));
                    taken = true;
                } else if h.clicked() {
                    self.events.push((s.owner, MapEvent::Click(s.key.clone())));
                    if h.double_clicked() {
                        self.events.push((s.owner, MapEvent::DoubleClick(s.key.clone())));
                    }
                    taken = true;
                }
            }
        }
        self.hovering = hot.is_some();
        self.draggable_hot = draggable_hot;
        self.dragging = dragging;
        self.hot_marker = hot_marker;
        shapes::paint_marks(ui, &ui.painter_at(rect), project, &self.shapes, hot.as_deref());
        if let Some(owner) = self.pick {
            if ui.rect_contains_pointer(rect) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            }
            let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
            if secondary_clicked || escape {
                self.pick = None;
                self.events.push((owner, MapEvent::PickCancelled));
                taken = true;
            } else if let (false, Some(c)) = (taken, clicked.and_then(unproject)) {
                self.pick = None;
                self.events.push((owner, MapEvent::Picked(c)));
                taken = true;
            }
        }
        taken
    }
}

fn to_screen(projector: &Projector, _rect: Rect, p: [f64; 2]) -> Pos2 {
    let v = projector.project(walkers::lon_lat(p[0], p[1]));
    v.to_pos2().clamp(Pos2::new(-1e6, -1e6), Pos2::new(1e6, 1e6))
}

#[cfg(test)]
mod tests {
    use eframe::egui::{self, Pos2, Rect, Vec2};

    use super::*;
    use crate::plugins::shapes::{ShapeSet, Style};

    #[test]
    fn a_double_click_on_a_marker_is_said_after_the_clicks() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        crate::ui::fonts::install(&ctx);
        let mut set = ShapeSet::new("map-entities");
        set.marker(
            "e1-m",
            [11.0, 48.0],
            "file",
            "",
            "",
            Style::default(),
            None,
            false,
            false,
            true,
        );
        let mut layer = Layer::default();
        layer.set(set.shapes().to_vec());
        let at = Pos2::new(300.0, 200.0);
        let mut time = 0.0;
        let mut frame = |layer: &mut Layer, events: Vec<egui::Event>| {
            time += 1.0 / 60.0;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 400.0))),
                time: Some(time),
                events,
                ..egui::RawInput::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let rect = ui.max_rect();
                layer.marks_with(ui, rect, &|_| Some(at), &|_| Some([11.0, 48.0]), None, false);
            });
            out.textures_delta.set.clear();
            out.textures_delta.free.clear();
        };
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut layer, vec![egui::Event::PointerMoved(at)]);
        frame(&mut layer, Vec::new());
        assert!(layer.hovering(), "the map must know before the second press");
        for _ in 0..2 {
            frame(&mut layer, vec![button(true)]);
            frame(&mut layer, vec![button(false)]);
        }
        let said: Vec<MapEvent> = layer.take_events().into_iter().map(|(_, e)| e).collect();
        let click = MapEvent::Click("e1-m".into());
        assert_eq!(said, [click.clone(), click, MapEvent::DoubleClick("e1-m".into())]);
        frame(&mut layer, vec![egui::Event::PointerMoved(Pos2::new(20.0, 20.0))]);
        frame(&mut layer, Vec::new());
        assert!(!layer.hovering());
    }

    #[test]
    fn draggable_marker_suppresses_map_pan_and_delete_key_removes_selected_or_hovered() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        crate::ui::fonts::install(&ctx);
        let mut set = ShapeSet::new("map-entities");
        set.marker(
            "e1-m",
            [11.0, 48.0],
            "tree",
            "",
            "",
            Style::default(),
            None,
            true,
            true,
            true,
        );
        let mut layer = Layer::default();
        layer.set(set.shapes().to_vec());
        let at = Pos2::new(300.0, 200.0);
        let mut time = 0.0;
        let mut frame = |layer: &mut Layer, events: Vec<egui::Event>, delete_check: bool| {
            time += 1.0 / 60.0;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 400.0))),
                time: Some(time),
                events,
                ..egui::RawInput::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let rect = ui.max_rect();
                layer.marks_with(
                    ui,
                    rect,
                    &|_| Some(at),
                    &|p| Some([f64::from(p.x), f64::from(p.y)]),
                    None,
                    false,
                );
                if delete_check {
                    layer.handle_delete_key(ui);
                }
            });
            out.textures_delta.clear();
        };
        frame(&mut layer, vec![egui::Event::PointerMoved(at)], false);
        frame(&mut layer, Vec::new(), false);
        assert!(layer.suppress_map_pan());

        frame(
            &mut layer,
            vec![egui::Event::Key {
                key: egui::Key::Delete,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            true,
        );
        assert_eq!(
            layer.take_events(),
            vec![("map-entities", MapEvent::Delete("e1-m".into()))]
        );
    }

    #[test]
    fn pick_mode_ignores_marker_clicks_and_cancel_pick_notifies() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        crate::ui::fonts::install(&ctx);
        let mut set = ShapeSet::new("tak");
        set.marker(
            "m1",
            [11.0, 48.0],
            "map-pin",
            "",
            "",
            Style::default(),
            None,
            false,
            false,
            true,
        );
        let mut layer = Layer::default();
        layer.set(set.shapes().to_vec());
        layer.pick = Some("tak");
        let at = Pos2::new(300.0, 200.0);
        let mut time = 0.0;
        let mut run = |layer: &mut Layer, clicked: Option<Pos2>, events: Vec<egui::Event>| {
            time += 1.0 / 60.0;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 400.0))),
                time: Some(time),
                events,
                ..egui::RawInput::default()
            };
            let mut taken = false;
            let mut out = ctx.run_ui(raw, |ui| {
                let rect = ui.max_rect();
                taken = layer.marks_with(
                    ui,
                    rect,
                    &|_| Some(at),
                    &|p| Some([f64::from(p.x), f64::from(p.y)]),
                    clicked,
                    false,
                );
            });
            out.textures_delta.clear();
            taken
        };
        assert!(run(&mut layer, Some(at), vec![]));
        assert_eq!(
            layer.take_events(),
            vec![("tak", MapEvent::Picked([300.0, 200.0]))],
            "clicking on top of an existing marker still places the picked point"
        );
        layer.pick = Some("tak");
        layer.cancel_pick();
        assert!(layer.pick.is_none());
        assert_eq!(layer.take_events(), vec![("tak", MapEvent::PickCancelled)]);
    }

    #[test]
    fn deselect_notifies_owners_with_selected_markers_once() {
        let mut set = ShapeSet::new("map-entities");
        set.marker(
            "e1-m",
            [11.0, 48.0],
            "tree",
            "",
            "",
            Style::default(),
            None,
            true,
            true,
            true,
        );
        set.marker(
            "e2-m",
            [11.01, 48.01],
            "tree",
            "",
            "",
            Style::default(),
            None,
            true,
            true,
            true,
        );
        let mut layer = Layer::default();
        assert!(!layer.deselect());
        layer.set(set.shapes().to_vec());
        assert!(layer.deselect());
        assert_eq!(layer.take_events(), vec![("map-entities", MapEvent::Deselect)]);
    }
}
