//! The flown tracks of several logs over each other: as a chart in metres, or
//! over imagery. Each log's track is measured from an origin of its own, so
//! they are put on the globe first and measured from one common origin after.

use eframe::egui::{self, Color32, Pos2, Rect, Vec2};

use super::compare::{Diagram, Log};
use super::plot::{self, Extras, Plot, PlotState, Series};
use super::trackmap::{self, Imagery, Path, TrackMap};
use crate::i18n::{tr, tr_fmt};
use crate::net::http::Server;
use crate::ui::card::{self, Look};
use crate::ui::form::{self, Form};
use crate::ui::segmented::{self, Segment};
use crate::ui::style::{self, Weight};

/// How a ground track is shown.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum View {
    #[default]
    Chart,
    Satellite,
    /// Over imagery, in the colours of the speed flown.
    Speed,
}

/// Starts further apart than this many times the longest track say nothing
/// about each other on one chart.
const FAR: f64 = 10.0;

/// The track card of the comparison.
#[derive(Default)]
pub struct Tracks {
    satellite: bool,
    /// Every track from one start point; `None` until the operator decides.
    one_start: Option<bool>,
    pub drawn: Option<Diagram>,
    paths: Vec<Path>,
    placed: bool,
    far: bool,
    missing: Vec<String>,
    state: PlotState,
    map: Option<TrackMap>,
}

/// The track a log flew: what the estimator said, else the GPS.
fn flown<'a>(log: &Log<'a>) -> Option<(&'a Plot, &'a Series)> {
    let plot = log.data.plots.iter().find(|p| p.equal)?;
    let named = |start: &str| plot.series.iter().find(|s| !s.markers && s.name.starts_with(start));
    let series = named("Estimated").or_else(|| named("GPS"))?;
    let finite = |s: &Series| s.x.iter().zip(&s.y).any(|(x, y)| x.is_finite() && y.is_finite());
    finite(series).then_some((plot, series))
}

