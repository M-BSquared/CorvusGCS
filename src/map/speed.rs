//! The flown track coloured by speed once the flight is over: green where the
//! aircraft was slowest, through amber to red where it was fastest, on the scale of that one flight. Pointing at the line reads the
//! speed (and the height) flown there.

use eframe::egui::{self, Color32, Pos2, Shape, Stroke, Vec2};

use crate::data::track::Point;
use crate::data::units::Units;
use crate::ui::card::{self, Look};
use crate::ui::style;

/// Slow to fast: three calm stops, so the line reads as one scale and not
/// as a rainbow over the imagery.
const STOPS: [(u8, u8, u8); 3] = [(0x3F, 0xB9, 0x6B), (0xF0, 0xB4, 0x29), (0xE0, 0x4A, 0x3F)];
/// Colours a line is cut into: few shapes, steps too small to see.
const BUCKETS: usize = 32;
/// A scale narrower than this would paint a steady flight's noise in every colour.
const MIN_SPAN_MS: f64 = 1.0;
/// How far from the line the pointer still reads it, in points.
const HOVER_PX: f32 = 10.0;

/// The colour of `t`, 0 the slowest and 1 the fastest.
pub fn color(t: f32) -> Color32 {
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    let x = t * (STOPS.len() - 1) as f32;
    let i = (x.floor() as usize).min(STOPS.len() - 2);
    let f = x - i as f32;
    let (a, b) = (STOPS[i], STOPS[i + 1]);
    let mix = |p: u8, q: u8| (f32::from(p) + (f32::from(q) - f32::from(p)) * f).round() as u8;
    Color32::from_rgb(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// The slowest and fastest speed of a flight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scale {
    pub lo: f64,
    pub hi: f64,
}

impl Scale {
    /// None for a flight without speeds, which keeps its usual colour.
    pub fn of(flight: &[Point]) -> Option<Scale> {
        let mut speeds = flight.iter().filter_map(|p| p.speed).filter(|s| s.is_finite());
        let first = speeds.next()?;
        let (lo, hi) = speeds.fold((first, first), |(lo, hi), s| (lo.min(s), hi.max(s)));
        if hi - lo >= MIN_SPAN_MS {
            return Some(Scale { lo, hi });
        }
        let lo = (lo - (MIN_SPAN_MS - (hi - lo)) / 2.0).max(0.0);
        Some(Scale {
            lo,
            hi: lo + MIN_SPAN_MS,
        })
    }

    /// Where `speed` sits between the slowest and the fastest.
    pub fn at(&self, speed: f64) -> f32 {
        ((speed - self.lo) / (self.hi - self.lo)).clamp(0.0, 1.0) as f32
    }
}

/// The drawn line: each point on screen and its speed.
pub struct Line<'a> {
    pub pts: Vec<Pos2>,
    pub flight: &'a [Point],
    pub scale: Scale,
}

/// Paints the line: a dark casing, then the colours of its speed.
pub fn paint(painter: &egui::Painter, line: &Line<'_>) {
    let pts = &line.pts;
    if pts.len() < 2 {
        return;
    }
    painter.add(Shape::line(
        pts.clone(),
        Stroke::new(6.0, Color32::from_black_alpha(150)),
    ));
    for (tone, run) in runs(line.flight, line.scale) {
        if let Some(run) = pts.get(run) {
            painter.add(Shape::line(run.to_vec(), Stroke::new(3.2, tone)));
        }
    }
    let ends = [(pts[0], 0), (pts[pts.len() - 1], pts.len() - 1)];
    for (p, i) in ends {
        let s = line.flight.get(i).and_then(|p| p.speed).unwrap_or(line.scale.lo);
        painter.circle_filled(p, 1.6, color(line.scale.at(s)));
    }
}

/// The flight cut where its colour changes: each stretch's colour and its
/// points. The last point of one stretch is the first of the next.
pub fn runs(flight: &[Point], scale: Scale) -> Vec<(Color32, std::ops::Range<usize>)> {
    let bucket = |i: usize| -> usize {
        let s = match (flight[i].speed, flight[i + 1].speed) {
            (Some(a), Some(b)) => (a + b) / 2.0,
            (Some(s), None) | (None, Some(s)) => s,
            (None, None) => scale.lo,
        };
        ((scale.at(s) * BUCKETS as f32) as usize).min(BUCKETS - 1)
    };
    let tone = |b: usize| color((b as f32 + 0.5) / BUCKETS as f32);
    let mut out = Vec::new();
    let mut start = 0;
    let segments = flight.len().saturating_sub(1);
    for i in 0..segments {
        if i + 1 == segments || bucket(i + 1) != bucket(i) {
            out.push((tone(bucket(i)), start..i + 2));
            start = i + 1;
        }
    }
    out
}

