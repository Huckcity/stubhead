//! Pure-Rust PDF 1.4 report exporter with zero external PDF dependencies.
//!
//! Renders a [`Document`] into a clean, editorial A4 portrait PDF report with:
//! * Section headings scaled by level with subtle horizontal rules.
//! * Wrapped monospaced log text blocks.
//! * Automatically proportioned tables with warm-gray headers, right-aligned
//!   numeric cells, left-aligned text cells, multi-page header repetition, and
//!   wrapped footnotes.
//! * Native PDF vector charts (Bar, Line, Histogram, Scatter, Boxplot, QqPlot)
//!   drawn directly using PDF path operators (`re`, `m`, `l`, `c`, `S`, `f`, `B`).
//! * Clean page breaks and running headers/footers with `Page N of M`.

use std::fmt::Write as _;
use std::path::Path;

use stubhead_core::{Cell, Chart, ChartKind, Error, Result, Table};

use crate::charts::{
    NiceScale, clip_line_to_rect, extract_boxplot_groups, fmt_tick, palette_rgb, qq_reference_line,
};
use crate::doc::{DocItem, Document, Heading};
use crate::html::cell_text;

const PAGE_W: f64 = 595.0;
const PAGE_H: f64 = 842.0;
const MARGIN: f64 = 48.0;
const CONTENT_X: f64 = MARGIN;
const CONTENT_W: f64 = PAGE_W - 2.0 * MARGIN; // 499 pt
const HEADER_Y: f64 = PAGE_H - 34.0;
const HEADER_RULE_Y: f64 = PAGE_H - 40.0;
const TOP_Y: f64 = PAGE_H - MARGIN - 16.0; // 778 pt
const BOTTOM_Y: f64 = MARGIN + 20.0; // 68 pt
const FOOTER_RULE_Y: f64 = MARGIN + 12.0; // 60 pt
const FOOTER_Y: f64 = MARGIN - 2.0; // 46 pt

type Rgb = (f64, f64, f64);

const INK_PRIMARY: Rgb = (0.110, 0.098, 0.090); // #1c1917
const INK_MUTED: Rgb = (0.341, 0.325, 0.306); // #57534e
const INK_SUBTLE: Rgb = (0.471, 0.443, 0.424); // #78716c
const BG_PAPER: Rgb = (0.980, 0.973, 0.953); // #faf8f3
const TABLE_HEADER_BG: Rgb = (0.94, 0.93, 0.90);
const TABLE_ZEBRA_BG: Rgb = (0.985, 0.982, 0.975);
const RULE_DARK: Rgb = (0.55, 0.53, 0.50);
const RULE_MID: Rgb = (0.76, 0.74, 0.70);
const RULE_LIGHT: Rgb = (0.89, 0.87, 0.84);
const AXIS_RGB: Rgb = (0.659, 0.635, 0.620); // #a8a29e
const ZERO_LINE_RGB: Rgb = (0.471, 0.443, 0.424); // #78716c

#[derive(Clone, Copy)]
enum Font {
    Helvetica,
    HelveticaBold,
    Courier,
}

impl Font {
    fn resource_name(self) -> &'static str {
        match self {
            Font::Helvetica => "/F1",
            Font::HelveticaBold => "/F2",
            Font::Courier => "/F3",
        }
    }
}

/// Encodes a [`Document`] into a spec-compliant PDF 1.4 byte buffer.
pub fn write_pdf(doc: &Document) -> Result<Vec<u8>> {
    let mut builder = PdfBuilder::new();
    builder.render_document(doc);
    Ok(builder.finish())
}

/// Writes a [`Document`] to `path` as a PDF 1.4 file.
pub fn write_pdf_file(path: impl AsRef<Path>, doc: &Document) -> Result<()> {
    let bytes = write_pdf(doc)?;
    std::fs::write(path, bytes).map_err(|e| Error::other(format!("pdf: write failed: {e}")))
}

// ---------------------------------------------------------------------------
// Text sanitization, escaping, metrics, and wrapping

/// Sanitizes arbitrary Unicode text into clean printable ASCII so standard
/// Type1 PDF fonts render reliably across every PDF viewer and parser.
pub(crate) fn sanitize_pdf_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\t' => out.push_str("    "),
            c if c.is_ascii() => {
                let b = c as u8;
                if (0x20..=0x7e).contains(&b) {
                    out.push(c);
                }
            }
            // Typography & punctuation
            '\u{00A0}' | '\u{2002}'..='\u{200B}' | '\u{202F}' => out.push(' '),
            '\u{2014}' => out.push_str("--"),         // em dash —
            '\u{2013}' | '\u{2212}' => out.push('-'), // en dash –, minus −
            '\u{2026}' => out.push_str("..."),        // ellipsis …
            '\u{2018}' | '\u{2019}' | '\u{2032}' => out.push('\''),
            '\u{201C}' | '\u{201D}' | '\u{2033}' => out.push('"'),
            '\u{2022}' | '\u{00B7}' => out.push('*'),
            // Math & statistics symbols
            '\u{00D7}' => out.push('x'),       // ×
            '\u{00F7}' => out.push('/'),       // ÷
            '\u{00B1}' => out.push_str("+/-"), // ±
            '\u{2264}' => out.push_str("<="),  // ≤
            '\u{2265}' => out.push_str(">="),  // ≥
            '\u{2260}' => out.push_str("!="),  // ≠
            '\u{2248}' => out.push('~'),       // ≈
            '\u{221E}' => out.push_str("Inf"), // ∞
            '\u{00B2}' => out.push_str("^2"),  // ²
            '\u{00B3}' => out.push_str("^3"),  // ³
            '\u{00B0}' => out.push_str(" deg"),
            // Latin diacritics
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
            'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' | 'Ā' | 'Ă' | 'Ą' => out.push('A'),
            'é' | 'è' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => out.push('e'),
            'É' | 'È' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => out.push('E'),
            'í' | 'ì' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => out.push('i'),
            'Í' | 'Ì' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => out.push('I'),
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' | 'ŏ' | 'ő' => out.push('o'),
            'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' => out.push('O'),
            'ú' | 'ù' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => out.push('u'),
            'Ú' | 'Ù' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => out.push('U'),
            'ý' | 'ÿ' | 'ŷ' => out.push('y'),
            'Ý' | 'Ÿ' | 'Ŷ' => out.push('Y'),
            'ñ' | 'ń' | 'ņ' | 'ň' => out.push('n'),
            'Ñ' | 'Ń' | 'Ņ' | 'Ň' => out.push('N'),
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => out.push('c'),
            'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => out.push('C'),
            'š' | 'ś' | 'ŝ' | 'ş' => out.push('s'),
            'Š' | 'Ś' | 'Ŝ' | 'Ş' => out.push('S'),
            'ž' | 'ź' | 'ż' => out.push('z'),
            'Ž' | 'Ź' | 'Ż' => out.push('Z'),
            'ř' | 'ŕ' | 'ŗ' => out.push('r'),
            'Ř' | 'Ŕ' | 'Ŗ' => out.push('R'),
            'ł' | 'ĺ' | 'ļ' | 'ľ' => out.push('l'),
            'Ł' | 'Ĺ' | 'Ļ' | 'Ľ' => out.push('L'),
            'ď' | 'đ' => out.push('d'),
            'Ď' | 'Đ' => out.push('D'),
            'ť' | 'ţ' | 'ŧ' => out.push('t'),
            'Ť' | 'Ţ' | 'Ŧ' => out.push('T'),
            'ğ' | 'ĝ' | 'ġ' | 'ģ' => out.push('g'),
            'Ğ' | 'Ĝ' | 'Ġ' | 'Ģ' => out.push('G'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'Æ' => out.push_str("AE"),
            'œ' => out.push_str("oe"),
            'Œ' => out.push_str("OE"),
            // Common Greek letters used in statistical output
            'α' => out.push_str("alpha"),
            'β' => out.push_str("beta"),
            'γ' => out.push_str("gamma"),
            'δ' => out.push_str("delta"),
            'Δ' => out.push_str("Delta"),
            'η' => out.push_str("eta"),
            'λ' => out.push_str("lambda"),
            'μ' | 'µ' => out.push_str("mu"),
            'π' => out.push_str("pi"),
            'ρ' => out.push_str("rho"),
            'σ' => out.push_str("sigma"),
            'Σ' => out.push_str("Sigma"),
            'τ' => out.push_str("tau"),
            'χ' => out.push_str("chi"),
            'ω' => out.push_str("omega"),
            c if c.is_whitespace() => out.push(' '),
            _ => out.push('?'),
        }
    }
    out
}

fn escape_pdf_literal(ascii: &str) -> String {
    let mut out = String::with_capacity(ascii.len() + 8);
    for b in ascii.bytes() {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            0x20..=0x7e => out.push(b as char),
            _ => {}
        }
    }
    out
}

