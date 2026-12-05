//! A field for the path of a file or folder: the box looks like a
//! `.field-input` but cannot be typed in. It shows the path in mono, cut in
//! the middle when it is long, with a button (or two) at its right that opens
//! the system file dialog. Nobody types a path on this computer any more.
//!
//! A setting that names a place on the machine running the backend is the one
//! exception: when the interface was started with `--server` for another
//! computer, a path chosen here would mean nothing there, so such a field
//! falls back to a text box (see [`set_backend_remote`]).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::{self, Pos2, Rect, Vec2};

use crate::ui::button::{Button, Variant};
use crate::ui::card::{self, Look};
use crate::ui::filepicker::{self, Filter};
use crate::ui::formfield::control_h;
use crate::ui::style;

/// The narrowest a box is left before the buttons move under it.
const MIN_BOX: f32 = 230.0;

static BACKEND_REMOTE: AtomicBool = AtomicBool::new(false);

/// Tells the fields whether the backend runs on another computer.
pub fn set_backend_remote(remote: bool) {
    BACKEND_REMOTE.store(remote, Ordering::Relaxed);
}

/// True when a path of the backend's machine cannot be chosen here.
pub fn backend_remote() -> bool {
    BACKEND_REMOTE.load(Ordering::Relaxed)
}

/// The hint that replaces a backend field's own when it is a text box.
pub const REMOTE_HINT: &str = "The backend runs on another computer, so type the path as that computer sees it.";

/// What a field asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode<'a> {
    /// One existing file, optionally of a kind.
    File(Option<Filter<'a>>),
    /// One existing folder.
    Folder,
    /// A file or a folder, as the person prefers.
    Either(Option<Filter<'a>>),
    /// One or more existing files, or a folder.
    FilesOrFolder(Option<Filter<'a>>),
    /// A file to write: its suggested name, optionally of a kind.
    #[allow(dead_code)]
    Save { name: &'a str, filter: Option<Filter<'a>> },
}

/// One button of a field and what it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    PickFile,
    PickFiles,
    PickFolder,
    SaveFile,
}

impl Mode<'_> {
    /// The buttons, left to right, with their labels.
    pub fn actions(&self) -> Vec<(Action, &'static str)> {
        match self {
            Mode::File(_) => vec![(Action::PickFile, "Choose\u{2026}")],
            Mode::Folder => vec![(Action::PickFolder, "Choose\u{2026}")],
            Mode::Either(_) => vec![
                (Action::PickFile, "Choose file\u{2026}"),
                (Action::PickFolder, "Choose folder\u{2026}"),
            ],
            Mode::FilesOrFolder(_) => vec![
                (Action::PickFiles, "Choose files\u{2026}"),
                (Action::PickFolder, "Choose folder\u{2026}"),
            ],
            Mode::Save { .. } => vec![(Action::SaveFile, "Choose\u{2026}")],
        }
    }

    /// The extension filter the file dialog gets; a folder has none.
    pub fn filter(&self) -> Option<Filter<'_>> {
        match self {
            Mode::File(f) | Mode::Either(f) | Mode::FilesOrFolder(f) => *f,
            Mode::Save { filter, .. } => *filter,
            Mode::Folder => None,
        }
    }
}

/// What a press on a field ended in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picked {
    Chosen(PathBuf),
    Many(Vec<PathBuf>),
    Cleared,
}

impl Picked {
    /// The path as the config stores it: the whole path, empty when cleared.
    pub fn text(&self) -> String {
        match self {
            Picked::Chosen(p) => p.to_string_lossy().into_owned(),
            Picked::Many(paths) => paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("\n"),
            Picked::Cleared => String::new(),
        }
    }
}

/// A path field: what it asks for and how it is dressed.
pub struct PathField<'a> {
    pub mode: Mode<'a>,
    /// The title of the system dialog.
    pub title: &'a str,
    /// Shown, quiet, while nothing is chosen.
    pub placeholder: &'a str,
    /// A "Clear" button empties it.
    pub optional: bool,
    /// The path is read on the backend's machine, not here.
    pub backend: bool,
    /// Where the dialog opens while nothing is chosen (`~/.ssh` for a key).
    pub opens_in: &'a str,
    /// The box's height where a page's field is not 32.5 px.
    pub height: f32,
}

impl<'a> PathField<'a> {
    pub fn new(mode: Mode<'a>, title: &'a str) -> Self {
        PathField {
            mode,
            title,
            placeholder: "",
            optional: false,
            backend: false,
            opens_in: "",
            height: control_h(),
        }
    }

    pub fn height(mut self, h: f32) -> Self {
        self.height = h;
        self
    }

    pub fn opens_in(mut self, folder: &'a str) -> Self {
        self.opens_in = folder;
        self
    }

    pub fn placeholder(mut self, text: &'a str) -> Self {
        self.placeholder = text;
        self
    }

    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    pub fn backend(mut self) -> Self {
        self.backend = true;
        self
    }