/// The place on the line nearest to `q`, within reach of the pointer: where
/// it is on screen and the point flown there, its speed and height
/// interpolated along the segment.
pub fn nearest(line: &Line<'_>, q: Pos2) -> Option<(Pos2, Point)> {
    let mut best: Option<(f32, Pos2, Point)> = None;
    for (i, w) in line.pts.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        let ab = b - a;
        let len2 = ab.length_sq();
        let t = if len2 > 0.0 {
            ((q - a).dot(ab) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let on = a + ab * t;
        let d = on.distance(q);
        if d > HOVER_PX || best.as_ref().is_some_and(|(bd, _, _)| d >= *bd) {
            continue;
        }
        let (Some(pa), Some(pb)) = (line.flight.get(i), line.flight.get(i + 1)) else {
            continue;
        };
        let t = f64::from(t);
        let lerp = |x: Option<f64>, y: Option<f64>| match (x, y) {
            (Some(x), Some(y)) => Some(x + (y - x) * t),
            (Some(v), None) | (None, Some(v)) => Some(v),
            (None, None) => None,
        };
        let p = Point {
            lng: pa.lng + (pb.lng - pa.lng) * t,
            lat: pa.lat + (pb.lat - pa.lat) * t,
            alt: lerp(pa.alt, pb.alt),
            speed: lerp(pa.speed, pb.speed),
        };
        best = Some((d, on, p));
    }
    best.and_then(|(_, on, p)| p.speed.map(|_| (on, p)))
}

/// The colours from slowest to fastest, left to right.
fn paint_bar(painter: &egui::Painter, bar: egui::Rect) {
    const STEPS: usize = 24;
    for i in 0..STEPS {
        let a = i as f32 / STEPS as f32;
        let b = (i + 1) as f32 / STEPS as f32;
        let r = egui::Rect::from_min_max(
            Pos2::new(bar.left() + a * bar.width(), bar.top()),
            Pos2::new(bar.left() + b * bar.width(), bar.bottom()),
        );
        painter.rect_filled(r, 0, color((a + b) / 2.0));
    }
}

/// The key of a line in the colours of its speed: the slowest, the colours
/// and the fastest, and what they are. Returns its height.
pub fn key(ui: &egui::Ui, at: Pos2, scale: Scale, units: &Units) -> f32 {
    let ink = style::text_2();
    let text = |t: &str| style::galley(ui, t, 11.0, style::Weight::W400, ink, 0.0);
    let title = text("Speed over ground");
    let lo = text(&units.format_speed(scale.lo, 1, false, true));
    let hi = text(&units.format_speed(scale.hi, 1, false, false));
    let h = title.size().y;
    let mut x = at.x + title.size().x + 12.0;
    let painter = ui.painter();
    painter.galley(at, title, ink);
    let lo_w = lo.size().x;
    painter.galley(Pos2::new(x, at.y), lo, ink);
    x += lo_w + 6.0;
    let bar = egui::Rect::from_min_size(Pos2::new(x, at.y + (h - 6.0) / 2.0), Vec2::new(140.0, 6.0));
    paint_bar(painter, bar);
    painter.galley(Pos2::new(bar.right() + 6.0, at.y), hi, ink);
    h
}

/// The readout beside the pointer: the speed flown there, the height, and
/// where that speed sits between the slowest and fastest of the flight.
pub fn paint_readout(painter: &egui::Painter, at: Pos2, p: &Point, scale: Scale, units: &Units) {
    let Some(speed) = p.speed else { return };
    let tone = color(scale.at(speed));
    painter.circle_filled(at, 6.0, Color32::WHITE);
    painter.circle_filled(at, 4.4, tone);
    let value = painter.layout_no_wrap(
        units.format_speed(speed, 1, false, false),
        style::font(13.0, style::Weight::W600),
        style::text_1(),
    );
    let height = p.alt.map(|a| {
        painter.layout_no_wrap(
            crate::i18n::tr_fmt(
                "{a} above home",
                &[("a", &units.format_length(a, usize::from(a.abs() < 10.0), false, false))],
            ),
            style::font(11.0, style::Weight::W500),
            style::text_2(),
        )
    });
    let lo = painter.layout_no_wrap(
        units.format_speed(scale.lo, 1, false, true),
        style::font(10.0, style::Weight::W500),
        style::text_2(),
    );
    let hi = painter.layout_no_wrap(
        units.format_speed(scale.hi, 1, false, false),
        style::font(10.0, style::Weight::W500),
        style::text_2(),
    );
    const BAR_W: f32 = 96.0;
    const BAR_H: f32 = 5.0;
    let pad = 9.0;
    let scale_w = lo.size().x + 6.0 + BAR_W + 6.0 + hi.size().x;
    let w = value
        .size()
        .x
        .max(height.as_ref().map_or(0.0, |h| h.size().x))
        .max(scale_w)
        + 2.0 * pad;
    let h =
        pad + value.size().y + height.as_ref().map_or(0.0, |g| 2.0 + g.size().y) + 6.0 + lo.size().y.max(BAR_H) + pad;
    let clip = painter.clip_rect();
    let mut min = at + Vec2::new(14.0, -h - 10.0);
    if min.x + w > clip.right() - 4.0 {
        min.x = at.x - 14.0 - w;
    }
    if min.y < clip.top() + 4.0 {
        min.y = at.y + 14.0;
    }
    let chip = egui::Rect::from_min_size(min, Vec2::new(w, h));
    card::paint(
        painter,
        chip,
        Look::custom(style::glass(0.9), style::tint(0.1), style::RADIUS_BTN),
    );
    let mut y = chip.top() + pad;
    let x = chip.left() + pad;
    let vh = value.size().y;
    painter.galley(Pos2::new(x, y), value, style::text_1());
    y += vh;
    if let Some(g) = height {
        y += 2.0;
        let gh = g.size().y;
        painter.galley(Pos2::new(x, y), g, style::text_2());
        y += gh;
    }
    y += 6.0;
    let row = lo.size().y.max(BAR_H);
    let lw = lo.size().x;
    painter.galley(Pos2::new(x, y + (row - lo.size().y) / 2.0), lo, style::text_2());
    let bar = egui::Rect::from_min_size(
        Pos2::new(x + lw + 6.0, y + (row - BAR_H) / 2.0),
        Vec2::new(BAR_W, BAR_H),
    );
    paint_bar(painter, bar);
    let tick = bar.left() + scale.at(speed) * BAR_W;
    painter.line_segment(
        [Pos2::new(tick, bar.top() - 2.5), Pos2::new(tick, bar.bottom() + 2.5)],
        Stroke::new(2.0, style::text_1()),
    );
    painter.galley(
        Pos2::new(bar.right() + 6.0, y + (row - hi.size().y) / 2.0),
        hi,
        style::text_2(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(lng: f64, speed: Option<f64>) -> Point {
        Point {
            lng,
            lat: 48.0,
            alt: Some(20.0),
            speed,
        }
    }

    #[test]
    fn slow_is_green_and_fast_is_red() {
        assert_eq!(color(0.0), Color32::from_rgb(0x3F, 0xB9, 0x6B));
        assert_eq!(color(0.5), Color32::from_rgb(0xF0, 0xB4, 0x29));
        assert_eq!(color(1.0), Color32::from_rgb(0xE0, 0x4A, 0x3F));
        assert_eq!(color(f32::NAN), color(0.0));
        assert_eq!(color(7.0), color(1.0));
    }

    #[test]
    fn the_scale_is_the_flight_and_never_too_narrow() {
        let flight = [p(0.0, Some(2.0)), p(1.0, None), p(2.0, Some(14.0))];
        let s = Scale::of(&flight).expect("speeds");
        assert_eq!((s.lo, s.hi), (2.0, 14.0));
        assert_eq!(s.at(8.0), 0.5);
        assert_eq!(s.at(99.0), 1.0);
        let steady = Scale::of(&[p(0.0, Some(5.0)), p(1.0, Some(5.2))]).expect("speeds");
        assert!((steady.hi - steady.lo - MIN_SPAN_MS).abs() < 1e-9);
        let still = Scale::of(&[p(0.0, Some(0.0)), p(1.0, Some(0.1))]).expect("speeds");
        assert_eq!(still.lo, 0.0);
        assert!(Scale::of(&[p(0.0, None), p(1.0, None)]).is_none());
    }

    #[test]
    fn a_line_is_cut_where_its_colour_changes_and_nowhere_open() {
        let speeds = [1.0, 1.0, 1.0, 9.0, 9.0, 1.0];
        let flight: Vec<Point> = speeds.iter().enumerate().map(|(i, s)| p(i as f64, Some(*s))).collect();
        let runs = runs(&flight, Scale::of(&flight).expect("speeds"));
        let ranges: Vec<_> = runs.iter().map(|r| r.1.clone()).collect();
        assert_eq!(ranges, [0..3, 2..4, 3..5, 4..6]);
        assert_eq!(runs[1].0, runs[3].0);
        assert!(super::runs(&flight[..1], Scale { lo: 0.0, hi: 1.0 }).is_empty());
    }

    #[test]
    fn pointing_at_the_line_reads_the_speed_between_its_points() {
        let flight = vec![p(0.0, Some(4.0)), p(1.0, Some(12.0))];
        let line = Line {
            pts: vec![Pos2::new(0.0, 0.0), Pos2::new(100.0, 0.0)],
            scale: Scale::of(&flight).expect("speeds"),
            flight: &flight,
        };
        let (on, hit) = nearest(&line, Pos2::new(25.0, 6.0)).expect("near the line");
        assert_eq!(on, Pos2::new(25.0, 0.0));
        assert!((hit.speed.unwrap_or(0.0) - 6.0).abs() < 1e-9);
        assert_eq!(hit.alt, Some(20.0));
        assert!(nearest(&line, Pos2::new(50.0, 30.0)).is_none(), "too far off");
    }
}