fn char_width_em(font: Font, b: u8) -> f64 {
    if matches!(font, Font::Courier) {
        return 0.600;
    }
    // Standard Helvetica AFM widths (1/1000 em) for printable ASCII.
    let w: u16 = match b {
        b' ' => 278,
        b'!' => 278,
        b'"' => 355,
        b'#' => 556,
        b'$' => 556,
        b'%' => 889,
        b'&' => 667,
        b'\'' => 191,
        b'(' | b')' => 333,
        b'*' => 389,
        b'+' => 584,
        b',' => 278,
        b'-' => 333,
        b'.' => 278,
        b'/' => 278,
        b'0'..=b'9' => 556,
        b':' | b';' => 278,
        b'<' | b'=' | b'>' => 584,
        b'?' => 556,
        b'@' => 1015,
        b'A' | b'B' | b'E' | b'K' | b'P' | b'S' | b'V' | b'X' | b'Y' => 667,
        b'C' | b'D' | b'H' | b'N' | b'R' | b'U' => 722,
        b'F' | b'T' | b'Z' => 611,
        b'G' | b'O' | b'Q' => 778,
        b'I' => 278,
        b'J' => 500,
        b'L' => 556,
        b'M' => 833,
        b'W' => 944,
        b'[' | b']' | b'\\' => 278,
        b'^' => 469,
        b'_' => 556,
        b'`' => 333,
        b'a' | b'b' | b'd' | b'e' | b'g' | b'h' | b'n' | b'o' | b'p' | b'q' | b'u' => 556,
        b'c' | b'k' | b's' | b'v' | b'x' | b'y' | b'z' => 500,
        b'f' => 278,
        b'i' | b'j' | b'l' => 222,
        b'm' => 833,
        b'r' => 333,
        b't' => 278,
        b'w' => 722,
        b'{' | b'}' => 334,
        b'|' => 260,
        b'~' => 584,
        _ => 556,
    };
    let base = f64::from(w) / 1000.0;
    if matches!(font, Font::HelveticaBold) {
        base * 1.045
    } else {
        base
    }
}

fn text_width(ascii: &str, font: Font, size: f64) -> f64 {
    ascii.bytes().map(|b| char_width_em(font, b) * size).sum()
}

fn wrap_sanitized_line(line: &str, font: Font, size: f64, max_w: f64) -> Vec<String> {
    if line.is_empty() {
        return vec![String::new()];
    }
    let max_w = max_w.max(size * 1.5);
    if text_width(line, font, size) <= max_w {
        return vec![line.to_string()];
    }

    let mut result = Vec::new();
    let mut current = String::new();
    let mut current_w = 0.0;
    let space_w = char_width_em(font, b' ') * size;

    for word in line.split(' ') {
        let word_w = text_width(word, font, size);
        if current.is_empty() {
            if word_w <= max_w {
                current.push_str(word);
                current_w = word_w;
            } else {
                // Hard-break an oversized token.
                for ch in word.chars() {
                    let cw = char_width_em(font, ch as u8) * size;
                    if !current.is_empty() && current_w + cw > max_w {
                        result.push(std::mem::take(&mut current));
                        current_w = 0.0;
                    }
                    current.push(ch);
                    current_w += cw;
                }
            }
        } else if current_w + space_w + word_w <= max_w {
            current.push(' ');
            current.push_str(word);
            current_w += space_w + word_w;
        } else {
            result.push(std::mem::take(&mut current));
            current_w = 0.0;
            if word_w <= max_w {
                current.push_str(word);
                current_w = word_w;
            } else {
                for ch in word.chars() {
                    let cw = char_width_em(font, ch as u8) * size;
                    if !current.is_empty() && current_w + cw > max_w {
                        result.push(std::mem::take(&mut current));
                        current_w = 0.0;
                    }
                    current.push(ch);
                    current_w += cw;
                }
            }
        }
    }
    if !current.is_empty() || result.is_empty() {
        result.push(current);
    }
    result
}

