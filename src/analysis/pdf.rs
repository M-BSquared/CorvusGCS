//! A small PDF writer for the printed review: pages of lines, areas and text in
//! the two Helvetica faces every reader has. Positions are points from the top
//! left, as the interface draws, and are turned over when written.

use std::fmt::Write as _;
use std::io::Write as _;

/// A colour as `0xRRGGBB`.
pub type Ink = u32;

/// DIN A4 in points.
pub const PAPER: (f64, f64) = (595.28, 841.89);

/// How a line is broken, so that lines differ without colour too.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dash {
    Solid,
    Dashed,
    Dotted,
    Mixed,
}

impl Dash {
    /// The pattern of the `i`th series of a diagram.
    pub fn of(i: usize) -> Dash {
        [Dash::Solid, Dash::Dashed, Dash::Dotted, Dash::Mixed][i % 4]
    }

    fn pattern(self) -> &'static str {
        match self {
            Dash::Solid => "[] 0 d",
            Dash::Dashed => "[5 2.5] 0 d",
            Dash::Dotted => "[1.2 1.8] 0 d",
            Dash::Mixed => "[6 2 1.2 2] 0 d",
        }
    }
}

const REGULAR: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556, 556, 556, 556,
    556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833,
    722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556,
    556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334,
    260, 334, 584,
];
const BOLD: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556, 556, 556, 556,
    556, 556, 556, 333, 333, 584, 584, 584, 611, 975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833,
    722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556, 333, 556, 611, 556, 611,
    556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389,
    280, 389, 584,
];
/// Latin 1 from 160 on.
const UPPER: [u16; 96] = [
    278, 333, 556, 556, 556, 556, 260, 556, 333, 737, 370, 556, 584, 333, 737, 333, 400, 584, 333, 333, 333, 556, 537,
    278, 333, 333, 365, 556, 834, 834, 834, 611, 667, 667, 667, 667, 667, 667, 1000, 722, 667, 667, 667, 667, 278, 278,
    278, 278, 722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611, 556, 556, 556, 556, 556,
    556, 889, 500, 556, 556, 556, 556, 278, 278, 278, 278, 556, 556, 556, 556, 556, 556, 556, 584, 611, 556, 556, 556,
    556, 500, 556, 500,
];

/// A character in the fonts' own encoding (Windows 1252); one they do not have
/// becomes a question mark.
fn encode(c: char) -> u8 {
    match c {
        ' '..='~' => c as u8,
        '\u{a0}'..='\u{ff}' => u8::try_from(u32::from(c)).unwrap_or(b'?'),
        '\u{20ac}' => 0x80,
        '\u{201a}' => 0x82,
        '\u{201e}' => 0x84,
        '\u{2026}' => 0x85,
        '\u{2018}' => 0x91,
        '\u{2019}' => 0x92,
        '\u{201c}' => 0x93,
        '\u{201d}' => 0x94,
        '\u{2022}' => 0x95,
        '\u{2013}' => 0x96,
        '\u{2014}' => 0x97,
        '\u{3bc}' => 0xb5,
        '\u{2212}' => b'-',
        '\u{152}' => 0x8c,
        '\u{153}' => 0x9c,
        '\n' | '\t' | '\u{202f}' | '\u{2009}' => b' ',
        _ => b'?',
    }
}

fn advance(byte: u8, bold: bool) -> u16 {
    let ascii = if bold { &BOLD } else { &REGULAR };
    match byte {
        32..=126 => ascii[usize::from(byte - 32)],
        160..=255 => UPPER[usize::from(byte - 160)],
        0x85 | 0x97 | 0x8c => 1000,
        0x91 | 0x92 | 0x82 => 222,
        0x93 | 0x94 | 0x84 => 333,
        0x95 => 350,
        0x9c => 944,
        _ => 556,
    }
}

/// How wide `text` is set at `size`.
pub fn width(text: &str, size: f64, bold: bool) -> f64 {
    text.chars().map(|c| f64::from(advance(encode(c), bold))).sum::<f64>() * size / 1000.0
}

/// `text` in lines no wider than `max`. A word longer than a line is broken.
pub fn wrap(text: &str, size: f64, bold: bool, max: f64) -> Vec<String> {
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let joined = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if width(&joined, size, bold) <= max {
                line = joined;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            for c in word.chars() {
                if !line.is_empty() && width(&format!("{line}{c}"), size, bold) > max {
                    out.push(std::mem::take(&mut line));
                }
                line.push(c);
            }
        }
        out.push(line);
    }
    out
}

