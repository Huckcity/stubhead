//! Excel 2007+ workbooks (`.xlsx`, `.xlsm`) for `GET DATA /TYPE=XLSX`.
//!
//! The rules come from IBM's *Command Syntax Reference* (GET DATA) and *Core
//! System User's Guide* ("Reading Excel files"):
//! * without `/DATATYPEMIN`, a column holding more than one kind of value is a
//!   string; with it, a column takes the kind that share of its non-blank
//!   values has, and the others become system-missing;
//! * headers lose the characters a name can't hold, and the original text
//!   becomes the variable label.
//!
//! IBM doesn't say what happens to error cells, TRUE/FALSE or formulas nobody
//! has calculated. Here an error is system-missing (or its text in a string
//! column), TRUE and FALSE are text, and an uncalculated formula is blank.
//! Whatever is lost on the way is reported in a warning.

use std::collections::{BTreeSet, HashMap};

use stubhead_core::{
    Alignment, Column, ColumnValues, Dataset, Dictionary, Error, Format, FormatKind, Measure,
    Result, VarType, Variable,
};

use crate::format::{days_from_civil, format_num};
use crate::spreadsheet::{
    Zip, col_index_to_letters, make_unique_name, valid_var_name, xml_unescape,
};

const NAME: &str = "GET DATA";
/// SPSS's limit for a string variable, in bytes.
const MAX_STRING: usize = 32_767;
/// More cells than this is a damaged or hostile file, not a survey.
const MAX_CELLS: usize = 200_000_000;

#[derive(Clone, Debug)]
pub struct ExcelOptions {
    pub path: String,
    /// 1-based.
    pub sheet_index: Option<usize>,
    pub sheet_name: Option<String>,
    /// ((first row, first column), (last row, last column)), 0-based inclusive.
    pub cell_range: Option<((usize, usize), (usize, usize))>,
    pub readnames: bool,
    /// `/DATATYPEMIN PERCENTAGE`.
    pub type_percent: Option<f64>,
    pub ignore_hidden: bool,
    pub trim_leading: bool,
    pub trim_trailing: bool,
    /// `/ASSUMEDSTRWIDTH`: the longest string kept, in bytes.
    pub max_width: Option<usize>,
}

fn fail<T>(msg: impl std::fmt::Display) -> Result<T> {
    Err(Error::semantic(format!("{NAME}: {msg}")))
}

// ---------------------------------------------------------------------------
// XML

pub(crate) enum Event<'a> {
    Open {
        name: &'a str,
        attrs: &'a str,
        empty: bool,
    },
    Close(&'a str),
    Text(&'a str),
    /// Taken as it stands, without entities.
    CData(&'a str),
}

/// A forward-only reader. Element names come without their namespace prefix.
pub(crate) struct Xml<'a> {
    pub(crate) src: &'a str,
    pub(crate) pos: usize,
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

impl<'a> Iterator for Xml<'a> {
    type Item = Event<'a>;

    fn next(&mut self) -> Option<Event<'a>> {
        loop {
            let rest = &self.src[self.pos..];
            if rest.is_empty() {
                return None;
            }
            if !rest.starts_with('<') {
                let end = rest.find('<').unwrap_or(rest.len());
                self.pos += end;
                return Some(Event::Text(&rest[..end]));
            }
            if let Some(body) = rest.strip_prefix("<![CDATA[") {
                let end = body.find("]]>")?;
                self.pos += 9 + end + 3;
                return Some(Event::CData(&body[..end]));
            }
            if rest.starts_with("<!--") {
                self.pos += rest.find("-->")? + 3;
                continue;
            }
            // A `>` inside a quoted attribute doesn't end the tag.
            let mut quote = None;
            let end = rest.bytes().position(|b| match quote {
                Some(q) => {
                    if b == q {
                        quote = None;
                    }
                    false
                }
                None if b == b'"' || b == b'\'' => {
                    quote = Some(b);
                    false
                }
                None => b == b'>',
            })?;
            self.pos += end + 1;
            let tag = &rest[1..end];
            if tag.starts_with(['?', '!']) {
                continue;
            }
            if let Some(name) = tag.strip_prefix('/') {
                return Some(Event::Close(local(name.trim())));
            }
            let (tag, empty) = match tag.strip_suffix('/') {
                Some(t) => (t, true),
                None => (tag, false),
            };
            let split = tag.find(|c: char| c.is_whitespace()).unwrap_or(tag.len());
            return Some(Event::Open {
                name: local(&tag[..split]),
                attrs: &tag[split..],
                empty,
            });
        }
    }
}

pub(crate) fn xml(src: &str) -> Xml<'_> {
    Xml { src, pos: 0 }
}

/// The attributes of a tag as (name, raw value).
pub(crate) fn attributes(mut s: &str) -> impl Iterator<Item = (&str, &str)> {
    std::iter::from_fn(move || {
        let eq = s.find('=')?;
        let name = s[..eq].trim();
        let after = s[eq + 1..].trim_start();
        let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let value = &after[1..];
        let end = value.find(quote)?;
        s = &value[end + 1..];
        Some((name, &value[..end]))
    })
}