fn wrap_text(raw: &str, font: Font, size: f64, max_w: f64) -> Vec<String> {
    let mut lines = Vec::new();
    for segment in raw.split('\n') {
        let clean = sanitize_pdf_text(segment.trim_end_matches('\r'));
        lines.extend(wrap_sanitized_line(&clean, font, size, max_w));
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn truncate_to_width(raw: &str, font: Font, size: f64, max_w: f64) -> String {
    let clean = sanitize_pdf_text(raw);
    if text_width(&clean, font, size) <= max_w {
        return clean;
    }
    let ellipsis = "...";
    let ellipsis_w = text_width(ellipsis, font, size);
    let target = (max_w - ellipsis_w).max(0.0);
    let mut out = String::new();
    let mut acc = 0.0;
    for ch in clean.chars() {
        let cw = char_width_em(font, ch as u8) * size;
        if acc + cw > target {
            break;
        }
        out.push(ch);
        acc += cw;
    }
    out.push_str(ellipsis);
    out
}

fn fmt_num(v: f64) -> String {
    let clean = if !v.is_finite() || v.abs() < 1e-9 {
        0.0
    } else {
        v
    };
    let s = format!("{clean:.2}");
    if let Some(trimmed) = s.strip_suffix(".00") {
        trimmed.to_string()
    } else if s.contains('.') && s.ends_with('0') {
        s.trim_end_matches('0').to_string()
    } else {
        s
    }
}

fn fmt_color(v: f64) -> String {
    let clamped = v.clamp(0.0, 1.0);
    format!("{clamped:.3}")
}

fn blend_rgb(fg: Rgb, bg: Rgb, alpha: f64) -> Rgb {
    let a = alpha.clamp(0.0, 1.0);
    (
        fg.0 * a + bg.0 * (1.0 - a),
        fg.1 * a + bg.1 * (1.0 - a),
        fg.2 * a + bg.2 * (1.0 - a),
    )
}

// ---------------------------------------------------------------------------
// Page content stream buffer

struct PageBuf {
    ops: String,
    has_content: bool,
}

impl PageBuf {
    fn new() -> Self {
        PageBuf {
            ops: String::with_capacity(4096),
            has_content: false,
        }
    }

    fn draw_text_ascii(&mut self, x: f64, y: f64, ascii: &str, font: Font, size: f64, color: Rgb) {
        if ascii.is_empty() {
            return;
        }
        let escaped = escape_pdf_literal(ascii);
        let _ = writeln!(
            self.ops,
            "BT {} {} Tf {} {} {} rg 1 0 0 1 {} {} Tm ({}) Tj ET",
            font.resource_name(),
            fmt_num(size),
            fmt_color(color.0),
            fmt_color(color.1),
            fmt_color(color.2),
            fmt_num(x),
            fmt_num(y),
            escaped,
        );
    }

    fn draw_text_right_ascii(
        &mut self,
        right_x: f64,
        y: f64,
        ascii: &str,
        font: Font,
        size: f64,
        color: Rgb,
    ) {
        let w = text_width(ascii, font, size);
        self.draw_text_ascii(right_x - w, y, ascii, font, size, color);
    }

    fn draw_text_center_ascii(
        &mut self,
        center_x: f64,
        y: f64,
        ascii: &str,
        font: Font,
        size: f64,
        color: Rgb,
    ) {
        let w = text_width(ascii, font, size);
        self.draw_text_ascii(center_x - w * 0.5, y, ascii, font, size, color);
    }

    fn draw_text_rotated_90_center(
        &mut self,
        x: f64,
        center_y: f64,
        raw: &str,
        font: Font,
        size: f64,
        color: Rgb,
    ) {
        let ascii = sanitize_pdf_text(raw);
        if ascii.is_empty() {
            return;
        }
        let w = text_width(&ascii, font, size);
        let escaped = escape_pdf_literal(&ascii);
        let _ = writeln!(
            self.ops,
            "q BT {} {} Tf {} {} {} rg 0 1 -1 0 {} {} Tm ({}) Tj ET Q",
            font.resource_name(),
            fmt_num(size),
            fmt_color(color.0),
            fmt_color(color.1),
            fmt_color(color.2),
            fmt_num(x),
            fmt_num(center_y - w * 0.5),
            escaped,
        );
    }

    fn fill_rect(&mut self, x: f64, y: f64, w: f64, h: f64, fill: Rgb) {
        let _ = writeln!(
            self.ops,
            "{} {} {} rg {} {} {} {} re f",
            fmt_color(fill.0),
            fmt_color(fill.1),
            fmt_color(fill.2),
            fmt_num(x),
            fmt_num(y),
            fmt_num(w),
            fmt_num(h),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_stroke_rect(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        fill: Rgb,
        stroke: Rgb,
        line_w: f64,
    ) {
        let _ = writeln!(
            self.ops,
            "{} {} {} rg {} {} {} RG {} w {} {} {} {} re B",
            fmt_color(fill.0),
            fmt_color(fill.1),
            fmt_color(fill.2),
            fmt_color(stroke.0),
            fmt_color(stroke.1),
            fmt_color(stroke.2),
            fmt_num(line_w),
            fmt_num(x),
            fmt_num(y),
            fmt_num(w),
            fmt_num(h),
        );
    }

    fn stroke_dashed_rect(&mut self, x: f64, y: f64, w: f64, h: f64, stroke: Rgb, line_w: f64) {
        let _ = writeln!(
            self.ops,
            "q {} {} {} RG {} w [4 3] 0 d {} {} {} {} re S Q",
            fmt_color(stroke.0),
            fmt_color(stroke.1),
            fmt_color(stroke.2),
            fmt_num(line_w),
            fmt_num(x),
            fmt_num(y),
            fmt_num(w),
            fmt_num(h),
        );
    }

    fn draw_line(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, stroke: Rgb, line_w: f64) {
        let _ = writeln!(
            self.ops,
            "{} {} {} RG {} w {} {} m {} {} l S",
            fmt_color(stroke.0),
            fmt_color(stroke.1),
            fmt_color(stroke.2),
            fmt_num(line_w),
            fmt_num(x1),
            fmt_num(y1),
            fmt_num(x2),
            fmt_num(y2),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_dashed_line(
        &mut self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        stroke: Rgb,
        line_w: f64,
        dash_on: f64,
        dash_off: f64,
    ) {
        let _ = writeln!(
            self.ops,
            "q {} {} {} RG {} w [{} {}] 0 d {} {} m {} {} l S Q",
            fmt_color(stroke.0),
            fmt_color(stroke.1),
            fmt_color(stroke.2),
            fmt_num(line_w),
            fmt_num(dash_on),
            fmt_num(dash_off),
            fmt_num(x1),
            fmt_num(y1),
            fmt_num(x2),
            fmt_num(y2),
        );
    }

    fn draw_polyline(&mut self, pts: &[(f64, f64)], stroke: Rgb, line_w: f64) {
        if pts.len() < 2 {
            return;
        }
        let _ = write!(
            self.ops,
            "q {} {} {} RG {} w 1 J 1 j {} {} m",
            fmt_color(stroke.0),
            fmt_color(stroke.1),
            fmt_color(stroke.2),
            fmt_num(line_w),
            fmt_num(pts[0].0),
            fmt_num(pts[0].1),
        );
        for &(x, y) in &pts[1..] {
            let _ = write!(self.ops, " {} {} l", fmt_num(x), fmt_num(y));
        }
        self.ops.push_str(" S Q\n");
    }

    fn draw_circle(
        &mut self,
        cx: f64,
        cy: f64,
        r: f64,
        fill: Option<Rgb>,
        stroke: Option<Rgb>,
        line_w: f64,
    ) {
        let k = 0.552_284_75 * r;
        let _ = write!(self.ops, "q");
        if let Some(f) = fill {
            let _ = write!(
                self.ops,
                " {} {} {} rg",
                fmt_color(f.0),
                fmt_color(f.1),
                fmt_color(f.2)
            );
        }
        if let Some(s) = stroke {
            let _ = write!(
                self.ops,
                " {} {} {} RG {} w",
                fmt_color(s.0),
                fmt_color(s.1),
                fmt_color(s.2),
                fmt_num(line_w)
            );
        }
        let op = match (fill.is_some(), stroke.is_some()) {
            (true, true) => "B",
            (true, false) => "f",
            (false, true) => "S",
            (false, false) => "n",
        };
        let _ = writeln!(
            self.ops,
            " {} {} m {} {} {} {} {} {} c {} {} {} {} {} {} c {} {} {} {} {} {} c {} {} {} {} {} {} c h {} Q",
            fmt_num(cx + r),
            fmt_num(cy),
            fmt_num(cx + r),
            fmt_num(cy + k),
            fmt_num(cx + k),
            fmt_num(cy + r),
            fmt_num(cx),
            fmt_num(cy + r),
            fmt_num(cx - k),
            fmt_num(cy + r),
            fmt_num(cx - r),
            fmt_num(cy + k),
            fmt_num(cx - r),
            fmt_num(cy),
            fmt_num(cx - r),
            fmt_num(cy - k),
            fmt_num(cx - k),
            fmt_num(cy - r),
            fmt_num(cx),
            fmt_num(cy - r),
            fmt_num(cx + k),
            fmt_num(cy - r),
            fmt_num(cx + r),
            fmt_num(cy - k),
            fmt_num(cx + r),
            fmt_num(cy),
            op,
        );
    }
}

// ---------------------------------------------------------------------------
// Document layout & pagination

struct PdfBuilder {
    pages: Vec<PageBuf>,
    cur: PageBuf,
    cursor_y: f64,
    pending_break: bool,
}

impl PdfBuilder {
    fn new() -> Self {
        PdfBuilder {
            pages: Vec::new(),
            cur: PageBuf::new(),
            cursor_y: TOP_Y,
            pending_break: false,
        }
    }

    fn flush_pending_break(&mut self) {
        if self.pending_break {
            self.pending_break = false;
            if self.cur.has_content {
                self.new_page();
            }
        }
    }

    fn new_page(&mut self) {
        let finished = std::mem::replace(&mut self.cur, PageBuf::new());
        self.pages.push(finished);
        self.cursor_y = TOP_Y;
        self.pending_break = false;
    }

    fn ensure_space(&mut self, needed: f64) {
        self.flush_pending_break();
        if self.cursor_y - needed < BOTTOM_Y && self.cur.has_content {
            self.new_page();
        }
    }

    fn render_document(&mut self, doc: &Document) {
        for item in &doc.items {
            match item {
                DocItem::Heading(h) => self.render_heading(h),
                DocItem::Text(t) => self.render_text(t),
                DocItem::Table(t) => self.render_table(t),
                DocItem::Chart(c) => self.render_chart(c),
                DocItem::PageBreak => {
                    self.pending_break = true;
                }
            }
        }
    }

    fn render_heading(&mut self, heading: &Heading) {
        let (size, space_before, rule_w) = match heading.level {
            0 | 1 => (16.0, 14.0, 0.85),
            2 => (13.0, 11.0, 0.55),
            _ => (11.0, 8.0, 0.40),
        };
        let line_h = size * 1.28;
        let lines = wrap_text(&heading.label, Font::HelveticaBold, size, CONTENT_W);
        let block_h = (lines.len() as f64) * line_h + 10.0;

        self.flush_pending_break();
        let pre = if self.cur.has_content {
            space_before
        } else {
            0.0
        };
        if self.cursor_y - pre - block_h - 18.0 < BOTTOM_Y && self.cur.has_content {
            self.new_page();
        } else {
            self.cursor_y -= pre;
        }

        for line in &lines {
            self.cursor_y -= line_h;
            self.cur.draw_text_ascii(
                CONTENT_X,
                self.cursor_y + size * 0.22,
                line,
                Font::HelveticaBold,
                size,
                INK_PRIMARY,
            );
            self.cur.has_content = true;
        }

        let rule_y = self.cursor_y - 2.0;
        self.cur.draw_line(
            CONTENT_X,
            rule_y,
            CONTENT_X + CONTENT_W,
            rule_y,
            RULE_MID,
            rule_w,
        );
        self.cursor_y -= 10.0;
    }

    fn render_text(&mut self, text: &str) {
        self.flush_pending_break();
        let size = 9.0;
        let line_h = 12.5;
        if self.cur.has_content && self.cursor_y < TOP_Y - 1.0 {
            self.cursor_y -= 4.0;
        }
        let lines = wrap_text(text, Font::Courier, size, CONTENT_W);
        for line in &lines {
            if self.cursor_y - line_h < BOTTOM_Y && self.cur.has_content {
                self.new_page();
            }
            self.cursor_y -= line_h;
            self.cur.draw_text_ascii(
                CONTENT_X,
                self.cursor_y + 3.0,
                line,
                Font::Courier,
                size,
                INK_PRIMARY,
            );
            self.cur.has_content = true;
        }
        self.cursor_y -= 6.0;
    }

    fn render_table(&mut self, table: &Table) {
        self.flush_pending_break();
        if self.cur.has_content && self.cursor_y < TOP_Y - 1.0 {
            self.cursor_y -= 8.0;
        }

        let title_size = 10.5;
        let title_line_h = 14.0;
        let title_lines = if table.title.is_empty() {
            Vec::new()
        } else {
            wrap_text(&table.title, Font::HelveticaBold, title_size, CONTENT_W)
        };

        let n_cols = table
            .column_titles
            .len()
            .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));

        if n_cols == 0 {
            let need = (title_lines.len() as f64) * title_line_h + 8.0;
            self.ensure_space(need);
            for line in &title_lines {
                self.cursor_y -= title_line_h;
                self.cur.draw_text_ascii(
                    CONTENT_X,
                    self.cursor_y + 3.0,
                    line,
                    Font::HelveticaBold,
                    title_size,
                    INK_PRIMARY,
                );
                self.cur.has_content = true;
            }
            self.render_footnotes(&table.footnotes);
            self.cursor_y -= 8.0;
            return;
        }

        let header_size = 8.5;
        let cell_size = 8.5;
        let pad_x = 4.5;

        let col_numeric = detect_numeric_columns(table, n_cols);
        let col_widths = compute_column_widths(table, n_cols, header_size, cell_size, pad_x);
        let total_w: f64 = col_widths.iter().sum();

        let headers: Vec<Vec<String>> = (0..n_cols)
            .map(|c| {
                let raw = table.column_titles.get(c).map(String::as_str).unwrap_or("");
                let max_w = (col_widths[c] - 2.0 * pad_x).max(12.0);
                wrap_text(raw, Font::HelveticaBold, header_size, max_w)
            })
            .collect();
        let header_lines_max = headers.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let header_h = (header_lines_max as f64 * 10.5 + 7.0).max(18.0);

        let title_h = (title_lines.len() as f64) * title_line_h
            + if title_lines.is_empty() { 0.0 } else { 3.0 };
        let min_first_block = title_h + header_h + 16.0;
        if self.cursor_y - min_first_block < BOTTOM_Y && self.cur.has_content {
            self.new_page();
        }

        // Draw table title.
        for line in &title_lines {
            self.cursor_y -= title_line_h;
            self.cur.draw_text_ascii(
                CONTENT_X,
                self.cursor_y + 3.0,
                line,
                Font::HelveticaBold,
                title_size,
                INK_PRIMARY,
            );
            self.cur.has_content = true;
        }
        if !title_lines.is_empty() {
            self.cursor_y -= 3.0;
        }

        self.draw_table_header_row(
            &headers,
            &col_widths,
            &col_numeric,
            total_w,
            header_h,
            header_size,
            pad_x,
        );

        let cont_title = if table.title.is_empty() {
            "Table (continued)".to_string()
        } else {
            format!("{} (continued)", sanitize_pdf_text(&table.title))
        };

        for (ri, row) in table.rows.iter().enumerate() {
            let mut wrapped_cells: Vec<(Vec<String>, bool)> = Vec::with_capacity(n_cols);
            let mut max_lines = 1usize;
            for (c, &col_w) in col_widths.iter().enumerate().take(n_cols) {
                let cell = row.get(c).unwrap_or(&Cell::Empty);
                let is_num = matches!(cell, Cell::Num(..));
                let raw = cell_text(cell);
                let max_w = (col_w - 2.0 * pad_x).max(12.0);
                let lines = if raw.is_empty() {
                    Vec::new()
                } else {
                    wrap_text(&raw, Font::Helvetica, cell_size, max_w)
                };
                max_lines = max_lines.max(lines.len());
                wrapped_cells.push((lines, is_num));
            }
            let row_h = (max_lines as f64 * 10.5 + 5.0).max(15.0);

            if self.cursor_y - row_h < BOTTOM_Y {
                // Close table on current page and continue on the next page with repeated headers.
                self.cur.draw_line(
                    CONTENT_X,
                    self.cursor_y,
                    CONTENT_X + total_w,
                    self.cursor_y,
                    RULE_DARK,
                    0.6,
                );
                self.new_page();
                let cont_lines =
                    wrap_sanitized_line(&cont_title, Font::HelveticaBold, 9.5, CONTENT_W);
                for cl in &cont_lines {
                    self.cursor_y -= 13.0;
                    self.cur.draw_text_ascii(
                        CONTENT_X,
                        self.cursor_y + 3.0,
                        cl,
                        Font::HelveticaBold,
                        9.5,
                        INK_MUTED,
                    );
                    self.cur.has_content = true;
                }
                self.cursor_y -= 2.0;
                self.draw_table_header_row(
                    &headers,
                    &col_widths,
                    &col_numeric,
                    total_w,
                    header_h,
                    header_size,
                    pad_x,
                );
            }

            let row_top = self.cursor_y;
            let row_bot = row_top - row_h;
            if ri % 2 == 1 {
                self.cur
                    .fill_rect(CONTENT_X, row_bot, total_w, row_h, TABLE_ZEBRA_BG);
            }

            let mut cx = CONTENT_X;
            for (c, (lines, is_num)) in wrapped_cells.iter().enumerate() {
                let cw = col_widths[c];
                for (li, line) in lines.iter().enumerate() {
                    let ly = row_top - 11.0 - (li as f64) * 10.5;
                    if *is_num {
                        self.cur.draw_text_right_ascii(
                            cx + cw - pad_x,
                            ly,
                            line,
                            Font::Helvetica,
                            cell_size,
                            INK_PRIMARY,
                        );
                    } else {
                        self.cur.draw_text_ascii(
                            cx + pad_x,
                            ly,
                            line,
                            Font::Helvetica,
                            cell_size,
                            INK_PRIMARY,
                        );
                    }
                }
                cx += cw;
            }

            self.cur.draw_line(
                CONTENT_X,
                row_bot,
                CONTENT_X + total_w,
                row_bot,
                RULE_LIGHT,
                0.35,
            );
            self.cursor_y = row_bot;
            self.cur.has_content = true;
        }

        // Crisp closing table bottom border.
        self.cur.draw_line(
            CONTENT_X,
            self.cursor_y,
            CONTENT_X + total_w,
            self.cursor_y,
            RULE_DARK,
            0.75,
        );

        self.render_footnotes(&table.footnotes);
        self.cursor_y -= 10.0;
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_table_header_row(
        &mut self,
        headers: &[Vec<String>],
        col_widths: &[f64],
        col_numeric: &[bool],
        total_w: f64,
        header_h: f64,
        header_size: f64,
        pad_x: f64,
    ) {
        let top = self.cursor_y;
        let bot = top - header_h;
        self.cur
            .fill_rect(CONTENT_X, bot, total_w, header_h, TABLE_HEADER_BG);
        self.cur
            .draw_line(CONTENT_X, top, CONTENT_X + total_w, top, RULE_DARK, 0.8);
        self.cur
            .draw_line(CONTENT_X, bot, CONTENT_X + total_w, bot, RULE_DARK, 0.7);

        let mut cx = CONTENT_X;
        for (c, lines) in headers.iter().enumerate() {
            let cw = col_widths[c];
            let right_align = col_numeric.get(c).copied().unwrap_or(false);
            for (li, line) in lines.iter().enumerate() {
                let ly = top - 12.0 - (li as f64) * 10.5;
                if right_align {
                    self.cur.draw_text_right_ascii(
                        cx + cw - pad_x,
                        ly,
                        line,
                        Font::HelveticaBold,
                        header_size,
                        INK_PRIMARY,
                    );
                } else {
                    self.cur.draw_text_ascii(
                        cx + pad_x,
                        ly,
                        line,
                        Font::HelveticaBold,
                        header_size,
                        INK_PRIMARY,
                    );
                }
            }
            cx += cw;
        }

        self.cursor_y = bot;
        self.cur.has_content = true;
    }

    fn render_footnotes(&mut self, footnotes: &[String]) {
        if footnotes.is_empty() {
            return;
        }
        self.cursor_y -= 4.0;
        let size = 8.0;
        let line_h = 10.5;
        for note in footnotes {
            let lines = wrap_text(note, Font::Helvetica, size, CONTENT_W - 8.0);
            for line in &lines {
                if self.cursor_y - line_h < BOTTOM_Y && self.cur.has_content {
                    self.new_page();
                }
                self.cursor_y -= line_h;
                self.cur.draw_text_ascii(
                    CONTENT_X + 2.0,
                    self.cursor_y + 2.0,
                    line,
                    Font::Helvetica,
                    size,
                    INK_MUTED,
                );
                self.cur.has_content = true;
            }
        }
    }

    fn render_chart(&mut self, chart: &Chart) {
        self.flush_pending_break();
        let chart_h = 246.0;
        let pre = if self.cur.has_content && self.cursor_y < TOP_Y - 1.0 {
            8.0
        } else {
            0.0
        };
        if self.cursor_y - pre - chart_h < BOTTOM_Y && self.cur.has_content {
            self.new_page();
        } else {
            self.cursor_y -= pre;
        }

        let box_top = self.cursor_y;
        let box_bot = box_top - chart_h;
        draw_pdf_chart(&mut self.cur, chart, CONTENT_X, box_bot, CONTENT_W, chart_h);
        self.cur.has_content = true;
        self.cursor_y = box_bot - 12.0;
    }

    fn finish(mut self) -> Vec<u8> {
        if self.cur.has_content || self.pages.is_empty() {
            self.pages.push(self.cur);
        }

        let total_pages = self.pages.len();
        for (idx, page) in self.pages.iter_mut().enumerate() {
            // Running header
            page.draw_text_ascii(
                CONTENT_X,
                HEADER_Y,
                "Stubhead Statistical Report",
                Font::Helvetica,
                8.0,
                INK_SUBTLE,
            );
            page.draw_line(
                CONTENT_X,
                HEADER_RULE_Y,
                CONTENT_X + CONTENT_W,
                HEADER_RULE_Y,
                RULE_LIGHT,
                0.5,
            );
            // Running footer with Page N of M
            page.draw_line(
                CONTENT_X,
                FOOTER_RULE_Y,
                CONTENT_X + CONTENT_W,
                FOOTER_RULE_Y,
                RULE_LIGHT,
                0.5,
            );
            let page_label = format!("Page {} of {}", idx + 1, total_pages);
            page.draw_text_right_ascii(
                CONTENT_X + CONTENT_W,
                FOOTER_Y,
                &page_label,
                Font::Helvetica,
                8.5,
                INK_SUBTLE,
            );
        }

        serialize_pdf_1_4(&self.pages)
    }
}

fn detect_numeric_columns(table: &Table, n_cols: usize) -> Vec<bool> {
    let mut has_num = vec![false; n_cols];
    let mut has_text = vec![false; n_cols];
    for row in &table.rows {
        for (c, cell) in row.iter().enumerate().take(n_cols) {
            match cell {
                Cell::Num(..) => has_num[c] = true,
                Cell::Text(s) if !s.trim().is_empty() => has_text[c] = true,
                _ => {}
            }
        }
    }
    (0..n_cols).map(|c| has_num[c] && !has_text[c]).collect()
}

fn compute_column_widths(
    table: &Table,
    n_cols: usize,
    header_size: f64,
    cell_size: f64,
    pad_x: f64,
) -> Vec<f64> {
    let mut desired = vec![24.0f64; n_cols];
    for (c, title) in table.column_titles.iter().enumerate().take(n_cols) {
        let clean = sanitize_pdf_text(title);
        let w = text_width(&clean, Font::HelveticaBold, header_size) + 2.0 * pad_x + 4.0;
        desired[c] = desired[c].max(w.min(CONTENT_W * 0.45));
    }
    for row in &table.rows {
        for (c, cell) in row.iter().enumerate().take(n_cols) {
            let clean = sanitize_pdf_text(&cell_text(cell));
            if clean.is_empty() {
                continue;
            }
            let w = text_width(&clean, Font::Helvetica, cell_size) + 2.0 * pad_x + 4.0;
            desired[c] = desired[c].max(w.min(CONTENT_W * 0.45));
        }
    }

    let sum: f64 = desired.iter().sum();
    if sum <= 1e-6 {
        return vec![CONTENT_W / (n_cols as f64); n_cols];
    }

    let min_w = (CONTENT_W / (n_cols as f64)).min(34.0);
    if sum > CONTENT_W {
        let mut widths: Vec<f64> = desired
            .iter()
            .map(|&w| (w * CONTENT_W / sum).max(min_w))
            .collect();
        let new_sum: f64 = widths.iter().sum();
        if new_sum > CONTENT_W {
            let scale = CONTENT_W / new_sum;
            for w in &mut widths {
                *w *= scale;
            }
        }
        widths
    } else {
        // Scale up cleanly to fill the editorial column width.
        let scale = CONTENT_W / sum;
        desired.into_iter().map(|w| w * scale).collect()
    }
}

// ---------------------------------------------------------------------------
// Native PDF vector chart rendering (all 6 ChartKind variants)

#[derive(Clone, Copy)]
struct PdfPlotArea {
    left: f64,
    bottom: f64,
    right: f64,
    top: f64,
}

impl PdfPlotArea {
    fn width(&self) -> f64 {
        (self.right - self.left).max(1.0)
    }

    fn height(&self) -> f64 {
        (self.top - self.bottom).max(1.0)
    }

    fn x_to_pt(&self, val: f64, scale: &NiceScale) -> f64 {
        let span = (scale.max - scale.min).max(1e-12);
        self.left + ((val - scale.min) / span) * self.width()
    }

    fn y_to_pt(&self, val: f64, scale: &NiceScale) -> f64 {
        let span = (scale.max - scale.min).max(1e-12);
        self.bottom + ((val - scale.min) / span) * self.height()
    }
}

fn draw_pdf_chart(page: &mut PageBuf, chart: &Chart, x: f64, y: f64, w: f64, h: f64) {
    // Warm-paper card frame.
    page.fill_stroke_rect(x, y, w, h, BG_PAPER, RULE_LIGHT, 0.75);

    let title_text = if chart.title.is_empty() {
        format!("{} chart", crate::charts::chart_kind_label(&chart.kind))
    } else {
        chart.title.clone()
    };
    let title_ascii = truncate_to_width(&title_text, Font::HelveticaBold, 11.0, w - 28.0);
    page.draw_text_ascii(
        x + 14.0,
        y + h - 20.0,
        &title_ascii,
        Font::HelveticaBold,
        11.0,
        INK_PRIMARY,
    );

    let mut top_y = y + h - 30.0;
    if let Some(sub) = chart.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        let sub_ascii = truncate_to_width(sub, Font::Helvetica, 8.5, w - 28.0);
        page.draw_text_ascii(
            x + 14.0,
            y + h - 33.0,
            &sub_ascii,
            Font::Helvetica,
            8.5,
            INK_MUTED,
        );
        top_y = y + h - 42.0;
    }

    let show_legend =
        chart.series.len() > 1 && !matches!(chart.kind, ChartKind::Histogram | ChartKind::Boxplot);
    if show_legend {
        draw_pdf_legend(page, &chart.series, x + 14.0, top_y - 4.0, w - 28.0);
        top_y -= 16.0;
    }

    match chart.kind {
        ChartKind::Bar => draw_pdf_bar(page, chart, x, y, w, top_y),
        ChartKind::Line => draw_pdf_line(page, chart, x, y, w, top_y),
        ChartKind::Histogram => draw_pdf_histogram(page, chart, x, y, w, top_y),
        ChartKind::Scatter => draw_pdf_scatter(page, chart, x, y, w, top_y),
        ChartKind::Boxplot => draw_pdf_boxplot(page, chart, x, y, w, top_y),
        ChartKind::QqPlot => draw_pdf_qq_plot(page, chart, x, y, w, top_y),
    }
}

fn draw_pdf_legend(
    page: &mut PageBuf,
    series: &[stubhead_core::ChartSeries],
    x0: f64,
    baseline_y: f64,
    max_w: f64,
) {
    let mut cx = x0;
    let right_lim = x0 + max_w;
    for (idx, s) in series.iter().enumerate() {
        let label = if s.name.is_empty() {
            format!("Series {}", idx + 1)
        } else {
            s.name.clone()
        };
        let label_ascii = truncate_to_width(&label, Font::Helvetica, 8.0, 110.0);
        let item_w = 12.0 + text_width(&label_ascii, Font::Helvetica, 8.0) + 12.0;
        if cx + item_w > right_lim && cx > x0 {
            break;
        }
        let rgb = palette_rgb(idx);
        page.fill_rect(cx, baseline_y - 1.0, 7.0, 7.0, rgb);
        page.draw_text_ascii(
            cx + 10.0,
            baseline_y,
            &label_ascii,
            Font::Helvetica,
            8.0,
            INK_PRIMARY,
        );
        cx += item_w;
    }
}

fn draw_pdf_empty_chart(page: &mut PageBuf, x: f64, y: f64, w: f64, top_y: f64) {
    let left = x + 44.0;
    let right = x + w - 18.0;
    let bottom = y + 30.0;
    let top = (top_y - 4.0).max(bottom + 24.0);
    page.stroke_dashed_rect(left, bottom, right - left, top - bottom, RULE_MID, 0.75);
    page.draw_text_center_ascii(
        (left + right) * 0.5,
        (bottom + top) * 0.5 - 3.0,
        "No data to display",
        Font::Helvetica,
        9.0,
        INK_MUTED,
    );
}

fn pdf_left_margin(scale: &NiceScale, has_y_label: bool) -> f64 {
    let max_w = scale
        .ticks
        .iter()
        .map(|&v| text_width(&fmt_tick(v), Font::Helvetica, 7.5))
        .fold(16.0f64, f64::max);
    let label_pad = if has_y_label { 18.0 } else { 6.0 };
    (max_w + label_pad + 14.0).clamp(44.0, 82.0)
}

fn draw_pdf_y_axis(
    page: &mut PageBuf,
    plot: PdfPlotArea,
    card_x: f64,
    scale: &NiceScale,
    y_label: &str,
) {
    for &tick in &scale.ticks {
        let py = plot.y_to_pt(tick, scale);
        let is_zero = tick.abs() < 1e-12 && scale.min < 0.0 && scale.max > 0.0;
        let (color, lw) = if is_zero {
            (ZERO_LINE_RGB, 0.85)
        } else {
            (RULE_LIGHT, 0.5)
        };
        page.draw_line(plot.left, py, plot.right, py, color, lw);
        page.draw_text_right_ascii(
            plot.left - 5.0,
            py - 2.5,
            &fmt_tick(tick),
            Font::Helvetica,
            7.5,
            INK_MUTED,
        );
    }
    // Y-axis spine.
    page.draw_line(plot.left, plot.bottom, plot.left, plot.top, AXIS_RGB, 0.75);
    // Zero baseline if 0 is inside range but not a tick.
    if scale.min < 0.0 && scale.max > 0.0 && !scale.ticks.iter().any(|&t| t.abs() < 1e-12) {
        let zy = plot.y_to_pt(0.0, scale);
        page.draw_line(plot.left, zy, plot.right, zy, ZERO_LINE_RGB, 0.85);
    }
    if !y_label.is_empty() {
        page.draw_text_rotated_90_center(
            card_x + 13.0,
            (plot.bottom + plot.top) * 0.5,
            y_label,
            Font::HelveticaBold,
            8.0,
            INK_PRIMARY,
        );
    }
}

fn draw_pdf_numeric_x_axis(
    page: &mut PageBuf,
    plot: PdfPlotArea,
    card_y: f64,
    scale: &NiceScale,
    x_label: &str,
    vertical_grid: bool,
) {
    for &tick in &scale.ticks {
        let px = plot.x_to_pt(tick, scale);
        if vertical_grid {
            let is_zero = tick.abs() < 1e-12 && scale.min < 0.0 && scale.max > 0.0;
            let color = if is_zero { ZERO_LINE_RGB } else { RULE_LIGHT };
            page.draw_line(px, plot.bottom, px, plot.top, color, 0.5);
        }
        page.draw_line(px, plot.bottom, px, plot.bottom - 3.0, AXIS_RGB, 0.65);
        page.draw_text_center_ascii(
            px,
            plot.bottom - 11.5,
            &fmt_tick(tick),
            Font::Helvetica,
            7.5,
            INK_MUTED,
        );
    }
    page.draw_line(
        plot.left,
        plot.bottom,
        plot.right,
        plot.bottom,
        AXIS_RGB,
        0.75,
    );
    draw_pdf_x_label(page, plot, card_y, x_label);
}

fn draw_pdf_categorical_x_axis(
    page: &mut PageBuf,
    plot: PdfPlotArea,
    card_y: f64,
    labels: &[String],
    centers: &[f64],
    x_label: &str,
) {
    page.draw_line(
        plot.left,
        plot.bottom,
        plot.right,
        plot.bottom,
        AXIS_RGB,
        0.75,
    );
    let slot_w = if centers.len() > 1 {
        (centers[1] - centers[0]).abs().max(24.0)
    } else {
        plot.width().min(120.0)
    };
    let max_lbl_w = (slot_w - 4.0).clamp(24.0, 96.0);
    for (label, &cx) in labels.iter().zip(centers.iter()) {
        page.draw_line(cx, plot.bottom, cx, plot.bottom - 3.0, AXIS_RGB, 0.65);
        let txt = truncate_to_width(label, Font::Helvetica, 7.5, max_lbl_w);
        page.draw_text_center_ascii(
            cx,
            plot.bottom - 11.5,
            &txt,
            Font::Helvetica,
            7.5,
            INK_MUTED,
        );
    }
    draw_pdf_x_label(page, plot, card_y, x_label);
}

fn draw_pdf_x_label(page: &mut PageBuf, plot: PdfPlotArea, card_y: f64, x_label: &str) {
    if !x_label.is_empty() {
        let lbl = truncate_to_width(x_label, Font::HelveticaBold, 8.0, plot.width());
        page.draw_text_center_ascii(
            (plot.left + plot.right) * 0.5,
            card_y + 7.5,
            &lbl,
            Font::HelveticaBold,
            8.0,
            INK_PRIMARY,
        );
    }
}

fn draw_pdf_bar(page: &mut PageBuf, chart: &Chart, x: f64, y: f64, w: f64, top_y: f64) {
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    let mut n_cats = 0usize;
    for s in &chart.series {
        n_cats = n_cats.max(s.categories.len()).max(s.y.len());
        for &v in &s.y {
            if v.is_finite() {
                y_min = y_min.min(v);
                y_max = y_max.max(v);
            }
        }
    }
    if n_cats == 0 || !y_min.is_finite() || !y_max.is_finite() {
        draw_pdf_empty_chart(page, x, y, w, top_y);
        return;
    }

    let categories: Vec<String> = (0..n_cats)
        .map(|i| {
            chart
                .series
                .iter()
                .find_map(|s| s.categories.get(i).filter(|c| !c.is_empty()).cloned())
                .unwrap_or_else(|| (i + 1).to_string())
        })
        .collect();

    let y_scale = NiceScale::new(y_min, y_max, 5, true, 0.0);
    let left_pad = pdf_left_margin(&y_scale, !chart.y_label.is_empty());
    let bottom_pad = if chart.x_label.is_empty() { 24.0 } else { 34.0 };
    let plot = PdfPlotArea {
        left: x + left_pad,
        bottom: y + bottom_pad,
        right: x + w - 16.0,
        top: (top_y - 4.0).max(y + bottom_pad + 30.0),
    };

    draw_pdf_y_axis(page, plot, x, &y_scale, &chart.y_label);
    let band_w = plot.width() / (n_cats as f64);
    let centers: Vec<f64> = (0..n_cats)
        .map(|i| plot.left + (i as f64 + 0.5) * band_w)
        .collect();
    draw_pdf_categorical_x_axis(page, plot, y, &categories, &centers, &chart.x_label);

    let n_series = chart.series.len().max(1);
    let group_pad = (band_w * 0.16).clamp(2.0, 16.0);
    let group_w = (band_w - 2.0 * group_pad).max(2.0);
    let inner_gap = if n_series > 1 {
        (group_w * 0.08).clamp(1.0, 4.0)
    } else {
        0.0
    };
    let bar_w =
        ((group_w - inner_gap * (n_series.saturating_sub(1) as f64)) / (n_series as f64)).max(1.0);
    let zero_y = plot.y_to_pt(0.0, &y_scale);

    for (si, s) in chart.series.iter().enumerate() {
        let rgb = palette_rgb(si);
        for ci in 0..n_cats {
            let Some(&val) = s.y.get(ci) else { continue };
            if !val.is_finite() {
                continue;
            }
            let bx =
                plot.left + (ci as f64) * band_w + group_pad + (si as f64) * (bar_w + inner_gap);
            let vy = plot.y_to_pt(val, &y_scale);
            let (by, bh) = if val >= 0.0 {
                (zero_y, (vy - zero_y).max(0.5))
            } else {
                (vy, (zero_y - vy).max(0.5))
            };
            page.fill_rect(bx, by, bar_w, bh, rgb);
        }
    }
}

fn draw_pdf_line(page: &mut PageBuf, chart: &Chart, x: f64, y: f64, w: f64, top_y: f64) {
    let numeric_x = chart.series.iter().all(|s| s.categories.is_empty())
        && chart.series.iter().any(|s| !s.x.is_empty());

    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut max_len = 0usize;

    for s in &chart.series {
        if numeric_x {
            let n = s.x.len().min(s.y.len());
            for i in 0..n {
                if s.x[i].is_finite() && s.y[i].is_finite() {
                    x_min = x_min.min(s.x[i]);
                    x_max = x_max.max(s.x[i]);
                    y_min = y_min.min(s.y[i]);
                    y_max = y_max.max(s.y[i]);
                }
            }
        } else {
            max_len = max_len.max(s.y.len()).max(s.categories.len());
            for &yv in &s.y {
                if yv.is_finite() {
                    y_min = y_min.min(yv);
                    y_max = y_max.max(yv);
                }
            }
        }
    }

    if !y_min.is_finite()
        || !y_max.is_finite()
        || (numeric_x && (!x_min.is_finite() || !x_max.is_finite()))
    {
        draw_pdf_empty_chart(page, x, y, w, top_y);
        return;
    }

    let y_scale = NiceScale::new(y_min, y_max, 5, false, 0.08);
    let left_pad = pdf_left_margin(&y_scale, !chart.y_label.is_empty());
    let bottom_pad = if chart.x_label.is_empty() { 24.0 } else { 34.0 };
    let plot = PdfPlotArea {
        left: x + left_pad,
        bottom: y + bottom_pad,
        right: x + w - 16.0,
        top: (top_y - 4.0).max(y + bottom_pad + 30.0),
    };
    draw_pdf_y_axis(page, plot, x, &y_scale, &chart.y_label);

    if numeric_x {
        let x_scale = NiceScale::new(x_min, x_max, 6, false, 0.05);
        draw_pdf_numeric_x_axis(page, plot, y, &x_scale, &chart.x_label, false);

        for (si, s) in chart.series.iter().enumerate() {
            let rgb = palette_rgb(si);
            let n = s.x.len().min(s.y.len());
            let mut seg = Vec::new();
            let mut all_pts = Vec::new();
            for i in 0..n {
                if s.x[i].is_finite() && s.y[i].is_finite() {
                    let pt = (
                        plot.x_to_pt(s.x[i], &x_scale),
                        plot.y_to_pt(s.y[i], &y_scale),
                    );
                    seg.push(pt);
                    all_pts.push(pt);
                } else if seg.len() >= 2 {
                    page.draw_polyline(&seg, rgb, 1.6);
                    seg.clear();
                } else {
                    seg.clear();
                }
            }
            if seg.len() >= 2 {
                page.draw_polyline(&seg, rgb, 1.6);
            }
            for (px, py) in all_pts {
                page.draw_circle(px, py, 2.6, Some(rgb), Some(BG_PAPER), 0.8);
            }
        }
    } else {
        let categories: Vec<String> = (0..max_len)
            .map(|i| {
                chart
                    .series
                    .iter()
                    .find_map(|s| s.categories.get(i).filter(|c| !c.is_empty()).cloned())
                    .unwrap_or_else(|| (i + 1).to_string())
            })
            .collect();
        let centers: Vec<f64> = if max_len <= 1 {
            vec![(plot.left + plot.right) * 0.5]
        } else {
            let side_pad = (plot.width() / (max_len as f64) * 0.35).min(24.0);
            let usable = (plot.width() - 2.0 * side_pad).max(1.0);
            (0..max_len)
                .map(|i| plot.left + side_pad + (i as f64 / (max_len - 1) as f64) * usable)
                .collect()
        };
        draw_pdf_categorical_x_axis(page, plot, y, &categories, &centers, &chart.x_label);

        for (si, s) in chart.series.iter().enumerate() {
            let rgb = palette_rgb(si);
            let mut seg = Vec::new();
            let mut all_pts = Vec::new();
            for (i, &px) in centers.iter().enumerate() {
                if let Some(&yv) = s.y.get(i)
                    && yv.is_finite()
                {
                    let pt = (px, plot.y_to_pt(yv, &y_scale));
                    seg.push(pt);
                    all_pts.push(pt);
                } else {
                    if seg.len() >= 2 {
                        page.draw_polyline(&seg, rgb, 1.6);
                    }
                    seg.clear();
                }
            }
            if seg.len() >= 2 {
                page.draw_polyline(&seg, rgb, 1.6);
            }
            for (px, py) in all_pts {
                page.draw_circle(px, py, 2.6, Some(rgb), Some(BG_PAPER), 0.8);
            }
        }
    }
}

fn draw_pdf_histogram(page: &mut PageBuf, chart: &Chart, x: f64, y: f64, w: f64, top_y: f64) {
    let Some(series) = chart.series.first() else {
        draw_pdf_empty_chart(page, x, y, w, top_y);
        return;
    };
    let n = series.y.len();
    let mut y_max = f64::NEG_INFINITY;
    for &c in &series.y {
        if c.is_finite() {
            y_max = y_max.max(c);
        }
    }
    if n == 0 || !y_max.is_finite() {
        draw_pdf_empty_chart(page, x, y, w, top_y);
        return;
    }

    let y_scale = NiceScale::new(0.0, y_max.max(0.0), 5, true, 0.0);
    let left_pad = pdf_left_margin(&y_scale, !chart.y_label.is_empty());
    let bottom_pad = if chart.x_label.is_empty() { 24.0 } else { 34.0 };
    let plot = PdfPlotArea {
        left: x + left_pad,
        bottom: y + bottom_pad,
        right: x + w - 16.0,
        top: (top_y - 4.0).max(y + bottom_pad + 30.0),
    };
    draw_pdf_y_axis(page, plot, x, &y_scale, &chart.y_label);

    let numeric_edges = if series.x.len() == n
        && n >= 2
        && series.x.iter().all(|v| v.is_finite())
        && series.x.windows(2).all(|p| p[1] > p[0])
    {
        let mut edges = Vec::with_capacity(n + 1);
        edges.push(series.x[0] - 0.5 * (series.x[1] - series.x[0]));
        for i in 1..n {
            edges.push(0.5 * (series.x[i - 1] + series.x[i]));
        }
        edges.push(series.x[n - 1] + 0.5 * (series.x[n - 1] - series.x[n - 2]));
        Some(edges)
    } else {
        None
    };

    let rgb = palette_rgb(0);
    let zero_y = plot.y_to_pt(0.0, &y_scale);

    if let Some(edges) = numeric_edges {
        let x_scale = NiceScale::new(edges[0], edges[n], 6, false, 0.0);
        draw_pdf_numeric_x_axis(page, plot, y, &x_scale, &chart.x_label, false);
        for i in 0..n {
            let count = series.y[i];
            if !count.is_finite() {
                continue;
            }
            let x0 = plot.x_to_pt(edges[i], &x_scale);
            let x1 = plot.x_to_pt(edges[i + 1], &x_scale);
            let vy = plot.y_to_pt(count.max(0.0), &y_scale);
            let bh = (vy - zero_y).max(0.0);
            if bh > 0.0 {
                page.fill_stroke_rect(x0, zero_y, (x1 - x0).max(1.0), bh, rgb, BG_PAPER, 0.75);
            }
        }
    } else {
        let bw = plot.width() / (n as f64);
        let labels: Vec<String> = (0..n)
            .map(|i| {
                series
                    .categories
                    .get(i)
                    .filter(|c| !c.is_empty())
                    .cloned()
                    .unwrap_or_else(|| (i + 1).to_string())
            })
            .collect();
        let centers: Vec<f64> = (0..n).map(|i| plot.left + (i as f64 + 0.5) * bw).collect();
        draw_pdf_categorical_x_axis(page, plot, y, &labels, &centers, &chart.x_label);
        for (i, &count) in series.y.iter().enumerate().take(n) {
            if !count.is_finite() {
                continue;
            }
            let x0 = plot.left + (i as f64) * bw;
            let vy = plot.y_to_pt(count.max(0.0), &y_scale);
            let bh = (vy - zero_y).max(0.0);
            if bh > 0.0 {
                page.fill_stroke_rect(x0, zero_y, bw.max(1.0), bh, rgb, BG_PAPER, 0.75);
            }
        }
    }
}

fn draw_pdf_scatter(page: &mut PageBuf, chart: &Chart, x: f64, y: f64, w: f64, top_y: f64) {
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for s in &chart.series {
        let n = s.x.len().min(s.y.len());
        for i in 0..n {
            if s.x[i].is_finite() && s.y[i].is_finite() {
                x_min = x_min.min(s.x[i]);
                x_max = x_max.max(s.x[i]);
                y_min = y_min.min(s.y[i]);
                y_max = y_max.max(s.y[i]);
            }
        }
    }
    if !x_min.is_finite() || !x_max.is_finite() || !y_min.is_finite() || !y_max.is_finite() {
        draw_pdf_empty_chart(page, x, y, w, top_y);
        return;
    }

    let x_scale = NiceScale::new(x_min, x_max, 6, false, 0.06);
    let y_scale = NiceScale::new(y_min, y_max, 5, false, 0.08);
    let left_pad = pdf_left_margin(&y_scale, !chart.y_label.is_empty());
    let bottom_pad = if chart.x_label.is_empty() { 24.0 } else { 34.0 };
    let plot = PdfPlotArea {
        left: x + left_pad,
        bottom: y + bottom_pad,
        right: x + w - 16.0,
        top: (top_y - 4.0).max(y + bottom_pad + 30.0),
    };
    draw_pdf_y_axis(page, plot, x, &y_scale, &chart.y_label);
    draw_pdf_numeric_x_axis(page, plot, y, &x_scale, &chart.x_label, true);

    for (si, s) in chart.series.iter().enumerate() {
        let rgb = palette_rgb(si);
        let n = s.x.len().min(s.y.len());
        for i in 0..n {
            if s.x[i].is_finite() && s.y[i].is_finite() {
                let px = plot.x_to_pt(s.x[i], &x_scale);
                let py = plot.y_to_pt(s.y[i], &y_scale);
                page.draw_circle(px, py, 2.8, Some(rgb), Some(BG_PAPER), 0.7);
            }
        }
    }
}

fn draw_pdf_boxplot(page: &mut PageBuf, chart: &Chart, x: f64, y: f64, w: f64, top_y: f64) {
    let groups = extract_boxplot_groups(chart);
    if groups.is_empty() {
        draw_pdf_empty_chart(page, x, y, w, top_y);
        return;
    }

    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for g in &groups {
        for v in [g.min_w, g.q1, g.median, g.q3, g.max_w]
            .into_iter()
            .chain(g.outliers.iter().copied())
        {
            if v.is_finite() {
                y_min = y_min.min(v);
                y_max = y_max.max(v);
            }
        }
    }
    if !y_min.is_finite() || !y_max.is_finite() {
        draw_pdf_empty_chart(page, x, y, w, top_y);
        return;
    }

    let y_scale = NiceScale::new(y_min, y_max, 5, false, 0.08);
    let left_pad = pdf_left_margin(&y_scale, !chart.y_label.is_empty());
    let bottom_pad = if chart.x_label.is_empty() { 24.0 } else { 34.0 };
    let plot = PdfPlotArea {
        left: x + left_pad,
        bottom: y + bottom_pad,
        right: x + w - 16.0,
        top: (top_y - 4.0).max(y + bottom_pad + 30.0),
    };
    draw_pdf_y_axis(page, plot, x, &y_scale, &chart.y_label);

    let labels: Vec<String> = groups.iter().map(|g| g.label.clone()).collect();
    let band_w = plot.width() / (groups.len() as f64);
    let centers: Vec<f64> = (0..groups.len())
        .map(|i| plot.left + (i as f64 + 0.5) * band_w)
        .collect();
    draw_pdf_categorical_x_axis(page, plot, y, &labels, &centers, &chart.x_label);

    let box_w = (band_w * 0.44).clamp(12.0, 48.0);
    let cap_w = (box_w * 0.5).clamp(6.0, 26.0);

    for (gi, g) in groups.iter().enumerate() {
        let rgb = palette_rgb(gi);
        let fill_rgb = blend_rgb(rgb, BG_PAPER, 0.22);
        let cx = centers[gi];

        let py_min = plot.y_to_pt(g.min_w, &y_scale);
        let py_q1 = plot.y_to_pt(g.q1, &y_scale);
        let py_med = plot.y_to_pt(g.median, &y_scale);
        let py_q3 = plot.y_to_pt(g.q3, &y_scale);
        let py_max = plot.y_to_pt(g.max_w, &y_scale);

        let box_bot = py_q1.min(py_q3);
        let box_top = py_q1.max(py_q3);
        let box_h = (box_top - box_bot).max(1.0);

        // Whisker stems and caps.
        page.draw_line(cx, box_top, cx, py_max, rgb, 1.1);
        page.draw_line(cx, py_min, cx, box_bot, rgb, 1.1);
        page.draw_line(cx - cap_w * 0.5, py_max, cx + cap_w * 0.5, py_max, rgb, 1.1);
        page.draw_line(cx - cap_w * 0.5, py_min, cx + cap_w * 0.5, py_min, rgb, 1.1);

        // IQR box + bold median.
        page.fill_stroke_rect(cx - box_w * 0.5, box_bot, box_w, box_h, fill_rgb, rgb, 1.25);
        page.draw_line(cx - box_w * 0.5, py_med, cx + box_w * 0.5, py_med, rgb, 2.2);

        // Outliers.
        for &ov in &g.outliers {
            let oy = plot.y_to_pt(ov, &y_scale);
            page.draw_circle(cx, oy, 2.4, Some(BG_PAPER), Some(rgb), 1.1);
        }
    }
}

fn draw_pdf_qq_plot(page: &mut PageBuf, chart: &Chart, x: f64, y: f64, w: f64, top_y: f64) {
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for s in &chart.series {
        let n = s.x.len().min(s.y.len());
        for i in 0..n {
            if s.x[i].is_finite() && s.y[i].is_finite() {
                x_min = x_min.min(s.x[i]);
                x_max = x_max.max(s.x[i]);
                y_min = y_min.min(s.y[i]);
                y_max = y_max.max(s.y[i]);
            }
        }
    }
    if !x_min.is_finite() || !x_max.is_finite() || !y_min.is_finite() || !y_max.is_finite() {
        draw_pdf_empty_chart(page, x, y, w, top_y);
        return;
    }

    let x_scale = NiceScale::new(x_min, x_max, 6, false, 0.06);
    let y_scale = NiceScale::new(y_min, y_max, 5, false, 0.08);
    let left_pad = pdf_left_margin(&y_scale, true);
    let bottom_pad = 34.0;
    let plot = PdfPlotArea {
        left: x + left_pad,
        bottom: y + bottom_pad,
        right: x + w - 16.0,
        top: (top_y - 4.0).max(y + bottom_pad + 30.0),
    };

    let x_label = if chart.x_label.is_empty() {
        "Theoretical Quantiles"
    } else {
        &chart.x_label
    };
    let y_label = if chart.y_label.is_empty() {
        "Observed Values"
    } else {
        &chart.y_label
    };

    draw_pdf_y_axis(page, plot, x, &y_scale, y_label);
    draw_pdf_numeric_x_axis(page, plot, y, &x_scale, x_label, true);

    for (si, s) in chart.series.iter().enumerate() {
        let rgb = palette_rgb(si);
        let ref_rgb = if chart.series.len() == 1 {
            palette_rgb(1)
        } else {
            rgb
        };
        if let Some((slope, intercept)) = qq_reference_line(&s.x, &s.y)
            && let Some((ax, ay, bx, by)) = clip_line_to_rect(
                slope,
                intercept,
                x_scale.min,
                x_scale.max,
                y_scale.min,
                y_scale.max,
            )
        {
            page.draw_dashed_line(
                plot.x_to_pt(ax, &x_scale),
                plot.y_to_pt(ay, &y_scale),
                plot.x_to_pt(bx, &x_scale),
                plot.y_to_pt(by, &y_scale),
                ref_rgb,
                1.2,
                5.0,
                3.0,
            );
        }
        let n = s.x.len().min(s.y.len());
        for i in 0..n {
            if s.x[i].is_finite() && s.y[i].is_finite() {
                let px = plot.x_to_pt(s.x[i], &x_scale);
                let py = plot.y_to_pt(s.y[i], &y_scale);
                page.draw_circle(px, py, 2.7, Some(rgb), Some(BG_PAPER), 0.7);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// PDF 1.4 binary serialization with exact byte offsets in xref

fn serialize_pdf_1_4(pages: &[PageBuf]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8192 + pages.len() * 4096);
    out.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n");

    let n_pages = pages.len();
    // Object layout:
    //   1: Catalog
    //   2: Pages
    //   3: Font /F1 Helvetica
    //   4: Font /F2 Helvetica-Bold
    //   5: Font /F3 Courier
    //   For page i in 0..n_pages:
    //     6 + 2*i     : Content stream
    //     6 + 2*i + 1 : Page dictionary
    let total_objs = 5 + 2 * n_pages;
    let mut offsets: Vec<usize> = vec![0; total_objs + 1];

    let write_obj = |out: &mut Vec<u8>, offsets: &mut [usize], id: usize, body: &[u8]| {
        offsets[id] = out.len();
        let header = format!("{id} 0 obj\n");
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(body);
        if !body.ends_with(b"\n") {
            out.push(b'\n');
        }
        out.extend_from_slice(b"endobj\n");
    };

    // 1: Catalog
    write_obj(
        &mut out,
        &mut offsets,
        1,
        b"<< /Type /Catalog /Pages 2 0 R >>",
    );

    // 2: Pages
    let kids: Vec<String> = (0..n_pages)
        .map(|i| format!("{} 0 R", 6 + 2 * i + 1))
        .collect();
    let pages_dict = format!(
        "<< /Type /Pages /Kids [ {} ] /Count {} >>",
        kids.join(" "),
        n_pages
    );
    write_obj(&mut out, &mut offsets, 2, pages_dict.as_bytes());

    // 3..5: Standard Type1 fonts
    write_obj(
        &mut out,
        &mut offsets,
        3,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
    );
    write_obj(
        &mut out,
        &mut offsets,
        4,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>",
    );
    write_obj(
        &mut out,
        &mut offsets,
        5,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>",
    );

    // Page content streams & page dicts.
    for (i, page) in pages.iter().enumerate() {
        let content_id = 6 + 2 * i;
        let page_id = content_id + 1;
        let stream_bytes = page.ops.as_bytes();

        offsets[content_id] = out.len();
        let stream_hdr = format!(
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n",
            stream_bytes.len()
        );
        out.extend_from_slice(stream_hdr.as_bytes());
        out.extend_from_slice(stream_bytes);
        out.extend_from_slice(b"\nendstream\nendobj\n");

        let page_dict = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] \
/Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R >> >> \
/Contents {content_id} 0 R >>",
            PAGE_W as u32, PAGE_H as u32,
        );
        write_obj(&mut out, &mut offsets, page_id, page_dict.as_bytes());
    }

    // xref table with exact 20-byte entries.
    let xref_offset = out.len();
    let xref_hdr = format!("xref\n0 {}\n0000000000 65535 f \n", total_objs + 1);
    out.extend_from_slice(xref_hdr.as_bytes());
    for offset in offsets.iter().skip(1) {
        let entry = format!("{offset:010} 00000 n \n");
        out.extend_from_slice(entry.as_bytes());
    }

    let trailer = format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF",
        total_objs + 1,
        xref_offset
    );
    out.extend_from_slice(trailer.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use stubhead_core::ChartSeries;

    #[test]
    fn empty_document_produces_valid_pdf_1_4() {
        let bytes = write_pdf(&Document::new()).unwrap();
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        assert!(bytes.ends_with(b"%%EOF"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Type /Catalog"));
        assert!(text.contains("/Count 1"));
        assert!(text.contains("Page 1 of 1"));
    }

    #[test]
    fn sanitizes_unicode_and_escapes_pdf_literals() {
        assert_eq!(
            sanitize_pdf_text("Scheffé r × c — Šá"),
            "Scheffe r x c -- Sa"
        );
        assert_eq!(escape_pdf_literal("(a\\b)"), "\\(a\\\\b\\)");
    }

    #[test]
    fn multi_page_table_repeats_headers_and_respects_page_break() {
        let mut big = Table::new("Large Results", vec!["ID".into(), "Score".into()]);
        for i in 1..=80 {
            big.push_row(vec![Cell::Num(i as f64, 0), Cell::Num(i as f64 * 1.25, 2)]);
        }
        big.footnotes.push("a. Generated test note.".into());

        let doc = Document::new()
            .with(DocItem::heading(1, "Overview"))
            .with(DocItem::text("Log line one\nLog line two"))
            .with(DocItem::PageBreak)
            .with(DocItem::Table(big));

        let bytes = write_pdf(&doc).unwrap();
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        assert!(bytes.ends_with(b"%%EOF"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("(Large Results \\(continued\\))"));
        assert!(text.contains("Page 1 of "));
        assert!(text.contains("Page 3 of "));
    }

    #[test]
    fn embeds_vector_charts_for_all_six_kinds() {
        let charts = vec![
            Chart::new(ChartKind::Bar, "Bar Title", "Cat", "Val").with_series(ChartSeries {
                name: "S1".into(),
                categories: vec!["A".into(), "B".into()],
                x: vec![],
                y: vec![10.0, -4.0],
            }),
            Chart::new(ChartKind::Line, "Line Title", "Time", "Val").with_series(ChartSeries {
                name: "S1".into(),
                categories: vec!["T1".into(), "T2".into()],
                x: vec![],
                y: vec![5.0, 9.0],
            }),
            Chart::new(ChartKind::Histogram, "Hist Title", "Bin", "Count").with_series(
                ChartSeries {
                    name: "Freq".into(),
                    categories: vec!["0-10".into(), "10-20".into()],
                    x: vec![5.0, 15.0],
                    y: vec![8.0, 14.0],
                },
            ),
            Chart::new(ChartKind::Scatter, "Scatter Title", "X", "Y").with_series(ChartSeries {
                name: "Pts".into(),
                categories: vec![],
                x: vec![-2.0, 1.0, 4.0],
                y: vec![3.0, -1.0, 5.0],
            }),
            Chart::new(ChartKind::Boxplot, "Box Title", "Group", "Score").with_series(
                ChartSeries {
                    name: "G1".into(),
                    categories: vec![],
                    x: vec![50.0],
                    y: vec![5.0, 12.0, 18.0, 25.0, 35.0],
                },
            ),
            Chart::new(ChartKind::QqPlot, "QQ Title", "Theoretical", "Observed").with_series(
                ChartSeries {
                    name: "Resid".into(),
                    categories: vec![],
                    x: vec![-1.28, -0.52, 0.0, 0.52, 1.28],
                    y: vec![-2.0, -0.9, 0.0, 0.8, 2.2],
                },
            ),
        ];

        let mut doc = Document::new();
        for c in charts {
            doc.push(DocItem::Chart(c));
        }

        let bytes = write_pdf(&doc).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for title in [
            "Bar Title",
            "Line Title",
            "Hist Title",
            "Scatter Title",
            "Box Title",
            "QQ Title",
        ] {
            assert!(text.contains(title), "missing chart title {title}");
        }
        assert!(text.contains(" re f"));
        assert!(text.contains(" l S"));
        assert!(text.contains(" c "));
    }
}
