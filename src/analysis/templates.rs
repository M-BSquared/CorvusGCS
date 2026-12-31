//! The templates of the Plot and Compare views: signals under a name, with what
//! they are for and the part of the flight they are looked at in. Both views
//! share one list, and an AI client adds to it over MCP.

use std::time::Duration;

use eframe::egui::{self, Pos2, Rect, Vec2};
use serde_json::{json, Value};

use super::signals::Details;
use crate::i18n::{tr, tr_fmt};
use crate::net::bg::Pending;
use crate::net::http::{self, Server};
use crate::ui::field::TextField;
use crate::ui::form::{self, Form};
use crate::ui::kit::{self, Button, Choice, Variant};
use crate::ui::modal;
use crate::ui::style;

/// Seconds counted from a moment of the flight.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub from: f64,
    pub to: f64,
    pub around: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Template {
    pub name: String,
    pub signals: Vec<String>,
    pub description: String,
    pub window: Option<Window>,
}

impl Template {
    fn from_json(t: &Value) -> Option<Template> {
        let text = |k: &str| t.get(k).and_then(Value::as_str).map(String::from);
        let window = t.get("window").and_then(|w| {
            Some(Window {
                from: w.get("from")?.as_f64()?,
                to: w.get("to")?.as_f64()?,
                around: w.get("around")?.as_str()?.to_string(),
            })
        });
        Some(Template {
            name: text("name")?,
            signals: t
                .get("signals")?
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            description: text("description").unwrap_or_default(),
            window,
        })
    }

    /// The part of this log the template shows, in its own seconds. An error
    /// says what the log does not have.
    pub fn range(&self, details: &Details) -> Result<Option<(f64, f64)>, String> {
        let Some(w) = &self.window else { return Ok(None) };
        match details.moments.get(&w.around) {
            Some(at) => Ok(Some((at + w.from, at + w.to))),
            None if w.around == "impact" => {
                Err(tr("This log shows no impact, so the whole flight is drawn.").into_owned())
            }
            None => Err(tr("This log has no such moment, so the whole flight is drawn.").into_owned()),
        }
    }
}

/// `shown` counted from the moment it is about: the impact when that is in it,
/// else takeoff, and the start of a log that has neither.
fn window_of(shown: (f64, f64), details: &Details) -> Window {
    let impact = details
        .moments
        .get("impact")
        .filter(|t| (shown.0..=shown.1).contains(*t));
    let (around, at) = match (impact, details.moments.get("takeoff")) {
        (Some(t), _) => ("impact", *t),
        (None, Some(t)) => ("takeoff", *t),
        (None, None) => ("start", details.moments.get("start").copied().unwrap_or(0.0)),
    };
    let tenth = |v: f64| (v * 10.0).round() / 10.0;
    Window {
        from: tenth(shown.0 - at),
        to: tenth(shown.1 - at),
        around: around.into(),
    }
}

/// A selection about to be saved.
struct Naming {
    name: String,
    description: String,
    signals: Vec<String>,
    window: Option<Window>,
    keep_time: bool,
    /// Signals of the template on screen this view cannot draw: they stay in it.
    undrawn: Vec<String>,
}

impl Naming {
    /// What is saved, `was` being the name of the template on screen.
    fn body(&self, was: &str) -> Value {
        let name = self.name.trim();
        let mut signals = self.signals.clone();
        if name == was {
            signals.extend(self.undrawn.iter().filter(|k| !self.signals.contains(k)).cloned());
        }
        let mut body = json!({"name": name, "signals": signals, "description": self.description.trim()});
        if let Some(t) = self.window.as_ref().filter(|_| self.keep_time) {
            body["window"] = json!({"from": t.from, "to": t.to, "around": t.around});
        }
        body
    }
}

#[derive(Default)]
pub struct Templates {
    pub list: Vec<Template>,
    load: Option<Pending<Result<Value, String>>>,
    read: bool,
    /// The one on screen.
    pub chosen: String,
    naming: Option<Naming>,
    pub error: String,
}

pub fn from_json(v: &Value) -> Vec<Template> {
    let all = v.get("templates").and_then(Value::as_array).into_iter().flatten();
    all.filter_map(Template::from_json).collect()
}

impl Templates {
    /// Has the list read again: somebody else changed it.
    pub fn stale(&mut self) {
        self.read = false;
    }