/// `text` cut with an ellipsis to fit `max`.
pub fn fit(text: &str, size: f64, bold: bool, max: f64) -> String {
    if width(text, size, bold) <= max {
        return text.to_string();
    }
    let mut out: String = text.to_string();
    while !out.is_empty() && width(&format!("{out}\u{2026}"), size, bold) > max {
        out.pop();
    }
    format!("{out}\u{2026}")
}

/// The longest side a picture keeps: sharp at the size a logo is printed.
const PICTURE_PX: u32 = 720;

/// A picture on paper: its colours and how opaque each point is.
pub struct Picture {
    px: (u32, u32),
    rgb: Vec<u8>,
    alpha: Vec<u8>,
}

impl Picture {
    /// Reads a PNG, without its empty border. `None` for a damaged file or one
    /// with nothing to see.
    pub fn png(bytes: &[u8]) -> Option<Picture> {
        let mut all = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
            .ok()?
            .to_rgba8();
        let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
        for (x, y, p) in all.enumerate_pixels() {
            if p.0[3] > 8 {
                (left, top) = (left.min(x), top.min(y));
                (right, bottom) = (right.max(x), bottom.max(y));
            }
        }
        if left > right {
            return None;
        }
        let mut cut = image::imageops::crop(&mut all, left, top, right - left + 1, bottom - top + 1).to_image();
        let (w, h) = cut.dimensions();
        if w.max(h) > PICTURE_PX {
            let share = |side: u32| (u64::from(side) * u64::from(PICTURE_PX) / u64::from(w.max(h))).max(1);
            let (nw, nh) = (u32::try_from(share(w)).ok()?, u32::try_from(share(h)).ok()?);
            cut = image::imageops::resize(&cut, nw, nh, image::imageops::FilterType::Triangle);
        }
        Some(Picture {
            px: cut.dimensions(),
            rgb: cut.pixels().flat_map(|p| [p.0[0], p.0[1], p.0[2]]).collect(),
            alpha: cut.pixels().map(|p| p.0[3]).collect(),
        })
    }

    /// Its size as large as fits `w` by `h`, in the picture's own shape.
    pub fn fitted(&self, w: f64, h: f64) -> (f64, f64) {
        let (pw, ph) = (f64::from(self.px.0), f64::from(self.px.1));
        let scale = (w / pw).min(h / ph);
        (pw * scale, ph * scale)
    }
}

/// A document being drawn, page after page.
pub struct Pdf {
    size: (f64, f64),
    pages: Vec<String>,
    at: usize,
    pictures: Vec<Picture>,
}

impl Pdf {
    pub fn new() -> Pdf {
        Pdf {
            size: PAPER,
            pages: vec![String::new()],
            at: 0,
            pictures: Vec::new(),
        }
    }

    pub fn page(&mut self) {
        self.pages.push(String::new());
        self.at = self.pages.len() - 1;
    }

    pub fn pages(&self) -> usize {
        self.pages.len()
    }

    /// Goes back to a page, to number it once their count is known.
    pub fn select(&mut self, page: usize) {
        self.at = page.min(self.pages.len() - 1);
    }

    fn put(&mut self, ops: &str) {
        self.pages[self.at].push_str(ops);
        self.pages[self.at].push('\n');
    }

    fn y(&self, y: f64) -> f64 {
        self.size.1 - y
    }

    /// Text with its baseline at `y`.
    pub fn text(&mut self, x: f64, y: f64, size: f64, bold: bool, ink: Ink, text: &str) {
        let mut ops = format!(
            "BT /F{} {size:.2} Tf {} rg {x:.2} {:.2} Td <",
            if bold { 2 } else { 1 },
            rgb(ink),
            self.y(y)
        );
        for c in text.chars() {
            let _ = write!(ops, "{:02x}", encode(c));
        }
        ops.push_str("> Tj ET");
        self.put(&ops);
    }

    pub fn area(&mut self, x: f64, y: f64, w: f64, h: f64, ink: Ink) {
        let ops = format!("{} rg {x:.2} {:.2} {w:.2} {h:.2} re f", rgb(ink), self.y(y + h));
        self.put(&ops);
    }

    pub fn frame(&mut self, x: f64, y: f64, w: f64, h: f64, ink: Ink) {
        let ops = format!(
            "{} RG 0.6 w [] 0 d {x:.2} {:.2} {w:.2} {h:.2} re S",
            rgb(ink),
            self.y(y + h)
        );
        self.put(&ops);
    }

    /// A line through `points`; a point that is not a number breaks it.
    pub fn line(&mut self, points: &[(f64, f64)], thick: f64, ink: Ink, dash: Dash) {
        let mut ops = format!("{} RG {thick:.2} w 1 j {}", rgb(ink), dash.pattern());
        let mut down = false;
        for (x, y) in points {
            if !x.is_finite() || !y.is_finite() {
                down = false;
                continue;
            }
            let _ = write!(ops, " {x:.2} {:.2} {}", self.y(*y), if down { 'l' } else { 'm' });
            down = true;
        }
        ops.push_str(" S");
        self.put(&ops);
    }