/// Every log's track on the globe, in the colour of its log.
pub fn paths(logs: &[Log<'_>]) -> Vec<Path> {
    logs.iter()
        .filter_map(|log| {
            let (plot, s) = flown(log)?;
            let origin = plot.origin.filter(|_| trackmap::mappable(plot))?;
            let points = s.x.iter().zip(&s.y);
            Some(Path {
                name: log.label.to_string(),
                slot: log.slot,
                coords: points
                    .filter_map(|(e, n)| trackmap::to_lng_lat(origin, *e, *n))
                    .collect(),
                points: false,
            })
        })
        .collect()
}

/// Whether the tracks are too far apart, or not placed well enough, to be
/// drawn where they were flown.
fn apart(logs: &[Log<'_>], paths: &[Path]) -> bool {
    let tracks = logs.iter().filter(|l| flown(l).is_some()).count();
    let Some(origin) = paths.first().and_then(|p| p.coords.first()).filter(|_| paths.len() > 1) else {
        return tracks > 1;
    };
    let origin = (origin.1, origin.0);
    let length = |a: (f64, f64)| a.0.hypot(a.1);
    let mut size = 1.0f64;
    let mut away = 0.0f64;
    for p in paths {
        let Some(first) = p.coords.first() else { continue };
        away = away.max(length(trackmap::to_local(origin, first.0, first.1)));
        let own = (first.1, first.0);
        for (lng, lat) in &p.coords {
            size = size.max(length(trackmap::to_local(own, *lng, *lat)));
        }
    }
    away > FAR * size
}

/// The tracks as one chart, and the logs that could not be placed on it.
pub fn overlay(logs: &[Log<'_>], paths: &[Path], one_start: bool) -> (Option<Diagram>, Vec<String>) {
    let origin = paths.first().and_then(|p| p.coords.first()).map(|c| (c.1, c.0));
    let (mut series, mut slots, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    for log in logs {
        let placed = paths.iter().find(|p| p.slot == log.slot);
        let points: Option<Vec<(f64, f64)>> = if one_start {
            flown(log).and_then(|(_, s)| {
                let mut points = s.x.iter().copied().zip(s.y.iter().copied());
                let start = points.clone().find(|p| p.0.is_finite() && p.1.is_finite())?;
                Some(points.by_ref().map(|p| (p.0 - start.0, p.1 - start.1)).collect())
            })
        } else {
            placed.zip(origin).map(|(p, o)| {
                let local = |c: &(f64, f64)| trackmap::to_local(o, c.0, c.1);
                p.coords.iter().map(local).collect()
            })
        };
        let Some(points) = points else {
            missing.push(log.label.to_string());
            continue;
        };
        let (x, y) = points.into_iter().unzip();
        slots.push(log.slot);
        series.push(Series {
            name: log.label.to_string(),
            x,
            y,
            markers: false,
            step: false,
            speed: Vec::new(),
        });
    }
    let diagram = (!series.is_empty()).then(|| Diagram {
        plot: Plot {
            title: "Flight paths".into(),
            group: String::new(),
            unit: "m".into(),
            xlabel: "East (m)".into(),
            ylabel: "North (m)".into(),
            equal: true,
            threshold: None,
            note: String::new(),
            origin: None,
            series,
        },
        slots,
    });
    (diagram, missing)
}

impl Tracks {
    /// Lays the tracks out again after a log came or went.
    pub fn update(&mut self, logs: &[Log<'_>]) {
        let paths = paths(logs);
        if paths != self.paths {
            self.map = None;
            self.paths = paths;
        }
        self.far = apart(logs, &self.paths);
        let one_start = self.one_start.unwrap_or(self.far);
        self.placed = !one_start;
        (self.drawn, self.missing) = overlay(logs, &self.paths, one_start);
        self.state = PlotState::default();
    }

    /// Draws the card. Returns whether the tracks have to be laid out again.
    pub fn show(&mut self, ui: &mut egui::Ui, f: &mut Form, server: &Server, imagery: &Imagery, zoomed: bool) -> bool {
        let Some(d) = &self.drawn else {
            return false;
        };
        let slot = card::reserve(ui.painter());
        let top = f.y;
        let mut inner = Form::new(f.x + 19.0, top + 19.0, f.w - 38.0);
        let mut again = false;
        if self.paths.is_empty() {
            self.satellite = false;
            let (_, th) = form::head_title(ui, Pos2::new(inner.x, inner.y), &d.plot.title);
            inner.y += th + 8.0;
        } else {
            let view = if self.satellite { View::Satellite } else { View::Chart };
            if let Some(v) = head(ui, &mut inner, &d.plot.title, view, None, "comparetrack") {
                self.satellite = v == View::Satellite;
            }
        }
        let tall = 460.0f32.min(ui.ctx().content_rect().height() * 0.7);
        if self.satellite {
            let rect = inner.rect(tall);
            let (paths, far) = (&self.paths, self.far && self.paths.len() > 1);
            let map = self.map.get_or_insert_with(|| {
                let mut map = TrackMap::with_paths(ui.ctx(), server, imagery.sources, imagery.layer, paths.clone());
                if far {
                    // all of them at once would be dots on a map of the country
                    map.go_to(0);
                }
                map
            });
            if ui.is_rect_visible(rect) {
                map.show(ui, rect, usize::MAX, imagery.units);
            }
            inner.y = rect.bottom();
            if let Some(i) = key(ui, &mut inner, &map.key(), true) {
                map.go_to(i);
                ui.ctx().request_repaint();
            }
            if far {
                inner.skip(8.0);
                form::note(
                    ui,
                    &mut inner,
                    "These flights are far apart. Press a name to go to its path.",
                );
            }
        } else {
            let label = "Every path from one start point";
            let hint = "Off: where each was really flown.";
            if let Some(on) = form::switch(ui, &mut inner, "trackstart", label, hint, !self.placed) {
                self.one_start = Some(on);
                again = true;
            }
            inner.y += 8.0;
            let rect = inner.rect(tall);
            let colors: Vec<Color32> = d.slots.iter().map(|s| plot::series_color(*s)).collect();
            if ui.is_rect_visible(rect) {
                let extras = Extras {
                    colors: &colors,
                    ..Extras::default()
                };
                plot::show(ui, rect, &d.plot, &[], &mut self.state, "comparetrack", &extras);
            }
            inner.y = rect.bottom();
        }
        let placeless: Vec<&str> = if self.satellite {
            let on_map = |name: &str| self.paths.iter().any(|p| p.name == name);
            let drawn = d.plot.series.iter().map(|s| s.name.as_str()).filter(|n| !on_map(n));
            drawn.chain(self.missing.iter().map(String::as_str)).collect()
        } else {
            self.missing.iter().map(String::as_str).collect()
        };
        if !placeless.is_empty() {
            inner.skip(8.0);
            let text = if self.placed || self.satellite {
                "No global position in {logs}, so the path cannot be placed here."
            } else {
                "No flight path in {logs}."
            };
            form::note(ui, &mut inner, &tr_fmt(text, &[("logs", &placeless.join(", "))]));
        }
        if zoomed {
            inner.skip(8.0);
            form::note(ui, &mut inner, &tr("The paths always show the whole log."));
        }
        let r = Rect::from_min_max(Pos2::new(f.x, top), Pos2::new(f.x + f.w, inner.y + 19.0));
        card::fill(ui.painter(), slot, r, Look::Page);
        f.y = r.bottom() + 12.0;
        again
    }
}

/// A track's title with the Chart and Satellite switch at its right, or under
/// it where there is no room. `speed` adds the Speed view, and says whether the
/// log knows the speeds it needs. Returns the view pressed.
pub fn head(
    ui: &mut egui::Ui,
    inner: &mut Form,
    title: &str,
    view: View,
    speed: Option<bool>,
    id: &str,
) -> Option<View> {
    let mut views = vec![View::Chart, View::Satellite];
    let mut segs = vec![
        Segment::new("Chart").icon("chart-spline"),
        Segment::new("Satellite").icon("satellite"),
    ];
    if let Some(known) = speed {
        let hint = if known {
            "The path in the colours of the speed flown. Point at it to read the speed."
        } else {
            "This log does not say how fast the aircraft was along its path."
        };
        views.push(View::Speed);
        segs.push(Segment::new("Speed").icon("gauge").enabled(known).hint(hint));
    }
    let seg_w = segmented::width(ui, &segs, &segmented::Opts::FILTER);
    let g = style::galley(ui, &tr(title).to_uppercase(), 13.0, Weight::W600, style::text_2(), 0.6);
    let (tw, th) = (g.size().x, g.size().y + 9.0);
    let seg_h = 3.0 * 2.0 + 2.0 + 5.0 * 2.0 + 11.0 * 1.21;
    let wraps = tw + 12.0 + seg_w > inner.w;
    let row_h = if wraps { th } else { th.max(seg_h) };
    form::head_title(ui, Pos2::new(inner.x, inner.y + (row_h - th) / 2.0), title);
    let (at, used) = if wraps {
        (Pos2::new(inner.x, inner.y + th + 12.0), th + 12.0 + seg_h)
    } else {
        let at = Pos2::new(inner.x + inner.w - seg_w, inner.y + (row_h - seg_h) / 2.0);
        (at, row_h)
    };
    let opts = segmented::Opts::FILTER;
    let selected = views.iter().position(|v| *v == view).unwrap_or(0);
    let (_, pressed) = segmented::show(ui, at, &segs, selected, id, opts);
    inner.y += used + 8.0;
    pressed.and_then(|n| views.get(n).copied())
}

/// The key under a track map: a colour and a name per path. Returns the name
/// pressed, where a press means something.
pub fn key(ui: &mut egui::Ui, inner: &mut Form, names: &[(usize, &str)], press: bool) -> Option<usize> {
    if names.is_empty() {
        return None;
    }
    let mut pressed = None;
    inner.skip(8.0);
    let (mut kx, mut ky) = (inner.x, inner.y);
    let mut line_h = 0.0f32;
    for (i, (slot, name)) in names.iter().enumerate() {
        let g = style::galley(ui, name, 11.0, Weight::W400, style::text_2(), 0.0);
        let w = 8.0 + 5.0 + g.size().x;
        if kx > inner.x && kx + w > inner.x + inner.w {
            kx = inner.x;
            ky += line_h + 4.0;
        }
        line_h = g.size().y;
        let dot = Rect::from_min_size(Pos2::new(kx, ky + (line_h - 8.0) / 2.0), Vec2::splat(8.0));
        ui.painter().rect_filled(dot, 2, plot::series_color(*slot));
        let mut ink = style::text_2();
        if press {
            let r = Rect::from_min_size(Pos2::new(kx, ky), Vec2::new(w, line_h)).expand(3.0);
            let resp = ui.interact(r, ui.scope_id().with(("trackkey", i)), egui::Sense::click());
            if resp.hovered() {
                ink = style::text_1();
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                pressed = Some(i);
            }
        }
        ui.painter()
            .galley_with_override_text_color(Pos2::new(kx + 13.0, ky), g, ink);
        kx += w + 14.0;
    }
    inner.y = ky + line_h;
    pressed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::compare::tests::log;
    use crate::analysis::review::ReviewData;
    use crate::analysis::signals::{tests::details, Details};
    use serde_json::{json, Value};

    fn flight(origin: Value, start: f64) -> ReviewData {
        ReviewData::from_json(
            &json!({"plots": [{"title": "Ground track", "equal": true, "xlabel": "East (m)",
            "origin": origin, "series": [
                {"name": "GPS (projected)", "x": [7, 8], "y": [7, 8]},
                {"name": "Estimated", "x": [start, start + 100.0], "y": [0, 50]}]}]}),
        )
    }

    #[test]
    fn tracks_of_different_origins_are_drawn_where_they_were_flown() {
        let d = Details::from_json(&details("PX4", "log"));
        // the second log's origin lies 200 m north of the first
        let north = trackmap::to_lng_lat((47.0, 8.0), 0.0, 200.0).unwrap();
        let a = flight(json!({"lat": 47.0, "lon": 8.0}), 0.0);
        let b = flight(json!({"lat": north.1, "lon": north.0}), 10.0);
        let logs = [log(&a, &d, 0, 0.0), log(&b, &d, 1, 0.0)];
        let paths = paths(&logs);
        assert!(!apart(&logs, &paths));
        let drawn = overlay(&logs, &paths, false).0.unwrap();
        let s = &drawn.plot.series[1];
        assert!((s.x[0] - 10.0).abs() < 0.01 && (s.y[0] - 200.0).abs() < 0.01, "{s:?}");
        assert!((s.x[1] - 110.0).abs() < 0.01 && (s.y[1] - 250.0).abs() < 0.01, "{s:?}");
        let same = overlay(&logs, &paths, true).0.unwrap();
        assert_eq!(same.plot.series[0].x, same.plot.series[1].x);
        assert_eq!(same.plot.series[1].x, [0.0, 100.0]);
    }

    #[test]
    fn far_or_placeless_flights_start_at_one_point() {
        let d = Details::from_json(&details("PX4", "log"));
        let a = flight(json!({"lat": 47.0, "lon": 8.0}), 0.0);
        let far = flight(json!({"lat": 48.0, "lon": 11.0}), 0.0);
        let indoors = flight(Value::Null, 0.0);
        let pair = [log(&a, &d, 0, 0.0), log(&far, &d, 1, 0.0)];
        assert!(apart(&pair, &paths(&pair)));
        let pair = [log(&a, &d, 0, 0.0), log(&indoors, &d, 1, 0.0)];
        assert!(apart(&pair, &paths(&pair)));
        let (drawn, missing) = overlay(&pair, &paths(&pair), false);
        assert_eq!((drawn.unwrap().slots, missing.len()), (vec![0], 1));
        assert_eq!(overlay(&pair, &paths(&pair), true).0.unwrap().slots, [0, 1]);
    }

    #[test]
    fn a_log_without_a_track_is_named() {
        let d = Details::from_json(&details("PX4", "log"));
        let empty = ReviewData::from_json(&Value::Null);
        let logs = [log(&empty, &d, 0, 0.0)];
        let (drawn, missing) = overlay(&logs, &paths(&logs), true);
        assert!(drawn.is_none());
        assert_eq!(missing, ["log"]);
    }
}