    /// Whether the operator is naming one.
    pub fn naming(&self) -> bool {
        self.naming.is_some()
    }

    pub fn poll(&mut self, ctx: &egui::Context, server: &Server) {
        if !self.read && self.load.is_none() {
            self.read = true;
            let server = server.clone();
            self.load = Some(Pending::spawn(ctx, move || {
                http::get_json(&server, "/api/logs/templates")
            }));
        }
        if let Some(answer) = self.load.as_ref().and_then(Pending::take) {
            self.load = None;
            match answer {
                Ok(v) => {
                    self.list = from_json(&v);
                    self.error.clear();
                    if self.list.iter().all(|t| t.name != self.chosen) {
                        self.chosen.clear();
                    }
                }
                Err(e) => self.error = e,
            }
        }
        if self.load.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn change(&mut self, ctx: &egui::Context, server: &Server, body: Value) {
        let server = server.clone();
        self.load = Some(Pending::spawn(ctx, move || {
            http::post_json(&server, "/api/logs/templates", &body)
        }));
    }

    /// The list and the button that deletes the chosen one, from `x` on in a
    /// row of height `h`. Returns where the row goes on, and what was picked.
    pub fn row(
        &mut self,
        ui: &mut egui::Ui,
        (mut x, y): (f32, f32),
        (w, h): (f32, f32),
        server: &Server,
        id: &'static str,
    ) -> (f32, Option<Template>) {
        if self.list.is_empty() {
            return (x, None);
        }
        let choices: Vec<Choice> = self
            .list
            .iter()
            .map(|t| Choice::new(t.name.clone(), t.name.clone()))
            .collect();
        let sel = Rect::from_min_size(Pos2::new(x, y), Vec2::new(200.0f32.min(w), h));
        let about = self.list.iter().find(|t| t.name == self.chosen);
        let about = about.map(|t| t.description.clone()).filter(|d| !d.is_empty());
        let picked = kit::select(
            ui,
            sel,
            &choices,
            &self.chosen,
            "Templates",
            false,
            about.as_deref().unwrap_or("Saved selections"),
            id,
        );
        x = sel.right() + 8.0;
        if !self.chosen.is_empty() {
            let r = Rect::from_min_size(Pos2::new(x, y + (h - 28.0) / 2.0), Vec2::splat(28.0));
            if kit::icon_btn(ui, r, "trash-2", "Delete this template", false, (id, "delete")) {
                let gone = std::mem::take(&mut self.chosen);
                self.change(ui.ctx(), server, json!({"remove": gone}));
            }
            x = r.right() + 8.0;
        }
        let found = picked.and_then(|name| self.list.iter().find(|t| t.name == name).cloned());
        if let Some(t) = &found {
            self.chosen = t.name.clone();
        }
        (x, found)
    }

    /// Asks for a name for `signals`; `shown` is the part of the flight on
    /// screen, in the seconds of the log `details` is of. Saved under the name
    /// it had, a template keeps what this view does not show: the signals not
    /// `drawable` in it, and its time while the whole flight is on screen.
    pub fn ask(
        &mut self,
        signals: Vec<String>,
        shown: Option<(f64, f64)>,
        details: &Details,
        drawable: impl Fn(&str) -> bool,
    ) {
        let old = self.list.iter().find(|t| t.name == self.chosen);
        let window = shown.map(|s| window_of(s, details));
        let window = window.or_else(|| old.and_then(|t| t.window.clone()));
        let undrawn = old.map_or(&[][..], |t| &t.signals).iter();
        self.naming = Some(Naming {
            name: self.chosen.clone(),
            description: old.map(|t| t.description.clone()).unwrap_or_default(),
            signals,
            keep_time: window.is_some() && old.is_none_or(|t| t.window.is_some()),
            window,
            undrawn: undrawn.filter(|k| !drawable(k)).cloned().collect(),
        });
    }

    pub fn dialog(&mut self, ctx: &egui::Context, server: &Server) {
        let Some(n) = self.naming.as_mut() else {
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
                let field = TextField::new(&mut n.name)
                    .hint("Name, for example Vibration check")
                    .show(ui, r, "templatename");
                if field.gained_focus() || !ui.memory(|m| m.focused().is_some()) {
                    field.request_focus();
                }
                f.y = r.bottom() + 8.0;
                let r = f.rect(form::control_h());
                TextField::new(&mut n.description)
                    .hint("What it is for (optional)")
                    .show(ui, r, "templateabout");
                f.y = r.bottom() + 10.0;
                if let Some(t) = &n.window {
                    let text = match t.around.as_str() {
                        "impact" => "{from} to {to} s from the impact",
                        "takeoff" => "{from} to {to} s from takeoff",
                        _ => "{from} to {to} s from the start of the log",
                    };
                    let (from, to) = (format!("{:.1}", t.from), format!("{:.1}", t.to));
                    let about = tr_fmt(text, &[("from", &from), ("to", &to)]);
                    if let Some(on) =
                        form::switch(ui, &mut f, "templatetime", "Keep the time shown", &about, n.keep_time)
                    {
                        n.keep_time = on;
                    }
                }
                f.y += 8.0;
                let named = !n.name.trim().is_empty();
                let buttons = vec![
                    Button::new("Cancel", Variant::Secondary),
                    Button::new("Save", Variant::Primary).enabled(named),
                ];
                let (hit, bottom) = modal::actions(ui, f.x, f.y, f.w, buttons);
                match hit {
                    Some(0) => cancel = true,
                    Some(1) => save = true,
                    _ => {}
                }
                bottom
            },
        );
        if save {
            let body = n.body(&self.chosen);
            self.chosen = n.name.trim().to_string();
            self.change(ctx, server, body);
        }
        if save || cancel || closed {
            self.naming = None;
        }
    }