    pub fn disc(&mut self, x: f64, y: f64, r: f64, ink: Ink) {
        // four Bezier curves, the usual circle
        let (y, k) = (self.y(y), r * 0.5523);
        let ops = format!(
            "{} rg {:.2} {y:.2} m {:.2} {:.2} {:.2} {:.2} {x:.2} {:.2} c {:.2} {:.2} {:.2} {:.2} {:.2} {y:.2} c \
             {:.2} {:.2} {:.2} {:.2} {x:.2} {:.2} c {:.2} {:.2} {:.2} {:.2} {:.2} {y:.2} c f",
            rgb(ink),
            x + r,
            x + r,
            y + k,
            x + k,
            y + r,
            y + r,
            x - k,
            y + r,
            x - r,
            y + k,
            x - r,
            x - r,
            y - k,
            x - k,
            y - r,
            y - r,
            x + k,
            y - r,
            x + r,
            y - k,
            x + r,
        );
        self.put(&ops);
    }

    /// Draws only inside a rectangle until `unclip`.
    pub fn clip(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let ops = format!("q {x:.2} {:.2} {w:.2} {h:.2} re W n", self.y(y + h));
        self.put(&ops);
    }

    pub fn unclip(&mut self) {
        self.put("Q");
    }

    /// A picture with its top left corner at `x`, `y`.
    pub fn picture(&mut self, x: f64, y: f64, w: f64, h: f64, picture: Picture) {
        self.pictures.push(picture);
        let ops = format!(
            "q {w:.2} 0 0 {h:.2} {x:.2} {:.2} cm /Im{} Do Q",
            self.y(y + h),
            self.pictures.len()
        );
        self.put(&ops);
    }

    /// The finished file.
    pub fn finish(self, title: &str, producer: &str) -> Vec<u8> {
        const FIRST_PAGE: usize = 6;
        let mut out: Vec<u8> = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = Vec::new();
        let mut object = |out: &mut Vec<u8>, body: &[u8]| {
            offsets.push(out.len());
            let _ = writeln!(out, "{} 0 obj", offsets.len());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        };
        let count = self.pages.len();
        let kids: Vec<String> = (0..count).map(|i| format!("{} 0 R", FIRST_PAGE + 2 * i)).collect();
        object(&mut out, b"<< /Type /Catalog /Pages 2 0 R >>");
        object(
            &mut out,
            format!("<< /Type /Pages /Count {count} /Kids [{}] >>", kids.join(" ")).as_bytes(),
        );
        for face in ["Helvetica", "Helvetica-Bold"] {
            let font = format!("<< /Type /Font /Subtype /Type1 /BaseFont /{face} /Encoding /WinAnsiEncoding >>");
            object(&mut out, font.as_bytes());
        }
        let info = format!("<< /Title {} /Producer {} >>", utf16(title), utf16(producer));
        object(&mut out, info.as_bytes());
        let (w, h) = self.size;
        // the pictures follow the pages, each with its mask after it
        let first_picture = FIRST_PAGE + 2 * count;
        let shown: String = (0..self.pictures.len())
            .map(|i| format!(" /Im{} {} 0 R", i + 1, first_picture + 2 * i))
            .collect();
        for (i, ops) in self.pages.iter().enumerate() {
            let page = format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w:.2} {h:.2}] /Contents {} 0 R \
                 /Resources << /Font << /F1 3 0 R /F2 4 0 R >> /XObject <<{shown} >> >> >>",
                FIRST_PAGE + 2 * i + 1
            );
            object(&mut out, page.as_bytes());
            let packed = deflate(ops.as_bytes());
            let mut stream = format!("<< /Length {} /Filter /FlateDecode >>\nstream\n", packed.len()).into_bytes();
            stream.extend_from_slice(&packed);
            stream.extend_from_slice(b"\nendstream");
            object(&mut out, &stream);
        }
        for (i, p) in self.pictures.iter().enumerate() {
            let mask = format!(" /SMask {} 0 R", first_picture + 2 * i + 1);
            for (space, extra, raw) in [("DeviceRGB", mask.as_str(), &p.rgb), ("DeviceGray", "", &p.alpha)] {
                let packed = deflate(raw);
                let mut stream = format!(
                    "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /{space} \
                     /BitsPerComponent 8{extra} /Length {} /Filter /FlateDecode >>\nstream\n",
                    p.px.0,
                    p.px.1,
                    packed.len()
                )
                .into_bytes();
                stream.extend_from_slice(&packed);
                stream.extend_from_slice(b"\nendstream");
                object(&mut out, &stream);
            }
        }
        let start = out.len();
        let _ = write!(out, "xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
        for at in &offsets {
            let _ = writeln!(out, "{at:010} 00000 n ");
        }
        let _ = write!(
            out,
            "trailer\n<< /Size {} /Root 1 0 R /Info 5 0 R >>\nstartxref\n{start}\n%%EOF\n",
            offsets.len() + 1
        );
        out
    }
}