    /// True when this field is a text box right now.
    pub fn typed(&self) -> bool {
        self.backend && backend_remote()
    }

    /// The buttons, their widths, the box's width and whether the buttons sit
    /// on a row of their own because the box would be too narrow to read.
    #[allow(clippy::type_complexity)]
    fn plan(&self, ui: &egui::Ui, w: f32) -> (Vec<(Option<Action>, &'static str)>, Vec<f32>, f32, bool) {
        let mut buttons: Vec<(Option<Action>, &'static str)> =
            self.mode.actions().into_iter().map(|(a, l)| (Some(a), l)).collect();
        if self.optional {
            buttons.push((None, "Clear"));
        }
        let widths: Vec<f32> = buttons
            .iter()
            .map(|(_, l)| Button::new(l, Variant::Secondary).small().width(ui))
            .collect();
        let total: f32 = widths.iter().sum::<f32>() + 6.0 * (buttons.len() as f32 - 1.0);
        let beside = w - total - 8.0;
        if beside >= MIN_BOX {
            (buttons, widths, beside, false)
        } else {
            (buttons, widths, w, true)
        }
    }

    /// How tall the field is at width `w`: the box, and a row of buttons
    /// under it when they do not fit beside it.
    pub fn height_for(&self, ui: &egui::Ui, w: f32) -> f32 {
        if self.typed() || !self.plan(ui, w).3 {
            self.height
        } else {
            2.0 * self.height + 6.0
        }
    }

    /// The field `w` wide at `x, y`, [`PathField::height`] tall. `value` is the path
    /// shown; it is replaced by what is chosen, which is also returned. As a
    /// text box the answer comes when the box loses focus, so a caller treats
    /// both kinds the same.
    pub fn show(
        &self,
        ui: &mut egui::Ui,
        x: f32,
        y: f32,
        w: f32,
        value: &mut String,
        id: impl std::hash::Hash + std::fmt::Debug,
    ) -> Option<Picked> {
        if self.typed() {
            let rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, self.height));
            let resp = crate::ui::field::TextField::new(value)
                .hint(self.placeholder)
                .mono(true)
                .pad(11.0, 11.0)
                .show(ui, rect, id);
            return resp.lost_focus().then(|| {
                let typed = value.trim();
                if typed.is_empty() {
                    Picked::Cleared
                } else {
                    Picked::Chosen(PathBuf::from(typed))
                }
            });
        }
        let id = ui.scope_id().with(id);
        let (buttons, widths, box_w, stacked) = self.plan(ui, w);
        let rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(box_w, self.height));
        card::paint(
            ui.painter(),
            rect,
            Look::custom(style::input(0.6), style::border(), style::RADIUS_BTN),
        );
        let inner = rect.shrink2(Vec2::new(11.0, 0.0));
        let hovered = ui.interact(rect, id.with("box"), egui::Sense::hover());
        let (text, color) = if value.trim().is_empty() {
            (crate::i18n::tr(self.placeholder).into_owned(), style::text_3())
        } else {
            (display_value(value), style::text_1())
        };
        let shown = fit_middle(&text, inner.width(), |s| {
            style::galley_mono(ui, s, 12.0, color).size().x
        });
        let g = style::galley_mono(ui, &shown, 12.0, color);
        ui.painter().with_clip_rect(rect).galley(
            Pos2::new(inner.left(), inner.center().y - g.size().y / 2.0),
            g,
            color,
        );
        if !value.trim().is_empty() {
            hovered.on_hover_text(value.as_str());
        }
        let mut out = None;
        let (mut bx, by) = if stacked {
            (x, y + self.height + 6.0)
        } else {
            (x + box_w + 8.0, y)
        };
        for (i, (action, label)) in buttons.iter().enumerate() {
            let r = Rect::from_min_size(Pos2::new(bx, by), Vec2::new(widths[i], self.height));
            bx += widths[i] + 6.0;
            if Button::new(label, Variant::Secondary)
                .small()
                .show(ui, r, id.with(("button", i)))
            {
                match action {
                    Some(a) => {
                        let start = filepicker::start_folder(value).or_else(|| filepicker::start_folder(self.opens_in));
                        if let Some(p) = run(*a, &self.mode, self.title, start.as_deref()) {
                            *value = p.text();
                            out = Some(p);
                        }
                    }
                    None => {
                        value.clear();
                        out = Some(Picked::Cleared);
                    }
                }
            }
        }
        out
    }
}

fn display_value(value: &str) -> String {
    let lines: Vec<&str> = value.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.len() <= 1 {
        return lines.first().copied().unwrap_or("").to_string();
    }
    let names = lines
        .iter()
        .map(|l| filepicker::file_name(std::path::Path::new(l)))
        .collect::<Vec<_>>()
        .join(", ");
    crate::i18n::tr_fmt(
        "{n} files: {names}",
        &[("n", &lines.len().to_string()), ("names", &names)],
    )
}