    /// Draws what went wrong with the list, if anything did.
    pub fn trouble(&self, ui: &mut egui::Ui, f: &mut Form) {
        if !self.error.is_empty() {
            let g = kit::wrapped(ui, &self.error, 11.5, style::critical(), f.w);
            let h = g.size().y;
            ui.painter().galley(Pos2::new(f.x, f.y), g, style::critical());
            f.y += h + 10.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::signals::tests::details;

    fn log(impact: Option<f64>) -> Details {
        let mut d = Details::from_json(&details("PX4", "log"));
        d.moments = [("takeoff".to_string(), 12.5)].into();
        if let Some(t) = impact {
            d.moments.insert("impact".into(), t);
        }
        d
    }

    #[test]
    fn a_template_reads_with_and_without_what_came_later() {
        let list = from_json(&json!({"templates": [
            {"name": "Old", "signals": ["altitude"]},
            {"name": "New", "signals": ["roll"], "description": "why", "window": {"from": -10, "to": 5, "around": "impact"}},
            {"name": "bad"}]}));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].range(&log(None)), Ok(None));
        assert_eq!(list[1].range(&log(Some(80.0))), Ok(Some((70.0, 85.0))));
        assert!(list[1].range(&log(None)).is_err());
    }

    #[test]
    fn saving_again_keeps_what_the_view_does_not_show() {
        let mut t = Templates {
            list: from_json(
                &json!({"templates": [{"name": "Impact", "signals": ["altitude", "raw:IMU#0/GyrX"],
                "description": "why", "window": {"from": -10, "to": 5, "around": "impact"}}]}),
            ),
            chosen: "Impact".into(),
            ..Templates::default()
        };
        t.ask(vec!["altitude".into(), "roll".into()], None, &log(None), |k| {
            !k.starts_with("raw:")
        });
        let n = t.naming.as_mut().unwrap();
        let body = n.body("Impact");
        assert_eq!(body["signals"], json!(["altitude", "roll", "raw:IMU#0/GyrX"]));
        assert_eq!(body["window"], json!({"from": -10.0, "to": 5.0, "around": "impact"}));
        assert_eq!(body["description"], "why");
        n.name = "Other".into();
        assert_eq!(n.body("Impact")["signals"], json!(["altitude", "roll"]));
    }

    #[test]
    fn the_time_kept_is_counted_from_what_it_shows() {
        let around = |shown, d: &Details| {
            let w = window_of(shown, d);
            (w.from, w.to, w.around)
        };
        assert_eq!(around((10.5, 22.5), &log(Some(80.0))), (-2.0, 10.0, "takeoff".into()));
        assert_eq!(around((70.0, 85.0), &log(Some(80.0))), (-10.0, 5.0, "impact".into()));
        let mut bare = log(None);
        bare.moments = [("start".to_string(), 2.0)].into();
        assert_eq!(around((3.0, 9.0), &bare), (1.0, 7.0, "start".into()));
    }
}