pub(crate) fn attr(attrs: &str, name: &str) -> Option<String> {
    attributes(attrs)
        .find(|(n, _)| *n == name)
        .map(|(_, v)| xml_unescape(v))
}

pub(crate) fn flag(attrs: &str, name: &str) -> bool {
    matches!(attr(attrs, name).as_deref(), Some("1" | "true" | "on"))
}

/// Excel writes control characters in text as `_x000D_`.
fn unescape_text(raw: &str) -> String {
    let s = xml_unescape(raw);
    if !s.contains("_x") {
        return one_newline(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(at) = rest.find("_x") {
        out.push_str(&rest[..at]);
        let code = rest[at..]
            .get(2..7)
            .filter(|c| c.ends_with('_'))
            .and_then(|c| c.get(..4))
            .filter(|c| c.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|c| u32::from_str_radix(c, 16).ok())
            .and_then(char::from_u32);
        match code {
            Some(c) => {
                out.push(c);
                rest = &rest[at + 7..];
            }
            None => {
                out.push_str("_x");
                rest = &rest[at + 2..];
            }
        }
    }
    out.push_str(rest);
    one_newline(out)
}

/// A line break in a cell is one character in Excel, however it was saved.
fn one_newline(s: String) -> String {
    if s.contains('\r') {
        s.replace("\r\n", "\n")
    } else {
        s
    }
}

/// Collects the `<t>` runs of a string item, leaving out phonetic guides.
#[derive(Default)]
struct TextRuns {
    text: String,
    in_t: bool,
    in_phonetic: bool,
}

impl TextRuns {
    fn feed(&mut self, event: &Event) {
        match event {
            Event::Open {
                name: "t",
                empty: false,
                ..
            } => self.in_t = true,
            Event::Close("t") => self.in_t = false,
            Event::Open {
                name: "rPh",
                empty: false,
                ..
            } => self.in_phonetic = true,
            Event::Close("rPh") => self.in_phonetic = false,
            Event::Text(t) if self.in_t && !self.in_phonetic => {
                self.text.push_str(&unescape_text(t));
            }
            Event::CData(t) if self.in_t && !self.in_phonetic => self.text.push_str(t),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Number formats

/// What a cell's number format says about its value.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shown {
    /// Decimals as the format shows them, or `None` for General and the
    /// formats SPSS has no equivalent for (percentages, fractions).
    Number(FormatKind, Option<u8>),
    Date,
    DateTime,
    /// A time of day.
    Clock,
    /// Hours that run past 24 (`[h]:mm`).
    Elapsed,
}

const GENERAL: Shown = Shown::Number(FormatKind::F, None);

fn builtin_format(id: u32) -> Shown {
    use FormatKind::{Comma, F};
    match id {
        1 => Shown::Number(F, Some(0)),
        2 => Shown::Number(F, Some(2)),
        3 | 5 | 6 | 37 | 38 | 41 | 42 => Shown::Number(Comma, Some(0)),
        4 | 7 | 8 | 39 | 40 | 43 | 44 => Shown::Number(Comma, Some(2)),
        14..=17 | 27..=31 | 34..=36 | 50..=54 | 57 | 58 => Shown::Date,
        22 => Shown::DateTime,
        18..=21 | 32 | 33 | 45 | 47 | 55 | 56 => Shown::Clock,
        46 => Shown::Elapsed,
        _ => GENERAL,
    }
}

/// Read a format code such as `dd/mm/yyyy` or `$#,##0.00;[Red]-$#,##0.00`.
fn custom_format(code: &str) -> Shown {
    if code.eq_ignore_ascii_case("general") {
        return GENERAL;
    }
    let mut bare = String::new();
    let mut dollar = false;
    let mut elapsed = false;
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        match c {
            ';' => break,
            '"' => {
                for q in chars.by_ref() {
                    if q == '"' {
                        break;
                    }
                    dollar |= q == '$';
                }
            }
            '\\' => dollar |= chars.next() == Some('$'),
            // Padding: the next character sets a width or repeats.
            '_' | '*' => {
                chars.next();
            }
            '[' => {
                let tag: String = chars.by_ref().take_while(|c| *c != ']').collect();
                let lower = tag.to_ascii_lowercase();
                if !lower.is_empty() && lower.chars().all(|c| matches!(c, 'h' | 'm' | 's')) {
                    elapsed = true;
                }
                // `[$$-409]` is a dollar; `[$£-809]` and `[$-409]` aren't.
                dollar |= tag.starts_with("$$");
            }
            '$' => dollar = true,
            c => bare.push(c.to_ascii_lowercase()),
        }
    }
    if elapsed {
        return Shown::Elapsed;
    }
    let clock = bare.contains(['h', 's']);
    let bare = bare.replace("am/pm", "").replace("a/p", "");
    // `e` is a year in CJK date formats; in `0.00E+00` a sign follows it.
    let date = bare.contains(['y', 'd']) || (bare.contains('m') && !clock);
    match (date, clock) {
        (true, true) => return Shown::DateTime,
        (true, false) => return Shown::Date,
        (false, true) => return Shown::Clock,
        (false, false) => {}
    }
    let digit = |c: char| matches!(c, '0' | '#' | '?');
    if bare.contains(['%', '/', 'e', '@']) || !bare.contains(digit) {
        return GENERAL;
    }
    let (whole, frac) = bare.split_once('.').unwrap_or((&bare, ""));
    // `0,` divides by a thousand; SPSS shows the value itself.
    if whole.trim_end().ends_with(',') || frac.contains(',') {
        return GENERAL;
    }
    let decimals = frac.chars().filter(|c| digit(*c)).count().min(15) as u8;
    let kind = if dollar {
        FormatKind::Dollar
    } else if whole.contains(',') {
        FormatKind::Comma
    } else {
        FormatKind::F
    };
    Shown::Number(kind, Some(decimals))
}

/// The number format of every cell style, in order.
fn read_styles(src: &str) -> Vec<Shown> {
    let mut custom: HashMap<u32, Shown> = HashMap::new();
    let mut styles = Vec::new();
    let mut in_cell_xfs = false;
    // An `mc:AlternateContent` holds the same style twice.
    let mut fallback = false;
    for event in xml(src) {
        match event {
            Event::Open {
                name: "Fallback",
                empty,
                ..
            } => fallback = !empty,
            Event::Close("Fallback") => fallback = false,
            _ if fallback => {}
            Event::Open {
                name: "numFmt",
                attrs,
                ..
            } => {
                if let (Some(id), Some(code)) = (
                    attr(attrs, "numFmtId").and_then(|s| s.parse().ok()),
                    attr(attrs, "formatCode"),
                ) {
                    custom.insert(id, custom_format(&code));
                }
            }
            Event::Open {
                name: "cellXfs",
                empty,
                ..
            } => in_cell_xfs = !empty,
            Event::Close("cellXfs") => in_cell_xfs = false,
            Event::Open {
                name: "xf", attrs, ..
            } if in_cell_xfs => {
                let id = attr(attrs, "numFmtId")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                styles.push(
                    custom
                        .get(&id)
                        .copied()
                        .unwrap_or_else(|| builtin_format(id)),
                );
            }
            _ => {}
        }
    }
    styles
}

// ---------------------------------------------------------------------------
// Workbook

struct Sheet {
    name: String,
    /// The part in the package, unless it's a chart sheet.
    part: Option<String>,
}

struct Workbook<'a> {
    zip: Zip<'a>,
    sheets: Vec<Sheet>,
    strings: Vec<String>,
    styles: Vec<Shown>,
    date1904: bool,
}

/// A relationship target as a part name. `../x` and `/xl/x` both occur.
pub(crate) fn resolve_part(base: &str, target: &str) -> String {
    if let Some(absolute) = target.strip_prefix('/') {
        return absolute.to_string();
    }
    let mut parts: Vec<&str> = base.split('/').collect();
    parts.pop();
    for piece in target.split('/') {
        match piece {
            "." | "" => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

struct Rel {
    id: String,
    kind: String,
    part: String,
}

/// The part that lists a part's relationships.
pub(crate) fn rels_path(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

fn read_rels(zip: &Zip, part: &str) -> Result<Vec<Rel>> {
    let Some(src) = text_part(zip, &rels_path(part))? else {
        return Ok(Vec::new());
    };
    Ok(xml(&src)
        .filter_map(|event| match event {
            Event::Open {
                name: "Relationship",
                attrs,
                ..
            } => Some(Rel {
                id: attr(attrs, "Id")?,
                kind: attr(attrs, "Type")?.rsplit('/').next()?.to_string(),
                part: resolve_part(part, &attr(attrs, "Target")?),
            }),
            _ => None,
        })
        .collect())
}

fn text_part(zip: &Zip, name: &str) -> Result<Option<String>> {
    let Some(bytes) = zip
        .read(name)
        .map_err(|e| Error::semantic(format!("{NAME}: the workbook is damaged: {e}")))?
    else {
        return Ok(None);
    };
    match String::from_utf8(bytes) {
        Ok(s) => Ok(Some(s)),
        Err(_) => fail(format!("{name} in the workbook isn't UTF-8.")),
    }
}

impl<'a> Workbook<'a> {
    fn open(path: &str, bytes: &'a [u8]) -> Result<Self> {
        if bytes.starts_with(&[0xd0, 0xcf, 0x11, 0xe0]) {
            return fail(format!(
                "{path} is either protected by a password or an Excel 97-2003 (.xls) file. Neither can be read. Save it from Excel as .xlsx without a password."
            ));
        }
        let Some(zip) = Zip::open(bytes) else {
            return fail(format!("{path} isn't an Excel workbook."));
        };
        let main = read_rels(&zip, "")?
            .into_iter()
            .find(|r| r.kind == "officeDocument")
            .map_or_else(|| "xl/workbook.xml".to_string(), |r| r.part);
        if main.ends_with(".bin") {
            return fail(format!(
                "{path} is a binary workbook (.xlsb), which can't be read. Save it as .xlsx."
            ));
        }
        let Some(src) = text_part(&zip, &main)? else {
            return fail(format!("{path} isn't an Excel workbook."));
        };
        let rels = read_rels(&zip, &main)?;
        let mut sheets = Vec::new();
        let mut date1904 = false;
        for event in xml(&src) {
            let Event::Open { name, attrs, .. } = event else {
                continue;
            };
            match name {
                "workbookPr" => date1904 |= flag(attrs, "date1904"),
                "sheet" => {
                    let id = attributes(attrs)
                        .find(|(n, _)| n.ends_with(":id"))
                        .map(|(_, v)| v);
                    sheets.push(Sheet {
                        name: attr(attrs, "name").unwrap_or_default(),
                        part: rels
                            .iter()
                            .find(|r| Some(r.id.as_str()) == id && r.kind == "worksheet")
                            .map(|r| r.part.clone()),
                    });
                }
                _ => {}
            }
        }
        let part_of = |kind: &str| rels.iter().find(|r| r.kind == kind).map(|r| &r.part);
        let mut strings = Vec::new();
        if let Some(part) = part_of("sharedStrings")
            && let Some(src) = text_part(&zip, part)?
        {
            let mut runs = TextRuns::default();
            for event in xml(&src) {
                match event {
                    Event::Open {
                        name: "si", empty, ..
                    } => {
                        runs = TextRuns::default();
                        if empty {
                            strings.push(String::new());
                        }
                    }
                    Event::Close("si") => strings.push(std::mem::take(&mut runs.text)),
                    other => runs.feed(&other),
                }
            }
        }
        let styles = match part_of("styles") {
            Some(part) => read_styles(&text_part(&zip, part)?.unwrap_or_default()),
            None => Vec::new(),
        };
        Ok(Workbook {
            zip,
            sheets,
            strings,
            styles,
            date1904,
        })
    }

    fn pick(&self, opts: &ExcelOptions) -> Result<&str> {
        let found = match (&opts.sheet_name, opts.sheet_index) {
            (Some(name), _) => self.sheets.iter().find(|s| s.name == *name).or_else(|| {
                // Excel itself doesn't tell sheet names apart by case.
                let lower = name.to_lowercase();
                self.sheets.iter().find(|s| s.name.to_lowercase() == lower)
            }),
            (None, Some(n)) => self.sheets.get(n - 1),
            (None, None) => self.sheets.iter().find(|s| s.part.is_some()),
        };
        let Some(sheet) = found else {
            let wanted = match (&opts.sheet_name, opts.sheet_index) {
                (Some(name), _) => format!("named {name}"),
                (None, n) => format!("number {}", n.unwrap_or(1)),
            };
            let names: Vec<&str> = self.sheets.iter().map(|s| s.name.as_str()).collect();
            return fail(format!(
                "{} has no sheet {wanted}. Its sheets are: {}.",
                opts.path,
                names.join(", ")
            ));
        };
        match &sheet.part {
            Some(part) => Ok(part),
            None => fail(format!(
                "{} isn't a worksheet (it is a chart or macro sheet), so it can't be read.",
                sheet.name
            )),
        }
    }

    /// Seconds in SPSS's calendar for an Excel date serial.
    fn seconds(&self, serial: f64) -> f64 {
        let days = if self.date1904 {
            serial + days_from_civil(1904, 1, 1) as f64
        } else {
            // Excel counts 29 February 1900, which never happened.
            let base = if serial < 60.0 { 31 } else { 30 };
            serial + days_from_civil(1899, 12, base) as f64
        };
        milliseconds((days - days_from_civil(1582, 10, 14) as f64) * 86_400.0)
    }

    fn number_cell(&self, x: f64, shown: Shown) -> Cell {
        match shown {
            Shown::Number(kind, decimals) => Cell::Number(x, kind, decimals),
            // Excel shows a negative date, or one past the year 9999, as #####.
            _ if !(0.0..2_958_466.0).contains(&x) && shown != Shown::Elapsed => {
                Cell::Error("#####".to_string())
            }
            Shown::Elapsed => Cell::Time(milliseconds(x * 86_400.0)),
            Shown::Clock if x < 1.0 => Cell::Time(milliseconds(x * 86_400.0)),
            // A time of day the format hides would come back as a date that
            // equals no other date, so show it.
            Shown::Date => {
                let secs = self.seconds(x);
                Cell::Moment(secs, secs % 86_400.0 != 0.0)
            }
            Shown::DateTime | Shown::Clock => Cell::Moment(self.seconds(x), true),
        }
    }
}

fn milliseconds(secs: f64) -> f64 {
    (secs * 1000.0).round() / 1000.0
}

// ---------------------------------------------------------------------------
// Cells

#[derive(Clone, Debug, PartialEq)]
enum Cell {
    Number(f64, FormatKind, Option<u8>),
    /// Seconds in SPSS's calendar, and whether the time of day matters.
    Moment(f64, bool),
    Time(f64),
    Text(String),
    Error(String),
}

#[derive(Default)]
struct Grid {
    /// Rows in order, each with its cells in order. Blank cells are left out.
    rows: Vec<(usize, Vec<(usize, Cell)>)>,
    hidden_rows: BTreeSet<usize>,
    /// First and last column of each hidden run.
    hidden_cols: Vec<(usize, usize)>,
    uncalculated: Vec<(usize, usize)>,
}

/// `t="d"` cells hold ISO 8601 text.
fn iso_cell(text: &str) -> Option<Cell> {
    let (date, time) = match text.split_once('T') {
        Some((d, t)) => (Some(d), Some(t.trim_end_matches('Z'))),
        None if text.contains(':') => (None, Some(text)),
        None => (Some(text), None),
    };
    let secs = match time {
        Some(t) => crate::format::parse_time_string(t)?,
        None => 0.0,
    };
    let Some(date) = date else {
        return Some(Cell::Time(secs));
    };
    let mut parts = date.split('-').map(str::parse::<i64>);
    let (y, m, d) = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    let (m, d) = (u32::try_from(m).ok()?, u32::try_from(d).ok()?);
    let days = days_from_civil(y, m, d) - days_from_civil(1582, 10, 14);
    Some(Cell::Moment(days as f64 * 86_400.0 + secs, secs != 0.0))
}

fn read_sheet(book: &Workbook, src: &str) -> Result<Grid> {
    let mut grid = Grid::default();
    let mut row = 0usize; // next row, for rows without a number
    let mut col = 0usize;
    let mut cells: Vec<(usize, Cell)> = Vec::new();
    // The open `<c>`: type, style, and what has been read of it.
    let mut kind = String::new();
    let mut style = 0usize;
    let mut value = String::new();
    let mut runs = TextRuns::default();
    let mut in_v = false;
    let mut formula = false;
    let mut total = 0usize;
    for event in xml(src) {
        match event {
            Event::Open {
                name: "col", attrs, ..
            } if flag(attrs, "hidden") => {
                let n = |a| attr(attrs, a).and_then(|s| s.parse::<usize>().ok());
                if let (Some(min @ 1..), Some(max @ 1..)) = (n("min"), n("max")) {
                    grid.hidden_cols.push((min - 1, max - 1));
                }
            }
            Event::Open {
                name: "row",
                attrs,
                empty,
            } => {
                if let Some(r @ 1..) = attr(attrs, "r").and_then(|s| s.parse::<usize>().ok()) {
                    row = r - 1;
                }
                if flag(attrs, "hidden") {
                    grid.hidden_rows.insert(row);
                }
                col = 0;
                if empty {
                    row += 1;
                }
            }
            Event::Close("row") => {
                if !cells.is_empty() {
                    cells.sort_by_key(|(c, _)| *c);
                    grid.rows.push((row, std::mem::take(&mut cells)));
                }
                row += 1;
            }
            Event::Open {
                name: "c",
                attrs,
                empty,
            } => {
                if let Some((_, c)) =
                    attr(attrs, "r").and_then(|r| crate::spreadsheet::parse_cell_ref(&r))
                {
                    col = c;
                }
                if empty {
                    col += 1;
                    continue;
                }
                kind = attr(attrs, "t").unwrap_or_default();
                style = attr(attrs, "s").and_then(|s| s.parse().ok()).unwrap_or(0);
                value.clear();
                runs = TextRuns::default();
                formula = false;
            }
            Event::Open { name: "f", .. } => formula = true,
            Event::Open {
                name: "v", empty, ..
            } => in_v = !empty,
            Event::Close("v") => in_v = false,
            Event::Text(t) if in_v => value.push_str(&unescape_text(t)),
            Event::CData(t) if in_v => value.push_str(t),
            Event::Close("c") => {
                let at = (row, col);
                col += 1;
                let shown = book.styles.get(style).copied().unwrap_or(GENERAL);
                let cell = match kind.as_str() {
                    "s" if !value.trim().is_empty() => match value.trim().parse::<usize>() {
                        Ok(i) if i < book.strings.len() => Cell::Text(book.strings[i].clone()),
                        _ => {
                            return fail(format!(
                                "the workbook is damaged: cell {} points at a string it doesn't have.",
                                reference(at)
                            ));
                        }
                    },
                    "inlineStr" => Cell::Text(std::mem::take(&mut runs.text)),
                    "str" => Cell::Text(std::mem::take(&mut value)),
                    _ if value.trim().is_empty() => {
                        if formula {
                            grid.uncalculated.push(at);
                        }
                        continue;
                    }
                    "b" => Cell::Text(if value.trim() == "1" { "TRUE" } else { "FALSE" }.into()),
                    "e" => Cell::Error(value.trim().to_string()),
                    "d" => match iso_cell(value.trim()) {
                        Some(cell) => cell,
                        None => Cell::Text(std::mem::take(&mut value)),
                    },
                    _ => match value.trim().parse::<f64>() {
                        Ok(x) if x.is_finite() => book.number_cell(x, shown),
                        _ => {
                            return fail(format!(
                                "the workbook is damaged: cell {} should be a number but holds {value:?}.",
                                reference(at)
                            ));
                        }
                    },
                };
                // An empty string is as blank as an empty cell.
                if matches!(&cell, Cell::Text(t) if t.trim().is_empty()) {
                    continue;
                }
                total += 1;
                if total > MAX_CELLS {
                    return fail("the sheet has too many cells.");
                }
                cells.push((at.1, cell));
            }
            other => runs.feed(&other),
        }
    }
    grid.rows.sort_by_key(|(r, _)| *r);
    Ok(grid)
}

fn reference((row, col): (usize, usize)) -> String {
    format!("{}{}", col_index_to_letters(col), row + 1)
}

// ---------------------------------------------------------------------------
// Columns

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Family {
    Number,
    Moment,
    Time,
    Text,
}

impl Cell {
    /// `None` for an error, which has no type of its own.
    fn family(&self) -> Option<Family> {
        match self {
            Cell::Number(..) => Some(Family::Number),
            Cell::Moment(..) => Some(Family::Moment),
            Cell::Time(_) => Some(Family::Time),
            Cell::Text(_) => Some(Family::Text),
            Cell::Error(_) => None,
        }
    }

    /// The value as it reads in a string variable.
    fn text(&self) -> String {
        let show = |kind, width, x| {
            format_num(Format::new(kind, width, 0), x)
                .trim()
                .to_string()
        };
        match self {
            Cell::Number(x, ..) => number_text(*x),
            Cell::Moment(secs, true) => show(FormatKind::DateTime, 20, *secs),
            Cell::Moment(secs, false) => show(FormatKind::Date, 11, *secs),
            Cell::Time(secs) if secs.fract() != 0.0 => {
                format_num(Format::new(FormatKind::Time, 11, 2), *secs)
            }
            Cell::Time(secs) => show(FormatKind::Time, 8, *secs),
            Cell::Text(s) | Cell::Error(s) => s.clone(),
        }
    }
}

/// Excel keeps 15 significant digits, so 0.1+0.2 reads 0.3.
fn fifteen_digits(x: f64) -> f64 {
    format!("{x:.14e}").parse().unwrap_or(x)
}

fn number_text(x: f64) -> String {
    let x = fifteen_digits(x);
    if x == 0.0 {
        "0".to_string()
    } else if (1e-9..1e21).contains(&x.abs()) {
        format!("{x}")
    } else {
        format!("{x:E}")
    }
}

/// Decimals needed to show a General number, up to 6.
fn decimals_needed(x: f64) -> u8 {
    let text = format!("{:.6}", fifteen_digits(x));
    let frac = text.split_once('.').map_or("", |(_, f)| f);
    frac.trim_end_matches('0').len() as u8
}

/// The type a column gets: a family, or `None` for a column with no values.
fn column_family(cells: &[&Cell], percent: Option<f64>) -> Option<Family> {
    let mut counts = [
        (Family::Number, 0usize),
        (Family::Moment, 0),
        (Family::Time, 0),
        (Family::Text, 0),
    ];
    for cell in cells {
        for (family, n) in &mut counts {
            *n += usize::from(cell.family() == Some(*family));
        }
    }
    let (best, most) = counts.into_iter().rev().max_by_key(|(_, n)| *n)?;
    if most == 0 {
        // Nothing but errors, or nothing at all.
        return None;
    }
    let typed: usize = counts.iter().map(|(_, n)| n).sum();
    let settled = match percent {
        Some(p) => most as f64 * 100.0 >= p * cells.len() as f64,
        None => most == typed,
    };
    Some(if settled { best } else { Family::Text })
}

/// The number a cell contributes to a column of this family.
fn numeric_value(cell: &Cell, family: Family) -> Option<f64> {
    match (cell, family) {
        (Cell::Number(x, ..), Family::Number)
        | (Cell::Moment(x, _), Family::Moment)
        | (Cell::Time(x), Family::Time) => Some(*x),
        // A number typed into a text cell, among numbers.
        (Cell::Text(s), Family::Number)
            if s.trim().starts_with(|c: char| "+-.0123456789".contains(c)) =>
        {
            s.trim().parse::<f64>().ok().filter(|x| x.is_finite())
        }
        _ => None,
    }
}

fn numeric_format(cells: &[&Cell], family: Family) -> Format {
    match family {
        Family::Moment if cells.iter().any(|c| matches!(c, Cell::Moment(_, true))) => {
            Format::new(FormatKind::DateTime, 20, 0)
        }
        Family::Moment => Format::new(FormatKind::Date, 11, 0),
        Family::Time => {
            let secs = || cells.iter().filter_map(|c| numeric_value(c, family));
            let long = secs().any(|s| s >= 360_000.0 || s < 0.0);
            let split = secs().any(|s| s.fract() != 0.0);
            let width = if long { 12 } else { 8 } + if split { 3 } else { 0 };
            Format::new(FormatKind::Time, width, if split { 2 } else { 0 })
        }
        _ => {
            let mut kinds = cells.iter().filter_map(|c| match c {
                Cell::Number(_, kind, _) => Some(*kind),
                _ => None,
            });
            let first = kinds.next().unwrap_or(FormatKind::F);
            let kind = if kinds.all(|k| k == first) {
                first
            } else {
                FormatKind::F
            };
            let decimals = cells
                .iter()
                .map(|c| match c {
                    Cell::Number(_, _, Some(d)) => *d,
                    Cell::Number(x, _, None) => decimals_needed(*x),
                    other => numeric_value(other, family).map_or(0, decimals_needed),
                })
                .max()
                .unwrap_or(0);
            let width = cells
                .iter()
                .filter_map(|c| numeric_value(c, family))
                .map(|x| {
                    let digits = format!("{x:.*}", decimals as usize).len();
                    let extra = match kind {
                        FormatKind::F => 0,
                        // Separators, and the dollar sign.
                        _ => digits / 3 + 1,
                    };
                    digits + extra
                })
                .max()
                .unwrap_or(0)
                .clamp(8, 40);
            Format::new(kind, width as u8, decimals)
        }
    }
}

fn cut(s: &mut String, max: usize) -> bool {
    if s.len() <= max {
        return false;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    true
}

/// "B7, B9 and 3 more", for a warning.
fn places(at: &[(usize, usize)]) -> String {
    let shown: Vec<String> = at.iter().take(5).map(|p| reference(*p)).collect();
    match at.len().saturating_sub(shown.len()) {
        0 => shown.join(", "),
        n => format!("{} and {n} more", shown.join(", ")),
    }
}

/// Read a workbook that has already been loaded from `opts.path`.
pub fn read_xlsx(opts: &ExcelOptions, bytes: &[u8]) -> Result<(Dataset, Vec<String>)> {
    let book = Workbook::open(&opts.path, bytes)?;
    let part = book.pick(opts)?;
    let Some(src) = text_part(&book.zip, part)? else {
        return fail(format!("the workbook is damaged: it has no {part}."));
    };
    let mut grid = read_sheet(&book, &src)?;
    drop(src);
    let mut warnings: Vec<String> = Vec::new();
    let mut warn = |msg: String| warnings.push(format!("warning: {NAME}: {msg}"));

    if opts.ignore_hidden {
        let hidden_col = |c: usize| grid.hidden_cols.iter().any(|(a, b)| (*a..=*b).contains(&c));
        grid.rows.retain(|(r, _)| !grid.hidden_rows.contains(r));
        for (_, cells) in &mut grid.rows {
            cells.retain(|(c, _)| !hidden_col(*c));
        }
        grid.uncalculated
            .retain(|(r, c)| !grid.hidden_rows.contains(r) && !hidden_col(*c));
    }
    let ((mut r0, mut c0), (r1, c1)) = opts
        .cell_range
        .unwrap_or(((0, 0), (usize::MAX, usize::MAX)));
    for (_, cells) in &mut grid.rows {
        cells.retain(|(c, _)| (c0..=c1).contains(c));
    }
    grid.rows
        .retain(|(r, cells)| (r0..=r1).contains(r) && !cells.is_empty());
    grid.uncalculated
        .retain(|(r, c)| (r0..=r1).contains(r) && (c0..=c1).contains(c));
    if !grid.uncalculated.is_empty() {
        warn(format!(
            "{} formula cell(s) hold no saved result and were read as blank: {}. Open and save the workbook in Excel first.",
            grid.uncalculated.len(),
            places(&grid.uncalculated)
        ));
    }

    let (Some(first), Some(last)) = (
        grid.rows.first().map(|(r, _)| *r),
        grid.rows.last().map(|(r, _)| *r),
    ) else {
        return fail(format!(
            "the selected sheet or range of {} is empty.",
            opts.path
        ));
    };
    // Without a range, the data start at the first cell in use.
    if opts.cell_range.is_none() {
        r0 = first;
        c0 = usize::MAX;
        for (_, cells) in &grid.rows {
            c0 = c0.min(cells[0].0);
        }
    }
    let last_col = grid
        .rows
        .iter()
        .filter_map(|(_, cells)| cells.last().map(|(c, _)| *c))
        .max()
        .unwrap_or(c0);

    let skipped = |r: usize| opts.ignore_hidden && grid.hidden_rows.contains(&r);
    let hidden_col = |c: usize| {
        opts.ignore_hidden && grid.hidden_cols.iter().any(|(a, b)| (*a..=*b).contains(&c))
    };
    let columns: Vec<usize> = (c0..=last_col).filter(|c| !hidden_col(*c)).collect();
    while skipped(r0) {
        r0 += 1;
    }
    let data_start = r0 + usize::from(opts.readnames);
    let case_rows: Vec<usize> = (data_start..=last).filter(|r| !skipped(*r)).collect();
    if case_rows.len().saturating_mul(columns.len()) > MAX_CELLS {
        return fail("the sheet has too many cells.");
    }
    if case_rows.is_empty() {
        return fail(format!(
            "the selected sheet or range of {} has variable names but no data.",
            opts.path
        ));
    }

    // Cells by column.
    let position: HashMap<usize, usize> =
        columns.iter().enumerate().map(|(i, c)| (*c, i)).collect();
    let mut headers: Vec<Option<String>> = vec![None; columns.len()];
    let mut by_column: Vec<Vec<(usize, Cell)>> = vec![Vec::new(); columns.len()];
    for (r, cells) in grid.rows {
        for (c, cell) in cells {
            let i = position[&c];
            if r < data_start {
                headers[i] = Some(cell.text());
            } else if let Ok(case) = case_rows.binary_search(&r) {
                by_column[i].push((case, cell));
            }
        }
    }

    let n_cases = case_rows.len();
    let mut dict = Dictionary {
        n_cases,
        // Widths are counted in UTF-8 bytes.
        encoding: "UTF-8".to_string(),
        ..Dictionary::default()
    };
    let mut out: Vec<Column> = Vec::with_capacity(columns.len());
    let mut used: Vec<String> = Vec::new();
    for (i, cells) in by_column.into_iter().enumerate() {
        let col = columns[i];
        let header = headers[i].take();
        let base = header
            .as_deref()
            .and_then(valid_var_name)
            .unwrap_or_else(|| format!("V{}", i + 1));
        let name = make_unique_name(&base, &used);
        used.push(name.to_ascii_lowercase());
        let place = format!("column {} ({name})", col_index_to_letters(col));

        let refs: Vec<&Cell> = cells.iter().map(|(_, c)| c).collect();
        let family = column_family(&refs, opts.type_percent);
        let (mut var, values) = if family == Some(Family::Text) {
            if refs
                .iter()
                .any(|c| !matches!(c, Cell::Text(_) | Cell::Error(_)))
            {
                let numbers = refs
                    .iter()
                    .filter(|c| !matches!(c, Cell::Text(_) | Cell::Error(_)))
                    .count();
                warn(format!(
                    "{place} holds more than one type of value ({numbers} number(s) or date(s) out of {}), so it was read as a string.",
                    refs.len()
                ));
            }
            let limit = opts.max_width.unwrap_or(MAX_STRING).min(MAX_STRING);
            let mut width = 1;
            let mut shortened = Vec::new();
            let mut values: Vec<Option<String>> = vec![None; n_cases];
            for (case, cell) in &cells {
                let mut s = cell.text();
                if opts.trim_leading {
                    s = s.trim_start_matches(' ').to_string();
                }
                if opts.trim_trailing {
                    s.truncate(s.trim_end_matches(' ').len());
                }
                if cut(&mut s, limit) {
                    shortened.push((case_rows[*case], col));
                }
                width = width.max(s.len());
                values[*case] = Some(s);
            }
            if !shortened.is_empty() {
                warn(format!(
                    "{} value(s) in {place} were cut to {limit} bytes: {}.",
                    shortened.len(),
                    places(&shortened)
                ));
            }
            let mut var = Variable::new(name, VarType::String(width as u32));
            var.measure = Measure::Nominal;
            var.alignment = Alignment::Left;
            (var, ColumnValues::Str(values))
        } else {
            let kind = family.unwrap_or(Family::Number);
            let mut lost = Vec::new();
            let mut values = vec![f64::NAN; n_cases];
            for (case, cell) in &cells {
                match numeric_value(cell, kind) {
                    Some(x) => values[*case] = x,
                    None => lost.push((case_rows[*case], col)),
                }
            }
            if !lost.is_empty() {
                let wanted = match kind {
                    Family::Moment => "dates",
                    Family::Time => "times",
                    _ => "numbers",
                };
                warn(format!(
                    "{} value(s) in {place} aren't {wanted} and were set to system-missing: {}.",
                    lost.len(),
                    places(&lost)
                ));
            }
            let mut var = Variable::new(name, VarType::Numeric);
            let format = if family.is_some() {
                numeric_format(&refs, kind)
            } else {
                Format::f8_2()
            };
            var.print_format = format;
            var.write_format = format;
            var.measure = Measure::Unknown;
            (var, ColumnValues::Num(values))
        };
        if let Some(text) = header
            && text != var.name
        {
            var.label = text;
        }
        dict.vars.push(var);
        out.push(Column { values });
    }
    let mut data = Dataset {
        dict,
        columns: out,
        deleted: Vec::new(),
    };
    crate::infer_unknown_measures(&mut data);
    Ok((data, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_style_with_a_fallback_counts_once() {
        let src = "<s><cellXfs count='2'><mc:AlternateContent><mc:Choice><xf numFmtId='14'/></mc:Choice>\
<mc:Fallback><xf numFmtId='14'/></mc:Fallback></mc:AlternateContent><xf numFmtId='2'/></cellXfs></s>";
        assert_eq!(
            read_styles(src),
            [Shown::Date, Shown::Number(FormatKind::F, Some(2))]
        );
    }

    #[test]
    fn number_formats() {
        use FormatKind::{Comma, Dollar, F};
        for (code, want) in [
            ("General", GENERAL),
            ("0", Shown::Number(F, Some(0))),
            ("0.000", Shown::Number(F, Some(3))),
            ("#,##0.00", Shown::Number(Comma, Some(2))),
            ("$#,##0_);[Red]($#,##0)", Shown::Number(Dollar, Some(0))),
            ("[$$-409]#,##0.00", Shown::Number(Dollar, Some(2))),
            ("[$£-809]#,##0.00", Shown::Number(Comma, Some(2))),
            ("\"day \"0", Shown::Number(F, Some(0))),
            ("0.0%", GENERAL),
            ("0.00E+00", GENERAL),
            ("# ?/?", GENERAL),
            ("0,", GENERAL),
            ("@", GENERAL),
            ("dd/mm/yyyy", Shown::Date),
            ("[$-F800]dddd\\,\\ mmmm\\ dd\\,\\ yyyy", Shown::Date),
            ("mmm", Shown::Date),
            ("yyyy-mm-dd\\ hh:mm:ss", Shown::DateTime),
            ("h:mm AM/PM", Shown::Clock),
            ("mm:ss.0", Shown::Clock),
            ("[h]:mm:ss", Shown::Elapsed),
        ] {
            assert_eq!(custom_format(code), want, "{code}");
        }
    }

    #[test]
    fn escapes_in_text() {
        assert_eq!(
            unescape_text("a_x000D_b &amp;lt; _x_ &#233;"),
            "a\rb &lt; _x_ é"
        );
    }
}