fn run(action: Action, mode: &Mode<'_>, title: &str, start: Option<&std::path::Path>) -> Option<Picked> {
    match action {
        Action::PickFile => filepicker::pick_file(title, mode.filter(), start).map(Picked::Chosen),
        Action::PickFiles => {
            let mut paths = filepicker::pick_files(title, mode.filter(), start);
            if paths.is_empty() {
                None
            } else if paths.len() == 1 {
                Some(Picked::Chosen(paths.remove(0)))
            } else {
                paths.sort();
                Some(Picked::Many(paths))
            }
        }
        Action::PickFolder => filepicker::pick_folder(title, start).map(Picked::Chosen),
        Action::SaveFile => {
            let name = match mode {
                Mode::Save { name, .. } => *name,
                _ => "",
            };
            filepicker::save_file(title, name, mode.filter(), start).map(Picked::Chosen)
        }
    }
}

/// `text` cut in the middle with an ellipsis until `width_of` says it fits in
/// `max`. The end of a path (the file name) is kept longer than its start.
pub fn fit_middle(text: &str, max: f32, width_of: impl Fn(&str) -> f32) -> String {
    if width_of(text) <= max {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let build = |keep: usize| -> String {
        let head = keep / 3;
        let tail = keep - head;
        let mut s: String = chars[..head].iter().collect();
        s.push('\u{2026}');
        s.extend(&chars[chars.len() - tail..]);
        s
    };
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width_of(&build(mid)) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    build(lo)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: Filter<'static> = Filter {
        name: "PNG",
        extensions: &["png"],
    };

    fn chars(s: &str) -> f32 {
        s.chars().count() as f32
    }

    #[test]
    fn a_short_path_is_shown_whole() {
        assert_eq!(fit_middle("/home/a.png", 20.0, chars), "/home/a.png");
        assert_eq!(fit_middle("", 5.0, chars), "");
    }

    #[test]
    fn a_long_path_is_cut_in_the_middle_and_keeps_its_end() {
        let p = "/home/pilot/Documents/flights/2026/logs/flight_0042.ulg";
        let s = fit_middle(p, 24.0, chars);
        assert!(chars(&s) <= 24.0, "{s}");
        assert!(s.contains('\u{2026}'));
        assert!(s.starts_with("/home"), "{s}");
        assert!(s.ends_with("flight_0042.ulg"), "{s}");
        assert_eq!(chars(&s), 24.0, "it uses the room it has: {s}");
    }

    #[test]
    fn nothing_fits_into_a_tiny_box() {
        assert_eq!(fit_middle("abcdefghij", 1.0, chars), "\u{2026}");
        assert_eq!(fit_middle("abcdefghij", 0.0, chars), "\u{2026}");
    }

    #[test]
    fn multibyte_paths_are_cut_on_characters() {
        let s = fit_middle("/Users/Müller/Überflug/Größe/ä.ulg", 12.0, chars);
        assert!(chars(&s) <= 12.0);
        assert!(s.ends_with(".ulg"));
    }

    #[test]
    fn each_mode_offers_its_buttons() {
        assert_eq!(
            Mode::File(Some(PNG)).actions(),
            vec![(Action::PickFile, "Choose\u{2026}")]
        );
        assert_eq!(Mode::Folder.actions(), vec![(Action::PickFolder, "Choose\u{2026}")]);
        assert_eq!(
            Mode::Either(None).actions(),
            vec![
                (Action::PickFile, "Choose file\u{2026}"),
                (Action::PickFolder, "Choose folder\u{2026}")
            ]
        );
        assert_eq!(
            Mode::FilesOrFolder(None).actions(),
            vec![
                (Action::PickFiles, "Choose files\u{2026}"),
                (Action::PickFolder, "Choose folder\u{2026}")
            ]
        );
        let save = Mode::Save {
            name: "a.params",
            filter: None,
        };
        assert_eq!(save.actions(), vec![(Action::SaveFile, "Choose\u{2026}")]);
    }

    #[test]
    fn the_mode_decides_the_filter() {
        assert_eq!(Mode::File(Some(PNG)).filter(), Some(PNG));
        assert_eq!(Mode::Either(Some(PNG)).filter(), Some(PNG));
        assert_eq!(Mode::FilesOrFolder(Some(PNG)).filter(), Some(PNG));
        assert_eq!(
            Mode::Save {
                name: "x",
                filter: Some(PNG)
            }
            .filter(),
            Some(PNG)
        );
        assert_eq!(Mode::Folder.filter(), None);
        assert_eq!(Mode::File(None).filter(), None);
    }

    #[test]
    fn a_remote_backend_turns_only_its_own_fields_into_text() {
        set_backend_remote(true);
        let here = PathField::new(Mode::Folder, "x");
        let there = PathField::new(Mode::Folder, "x").backend();
        let (a, b) = (here.typed(), there.typed());
        set_backend_remote(false);
        assert!(!a);
        assert!(b);
        assert!(!there.typed());
    }
}