fn deflate(raw: &[u8]) -> Vec<u8> {
    let mut packer = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    // writing into memory does not fail
    let _ = packer.write_all(raw);
    packer.finish().unwrap_or_default()
}

fn rgb(ink: Ink) -> String {
    let part = |shift: u32| f64::from((ink >> shift) & 0xff) / 255.0;
    format!("{:.3} {:.3} {:.3}", part(16), part(8), part(0))
}

/// `ink` thinned to `share` on white paper.
pub fn tint(ink: Ink, share: f64) -> Ink {
    let part = |shift: u32| {
        let v = f64::from((ink >> shift) & 0xff);
        ((255.0 - (255.0 - v) * share).round() as u32) << shift
    };
    part(16) | part(8) | part(0)
}

/// A string of the document's own properties, which take any character.
fn utf16(text: &str) -> String {
    let mut out = String::from("<feff");
    for unit in text.encode_utf16() {
        let _ = write!(out, "{unit:04x}");
    }
    out.push('>');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_finds_every_object_it_lists() {
        let mut pdf = Pdf::new();
        pdf.text(40.0, 40.0, 12.0, false, 0, "Größe (µ) \u{2026} \u{4e16}");
        pdf.page();
        pdf.line(&[(0.0, 0.0), (f64::NAN, 1.0), (5.0, 5.0)], 1.0, 0xff0000, Dash::Dashed);
        // umlauts are kept, what the font lacks is a question mark
        assert!(pdf.pages[0].contains("<4772f6df652028b52920852 03f>".replace(' ', "").as_str()));
        assert!(pdf.pages[1].contains("m 5.00 836.89 m S"));
        let file = pdf.finish("a", "b");
        let text = String::from_utf8_lossy(&file).into_owned();
        let find = |needle: &[u8]| file.windows(needle.len()).position(|w| w == needle);
        let start: usize = text
            .rsplit("startxref\n")
            .next()
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(find(b"xref\n0 10\n"), Some(start));
        let table = std::str::from_utf8(&file[start..]).unwrap();
        for (i, line) in table.lines().skip(3).take(9).enumerate() {
            let at: usize = line[..10].parse().unwrap();
            assert!(file[at..].starts_with(format!("{} 0 obj", i + 1).as_bytes()));
        }
    }

    #[test]
    fn a_picture_loses_its_empty_border_and_is_in_the_file() {
        let mut png = std::io::Cursor::new(Vec::new());
        let mut art = image::RgbaImage::new(2000, 100);
        for x in 500..1500 {
            art.put_pixel(x, 50, image::Rgba([1, 2, 3, 255]));
        }
        art.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let picture = Picture::png(png.get_ref()).unwrap();
        assert_eq!(picture.px, (720, 1));
        assert_eq!(picture.fitted(72.0, 10.0), (72.0, 0.1));
        assert!(Picture::png(b"\x89PNG broken").is_none());
        let mut pdf = Pdf::new();
        pdf.picture(10.0, 10.0, 72.0, 0.1, picture);
        let file = pdf.finish("a", "b");
        let text = String::from_utf8_lossy(&file);
        assert!(text.contains("/Im1 8 0 R") && text.contains("/SMask 9 0 R"));
    }

    #[test]
    fn text_is_broken_to_its_width() {
        assert!((width("Hello", 10.0, false) - 22.78).abs() < 0.01);
        let lines = wrap("one two three\nfour", 10.0, false, 40.0);
        assert_eq!(lines, ["one two", "three", "four"]);
        assert!(wrap(&"x".repeat(50), 10.0, false, 40.0)
            .iter()
            .all(|l| width(l, 10.0, false) <= 40.0));
        assert!(width(&fit("a long log name.ulg", 10.0, true, 50.0), 10.0, true) <= 50.0);
        assert_eq!(fit("short", 10.0, false, 50.0), "short");
    }

    #[test]
    fn a_tint_lies_between_the_ink_and_the_paper() {
        assert_eq!((tint(0x112233, 1.0), tint(0x112233, 0.0)), (0x112233, 0xffffff));
    }
}
