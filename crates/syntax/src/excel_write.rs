//! Writes `.xlsx` workbooks for `SAVE TRANSLATE /TYPE=XLS /VERSION=12`.
//!
//! A new workbook starts from an empty package. `/APPEND` starts from the
//! user's own file: every part is carried over byte for byte except the four
//! that list sheets, styles and parts, and those are edited in place, so
//! charts, formulas, macros and formatting on other sheets survive.

use std::collections::BTreeSet;

use stubhead_core::{Error, Result};
use stubhead_output::zip::{ZipArchive, ZipWriter};

use crate::excel::{Event, Xml, attr, attributes, flag, rels_path, resolve_part, xml};
use crate::spreadsheet::col_index_to_letters;

const NAME: &str = "SAVE TRANSLATE";
/// Excel's own limits.
pub(crate) const MAX_ROWS: usize = 1_048_576;
pub(crate) const MAX_COLUMNS: usize = 16_384;
pub(crate) const MAX_TEXT: usize = 32_767;

const DECL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const MAIN_NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const REL_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PKG_RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const SHEET_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml";

pub(crate) enum OutCell {
    Blank,
    /// The number as it is written in the file. It takes its column's format.
    Number(String),
    Text(String),
}

pub(crate) struct Column {
    pub heading: String,
    /// Excel number format code, or `None` for General.
    pub code: Option<String>,
    /// In characters.
    pub width: usize,
}

pub(crate) struct Table<'a> {
    pub columns: &'a [Column],
    pub headings: bool,
    pub n_cases: usize,
    pub cell: &'a dyn Fn(usize, usize) -> OutCell,
}

fn fail<T>(msg: impl std::fmt::Display) -> Result<T> {
    Err(Error::semantic(format!("{NAME}: {msg}")))
}

/// Excel's rules for a sheet name.
pub(crate) fn check_sheet_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.encode_utf16().count() > 31 {
        return fail("The sheet name must have 1 to 31 characters.");
    }
    if name.contains(['/', '\\', '?', '*', '[', ']', ':']) || name.chars().any(char::is_control) {
        return fail(r"The sheet name can't contain / \ ? * [ ] or :.");
    }
    if name.starts_with('\'') || name.ends_with('\'') {
        return fail("The sheet name can't start or end with an apostrophe.");
    }
    if name.eq_ignore_ascii_case("history") {
        return fail("Excel keeps the sheet name History for itself.");
    }
    Ok(())
}

pub(crate) struct Book {
    parts: Vec<(String, Vec<u8>)>,
    main: String,
    pub date1904: bool,
}

impl Book {
    pub fn empty() -> Self {
        let text = |name: &str, body: String| (name.to_string(), (DECL.to_string() + &body).into());
        let types = "http://schemas.openxmlformats.org/package/2006/content-types";
        let kind = "application/vnd.openxmlformats-officedocument.spreadsheetml";
        Book {
            parts: vec![
                text(
                    "[Content_Types].xml",
                    format!(
                        "<Types xmlns=\"{types}\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Override PartName=\"/xl/workbook.xml\" ContentType=\"{kind}.sheet.main+xml\"/>\
<Override PartName=\"/xl/styles.xml\" ContentType=\"{kind}.styles+xml\"/></Types>"
                    ),
                ),
                text(
                    "_rels/.rels",
                    format!(
                        "<Relationships xmlns=\"{PKG_RELS}\"><Relationship Id=\"rId1\" Type=\"{REL_NS}/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>"
                    ),
                ),
                text(
                    "xl/workbook.xml",
                    format!("<workbook xmlns=\"{MAIN_NS}\"><sheets></sheets></workbook>"),
                ),
                text(
                    "xl/_rels/workbook.xml.rels",
                    format!(
                        "<Relationships xmlns=\"{PKG_RELS}\"><Relationship Id=\"rId1\" Type=\"{REL_NS}/styles\" Target=\"styles.xml\"/></Relationships>"
                    ),
                ),
                text(
                    "xl/styles.xml",
                    format!(
                        "<styleSheet xmlns=\"{MAIN_NS}\">\
<fonts count=\"1\"><font><sz val=\"11\"/><name val=\"Calibri\"/><family val=\"2\"/></font></fonts>\
<fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills>\
<borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>\
<cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
<cellXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/></cellXfs>\
<cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles></styleSheet>"
                    ),
                ),
            ],
            main: "xl/workbook.xml".into(),
            date1904: false,
        }
    }

    pub fn open(path: &str, bytes: &[u8]) -> Result<Self> {
        if bytes.starts_with(&[0xd0, 0xcf, 0x11, 0xe0]) {
            return fail(format!(
                "{path} is either protected by a password or an Excel 97-2003 (.xls) file, so no sheet can be added to it."
            ));
        }
        let archive = match ZipArchive::read(bytes) {
            Ok(a) => a,
            Err(_) => return fail(format!("{path} isn't an Excel workbook, or it is damaged.")),
        };
        let parts: Vec<(String, Vec<u8>)> = archive
            .names()
            .filter(|n| !n.ends_with('/'))
            .map(|n| (n.to_string(), archive.get(n).unwrap_or_default().to_vec()))
            .collect();
        let mut names = BTreeSet::new();
        if archive.duplicates || !parts.iter().all(|(n, _)| names.insert(n.to_lowercase())) {
            return fail(format!(
                "{path} is damaged: it holds two parts of the same name."
            ));
        }
        let mut book = Book {
            parts,
            main: String::new(),
            date1904: false,
        };
        let main = book
            .rels("")
            .into_iter()
            .find(|r| r.kind == "officeDocument")
            .map(|r| r.part);
        let Some(main) = main.filter(|m| m.ends_with(".xml") && book.index(m).is_some()) else {
            return fail(format!(
                "{path} isn't an .xlsx workbook, so no sheet can be added to it."
            ));
        };
        book.main = main;
        let src = book.text(&book.main)?;
        if src.contains("http://purl.oclc.org/ooxml/") {
            return fail(format!(
                "{path} is a Strict Open XML workbook. Save it from Excel as a normal .xlsx first."
            ));
        }
        if !src.contains(MAIN_NS) {
            return fail(format!("{path} isn't an Excel workbook."));
        }
        book.date1904 = opens(&src)
            .iter()
            .any(|o| o.name == "workbookPr" && flag(o.attrs, "date1904"));
        Ok(book)
    }

    fn index(&self, part: &str) -> Option<usize> {
        self.parts
            .iter()
            .position(|(n, _)| n.eq_ignore_ascii_case(part))
    }

    fn text(&self, part: &str) -> Result<String> {
        let Some(i) = self.index(part) else {
            return fail(format!("{part} is missing from the workbook."));
        };
        match String::from_utf8(self.parts[i].1.clone()) {
            Ok(s) => Ok(s),
            Err(_) => fail(format!("{part} in the workbook isn't UTF-8.")),
        }
    }

    fn put(&mut self, part: &str, text: String) {
        match self.index(part) {
            Some(i) => self.parts[i].1 = text.into_bytes(),
            None => self.parts.push((part.to_string(), text.into_bytes())),
        }
    }

    fn rels(&self, part: &str) -> Vec<Rel> {
        let Ok(src) = self.text(&rels_path(part)) else {
            return Vec::new();
        };
        opens(&src)
            .iter()
            .filter(|o| o.name == "Relationship")
            .filter(|o| attr(o.attrs, "TargetMode").as_deref() != Some("External"))
            .filter_map(|o| {
                Some(Rel {
                    id: attr(o.attrs, "Id")?,
                    kind: attr(o.attrs, "Type")?.rsplit('/').next()?.to_string(),
                    part: resolve_part(part, &attr(o.attrs, "Target")?),
                })
            })
            .collect()
    }

    /// Lowercase names of the parts that can be reached from the package root.
    fn reachable(&self) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut todo = vec![String::new()];
        while let Some(part) = todo.pop() {
            for r in self.rels(&part) {
                if seen.insert(r.part.to_lowercase()) {
                    todo.push(r.part);
                }
            }
        }
        seen
    }

    /// Remove parts and their entries in the content types.
    fn remove(&mut self, gone: &BTreeSet<String>) -> Result<()> {
        if gone.is_empty() {
            return Ok(());
        }
        let rels: BTreeSet<String> = gone.iter().map(|p| rels_path(p)).collect();
        self.parts.retain(|(n, _)| {
            let n = n.to_lowercase();
            !gone.contains(&n) && !rels.contains(&n)
        });
        let types = self.text("[Content_Types].xml")?;
        let types = without(&types, "Override", |attrs| {
            attr(attrs, "PartName")
                .is_some_and(|p| gone.contains(&p.trim_start_matches('/').to_lowercase()))
        });
        self.put("[Content_Types].xml", types);
        Ok(())
    }

    /// The cell style number for each format code, adding them to the styles.
    fn add_styles(&mut self, codes: &[&str]) -> Result<Vec<usize>> {
        let Some(part) = self
            .rels(&self.main)
            .into_iter()
            .find(|r| r.kind == "styles")
            .map(|r| r.part)
        else {
            return fail("The workbook has no styles, so no sheet can be added to it.");
        };
        let mut src = self.text(&part)?;
        let mut first = 0;
        let mut inside = false;
        let mut id = 164;
        let mut fallback = false;
        for event in xml(&src) {
            match event {
                // The other half of an `mc:AlternateContent`.
                Event::Open {
                    name: "Fallback",
                    empty,
                    ..
                } => fallback = !empty,
                Event::Close("Fallback") => fallback = false,
                _ if fallback => {}
                Event::Open {
                    name: "cellXfs",
                    empty,
                    ..
                } => inside = !empty,
                Event::Close("cellXfs") => inside = false,
                Event::Open { name: "xf", .. } if inside => first += 1,
                Event::Open {
                    name: "numFmt",
                    attrs,
                    ..
                } => {
                    let used = attr(attrs, "numFmtId").and_then(|s| s.parse::<u32>().ok());
                    id = id.max(used.unwrap_or(0) + 1);
                }
                _ => {}
            }
        }
        if codes.is_empty() {
            return Ok(Vec::new());
        }
        let root = opens(&src)
            .into_iter()
            .find(|o| o.name == "styleSheet")
            .map(|o| (o.prefix.to_string(), o.end));
        let Some((p, after_root)) = root.filter(|_| first > 0) else {
            return fail("The workbook's styles can't be read, so no sheet can be added to it.");
        };
        let mut formats = String::new();
        let mut xfs = String::new();
        for (i, code) in codes.iter().enumerate() {
            let id = id + i as u32;
            formats += &format!(
                "<{p}numFmt numFmtId=\"{id}\" formatCode=\"{}\"/>",
                escape(code, true)
            );
            xfs += &format!(
                "<{p}xf numFmtId=\"{id}\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\"/>"
            );
        }
        src = insert_into(&src, "cellXfs", &xfs, codes.len())?;
        // Its place is first in the style sheet, before `cellXfs`.
        src = match opens(&src).iter().find(|o| o.name == "numFmts") {
            Some(o) if !o.empty => insert_into(&src, "numFmts", &formats, codes.len())?,
            Some(o) => splice(&src, o.start, o.end, &numfmts(&p, &formats, codes.len())),
            None => splice(
                &src,
                after_root,
                after_root,
                &numfmts(&p, &formats, codes.len()),
            ),
        };
        self.put(&part, src);
        Ok((first..first + codes.len()).collect())
    }

    /// Write a table as `sheet`, replacing the sheet of that name if there is
    /// one. Rows beyond what a sheet holds go to `sheet (2)` and so on.
    pub fn add_table(&mut self, sheet: &str, table: &Table) -> Result<Vec<String>> {
        self.add_table_in(sheet, table, MAX_ROWS)
    }

    fn add_table_in(&mut self, sheet: &str, table: &Table, max_rows: usize) -> Result<Vec<String>> {
        if table.columns.len() > MAX_COLUMNS {
            return fail(format!(
                "An Excel sheet holds {MAX_COLUMNS} columns and the file would have {}. Leave some out with KEEP or DROP.",
                table.columns.len()
            ));
        }
        let mut codes: Vec<&str> = Vec::new();
        for c in table.columns.iter().filter_map(|c| c.code.as_deref()) {
            if !codes.contains(&c) {
                codes.push(c);
            }
        }
        let numbers = self.add_styles(&codes)?;
        let styles: Vec<usize> = table
            .columns
            .iter()
            .map(|c| match &c.code {
                Some(code) => codes
                    .iter()
                    .position(|x| x == code)
                    .map_or(0, |i| numbers[i]),
                None => 0,
            })
            .collect();
        let per_sheet = max_rows - usize::from(table.headings);
        let mut written = Vec::new();
        for (i, first) in (0..table.n_cases.max(1)).step_by(per_sheet).enumerate() {
            let name = if i == 0 {
                sheet.to_string()
            } else {
                numbered(sheet, i + 1)
            };
            let last = (first + per_sheet).min(table.n_cases);
            self.put_sheet(&name, worksheet(table, &styles, first..last))?;
            written.push(name);
        }
        Ok(written)
    }

    fn put_sheet(&mut self, name: &str, body: String) -> Result<()> {
        let before = self.reachable();
        let main = self.main.clone();
        let src = self.text(&main)?;
        let rels = self.rels(&main);
        // Excel doesn't tell sheet names apart by case.
        let lower = name.to_lowercase();
        let mut old = None;
        let mut sheet_id = 1;
        for o in opens(&src).iter().filter(|o| o.name == "sheet") {
            let number = attr(o.attrs, "sheetId").and_then(|s| s.parse::<u32>().ok());
            sheet_id = sheet_id.max(number.unwrap_or(0) + 1);
            if attr(o.attrs, "name").is_some_and(|n| n.to_lowercase() == lower) {
                let id = attributes(o.attrs)
                    .find(|(n, _)| n.ends_with(":id"))
                    .map(|(_, v)| v);
                old = Some(rels.iter().find(|r| Some(r.id.as_str()) == id));
            }
        }
        match old {
            Some(Some(r)) if r.kind == "worksheet" => {
                let part = r.part.clone();
                self.put(&part, body);
                let own = rels_path(&part).to_lowercase();
                self.parts.retain(|(n, _)| n.to_lowercase() != own);
            }
            Some(_) => {
                return fail(format!(
                    "{name} in the workbook is a chart or macro sheet, so it can't be replaced."
                ));
            }
            None => {
                let n = (1..)
                    .find(|n| {
                        let part = resolve_part(&main, &format!("worksheets/sheet{n}.xml"));
                        self.index(&part).is_none()
                    })
                    .unwrap_or(1);
                let part = resolve_part(&main, &format!("worksheets/sheet{n}.xml"));
                let id = (1..)
                    .map(|n| format!("rId{n}"))
                    .find(|id| self.rel_id_is_free(&main, id))
                    .unwrap_or_default();
                self.put(&part, body);
                let list = rels_path(&main);
                let text = self.text(&list)?;
                let p = prefix(&text, "Relationships");
                let text = insert_into(
                    &text,
                    "Relationships",
                    &format!(
                        "<{p}Relationship Id=\"{id}\" Type=\"{REL_NS}/worksheet\" Target=\"worksheets/sheet{n}.xml\"/>"
                    ),
                    0,
                )?;
                self.put(&list, text);
                let types = self.text("[Content_Types].xml")?;
                let p = prefix(&types, "Types");
                let types = insert_into(
                    &types,
                    "Types",
                    &format!("<{p}Override PartName=\"/{part}\" ContentType=\"{SHEET_TYPE}\"/>"),
                    0,
                )?;
                self.put("[Content_Types].xml", types);
                let p = prefix(&src, "sheets");
                let src = insert_into(
                    &src,
                    "sheets",
                    &format!(
                        "<{p}sheet xmlns:r=\"{REL_NS}\" name=\"{}\" sheetId=\"{sheet_id}\" r:id=\"{id}\"/>",
                        escape(name, true)
                    ),
                    0,
                )?;
                self.put(&main, src);
            }
        }
        if old.is_some() {
            // Formulas elsewhere may read the old sheet, and Excel would show
            // the results it saved with them.
            let src = recalculate(&self.text(&main)?);
            self.put(&main, src);
            let list = rels_path(&main);
            let text = without(&self.text(&list)?, "Relationship", |attrs| {
                attr(attrs, "Type").is_some_and(|t| t.ends_with("/calcChain"))
            });
            self.put(&list, text);
            // What only the old sheet used: its comments, tables, drawings.
            let after = self.reachable();
            let gone = before.difference(&after).cloned().collect();
            self.remove(&gone)?;
        }
        Ok(())
    }

    fn rel_id_is_free(&self, part: &str, id: &str) -> bool {
        self.text(&rels_path(part)).is_ok_and(|src| {
            !opens(&src)
                .iter()
                .any(|o| attr(o.attrs, "Id").is_some_and(|x| x.eq_ignore_ascii_case(id)))
        })
    }

    pub fn save(self) -> Result<Vec<u8>> {
        let mut zip = ZipWriter::new(Vec::new());
        for (name, data) in &self.parts {
            zip.add(name, data)?;
        }
        zip.finish()
    }
}

struct Rel {
    id: String,
    kind: String,
    part: String,
}

/// `name (2)`, cut to fit Excel's 31 characters.
fn numbered(name: &str, n: usize) -> String {
    let tail = format!(" ({n})");
    let mut head = name.to_string();
    while head.encode_utf16().count() + tail.len() > 31 {
        head.pop();
    }
    head + &tail
}

fn worksheet(table: &Table, styles: &[usize], cases: std::ops::Range<usize>) -> String {
    use std::fmt::Write;
    let letters: Vec<String> = (0..table.columns.len()).map(col_index_to_letters).collect();
    let rows = cases.len() + usize::from(table.headings);
    let mut out = format!("{DECL}<worksheet xmlns=\"{MAIN_NS}\">");
    if let Some(last) = letters.last().filter(|_| rows > 0) {
        let _ = write!(out, "<dimension ref=\"A1:{last}{rows}\"/>");
    }
    out.push_str("<cols>");
    for (i, c) in table.columns.iter().enumerate() {
        let n = i + 1;
        let _ = write!(
            out,
            "<col min=\"{n}\" max=\"{n}\" width=\"{}\" customWidth=\"1\"/>",
            c.width.clamp(9, 40) + 2
        );
    }
    out.push_str("</cols><sheetData>");
    let mut row = 0;
    let text = |out: &mut String, col: usize, row: usize, s: &str| {
        let _ = write!(
            out,
            "<c r=\"{}{row}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
            letters[col],
            escape(s, false)
        );
    };
    if table.headings {
        row += 1;
        let _ = write!(out, "<row r=\"{row}\">");
        for (i, c) in table.columns.iter().enumerate() {
            text(&mut out, i, row, &c.heading);
        }
        out.push_str("</row>");
    }
    for case in cases {
        row += 1;
        let _ = write!(out, "<row r=\"{row}\">");
        for (i, style) in styles.iter().enumerate() {
            match (table.cell)(case, i) {
                OutCell::Blank => {}
                OutCell::Text(s) => text(&mut out, i, row, &s),
                OutCell::Number(n) => {
                    let _ = write!(
                        out,
                        "<c r=\"{}{row}\" s=\"{style}\"><v>{n}</v></c>",
                        letters[i]
                    );
                }
            }
        }
        out.push_str("</row>");
    }
    out.push_str("</sheetData></worksheet>");
    out
}

/// XML text or attribute value. Excel writes characters XML can't hold as
/// `_x001F_`, so text that already looks like that has its underscore escaped.
fn escape(s: &str, attribute: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for (i, c) in s.char_indices() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\t' | '\n' => out.push(c),
            '_' if !attribute
                && s.as_bytes().get(i + 1) == Some(&b'x')
                && s.as_bytes().get(i + 6) == Some(&b'_')
                && s.as_bytes()[i + 2..i + 6].iter().all(u8::is_ascii_hexdigit) =>
            {
                out.push_str("_x005F_");
            }
            c if (c as u32) < 0x20 || matches!(c, '\u{fffe}' | '\u{ffff}') => {
                out.push_str(&format!("_x{:04X}_", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Editing XML without rewriting the rest of it

struct Open<'a> {
    name: &'a str,
    /// Namespace prefix with its colon, or nothing.
    prefix: &'a str,
    attrs: &'a str,
    empty: bool,
    start: usize,
    end: usize,
}

/// Every start tag, with its place in the source.
fn opens(src: &str) -> Vec<Open<'_>> {
    let mut reader = xml(src);
    let mut out = Vec::new();
    while let Some(event) = reader.next() {
        if let Event::Open { name, attrs, empty } = event {
            // `name` is a slice of `src`.
            let at = name.as_ptr() as usize - src.as_ptr() as usize;
            let start = src[..at].rfind('<').unwrap_or(at);
            out.push(Open {
                name,
                prefix: &src[start + 1..at],
                attrs,
                empty,
                start,
                end: reader.pos,
            });
        }
    }
    out
}

/// The namespace prefix `name` is written with, colon included.
fn prefix(src: &str, name: &str) -> String {
    opens(src)
        .iter()
        .find(|o| o.name == name)
        .map_or_else(String::new, |o| o.prefix.to_string())
}

fn splice(src: &str, start: usize, end: usize, new: &str) -> String {
    [&src[..start], new, &src[end..]].concat()
}

/// Where the end tag that closes the element opened just before `from` starts
/// and ends.
fn closing(src: &str, from: usize, name: &str) -> Option<(usize, usize)> {
    let mut reader = Xml { src, pos: from };
    while let Some(event) = reader.next() {
        if matches!(event, Event::Close(n) if n == name) {
            return Some((src[..reader.pos].rfind('<')?, reader.pos));
        }
    }
    None
}

/// Add `new` at the end of the first `name` element, and `added` to its
/// `count` attribute.
fn insert_into(src: &str, name: &str, new: &str, added: usize) -> Result<String> {
    let all = opens(src);
    let Some(o) = all.iter().find(|o| o.name == name) else {
        return fail(format!(
            "The workbook has no <{name}>, so it can't be changed."
        ));
    };
    let mut tag = src[o.start..o.end].to_string();
    if let Some(count) = attributes(o.attrs)
        .find(|(n, _)| *n == "count")
        .map(|a| a.1)
        && let Ok(n) = count.parse::<usize>()
    {
        // Slices of `src` again, so this is the attribute's own place.
        let at = count.as_ptr() as usize - src.as_ptr() as usize - o.start;
        tag.replace_range(at..at + count.len(), &(n + added).to_string());
    }
    if o.empty {
        tag.truncate(tag.len() - 2);
        let whole = format!("{tag}>{new}</{}{name}>", o.prefix);
        return Ok(splice(src, o.start, o.end, &whole));
    }
    let Some((close, _)) = closing(src, o.end, name) else {
        return fail(format!("<{name}> in the workbook isn't closed."));
    };
    Ok([
        &src[..o.start],
        &tag,
        &src[o.end..close],
        new,
        &src[close..],
    ]
    .concat())
}

/// The source less every `name` element whose attributes `drop` picks.
fn without(src: &str, name: &str, drop: impl Fn(&str) -> bool) -> String {
    let mut out = String::with_capacity(src.len());
    let mut at = 0;
    for o in opens(src) {
        if o.name == name && drop(o.attrs) {
            out.push_str(&src[at..o.start]);
            at = if o.empty {
                o.end
            } else {
                closing(src, o.end, name).map_or(o.end, |c| c.1)
            };
        }
    }
    out.push_str(&src[at..]);
    out
}

/// Have Excel work out every formula when it opens the workbook.
fn recalculate(src: &str) -> String {
    const ON: &str = " fullCalcOnLoad=\"1\"";
    let all = opens(src);
    if let Some(o) = all.iter().find(|o| o.name == "calcPr") {
        if attributes(o.attrs).any(|(n, _)| n == "fullCalcOnLoad") {
            let tag = src[o.start..o.end]
                .replace("fullCalcOnLoad=\"0\"", ON.trim())
                .replace("fullCalcOnLoad=\"false\"", ON.trim());
            return splice(src, o.start, o.end, &tag);
        }
        let at = o.start + 1 + o.prefix.len() + o.name.len();
        return splice(src, at, at, ON);
    }
    // The schema fixes the order of a workbook's children.
    let after = all
        .iter()
        .filter(|o| {
            [
                "sheets",
                "functionGroups",
                "externalReferences",
                "definedNames",
            ]
            .contains(&o.name)
        })
        .filter_map(|o| {
            if o.empty {
                Some((o.end, o.prefix))
            } else {
                closing(src, o.end, o.name).map(|c| (c.1, o.prefix))
            }
        })
        .max();
    match after {
        Some((at, p)) => splice(src, at, at, &format!("<{p}calcPr{ON}/>")),
        None => src.to_string(),
    }
}

fn numfmts(prefix: &str, formats: &str, count: usize) -> String {
    format!("<{prefix}numFmts count=\"{count}\">{formats}</{prefix}numFmts>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_leave_the_rest_alone() {
        let src = "<?xml version=\"1.0\"?><x:a count='2'><!-- <b> --><x:b n=\"1\"/><x:b n=\"2\"></x:b> </x:a>";
        assert_eq!(
            insert_into(src, "a", "<x:b/>", 1).unwrap(),
            "<?xml version=\"1.0\"?><x:a count='3'><!-- <b> --><x:b n=\"1\"/><x:b n=\"2\"></x:b> <x:b/></x:a>"
        );
        assert_eq!(
            without(src, "b", |a| attr(a, "n").as_deref() == Some("2")),
            "<?xml version=\"1.0\"?><x:a count='2'><!-- <b> --><x:b n=\"1\"/> </x:a>"
        );
        assert_eq!(
            insert_into("<s><numFmts count=\"0\"/></s>", "numFmts", "<f/>", 1).unwrap(),
            "<s><numFmts count=\"1\"><f/></numFmts></s>"
        );
        assert_eq!(prefix(src, "b"), "x:");
    }

    #[test]
    fn formulas_are_worked_out_again() {
        for (src, want) in [
            (
                "<w><sheets><s/></sheets><definedNames/><calcPr calcId=\"1\"/></w>",
                "<w><sheets><s/></sheets><definedNames/><calcPr fullCalcOnLoad=\"1\" calcId=\"1\"/></w>",
            ),
            (
                "<w><sheets><s/></sheets><definedNames><n/></definedNames><extLst/></w>",
                "<w><sheets><s/></sheets><definedNames><n/></definedNames><calcPr fullCalcOnLoad=\"1\"/><extLst/></w>",
            ),
            (
                "<w><sheets/><calcPr fullCalcOnLoad=\"0\"/></w>",
                "<w><sheets/><calcPr fullCalcOnLoad=\"1\"/></w>",
            ),
        ] {
            assert_eq!(recalculate(src), want);
        }
    }

    #[test]
    fn text_that_xml_cannot_hold() {
        assert_eq!(
            escape("a<b & \u{1}\r\n", false),
            "a&lt;b &amp; _x0001__x000D_\n"
        );
        assert_eq!(escape("_x0041_ _x1", false), "_x005F_x0041_ _x1");
    }

    #[test]
    fn rows_past_the_limit_go_to_more_sheets() {
        let columns = [Column {
            heading: "n".into(),
            code: None,
            width: 8,
        }];
        let table = Table {
            columns: &columns,
            headings: true,
            n_cases: 5,
            cell: &|case, _| OutCell::Number((case + 1).to_string()),
        };
        let mut book = Book::empty();
        let long = "a name of exactly thirty-one ch";
        let names = book.add_table_in(long, &table, 3).unwrap();
        assert_eq!(
            names,
            [
                long,
                "a name of exactly thirty-on (2)",
                "a name of exactly thirty-on (3)"
            ]
        );
        let sheet = |n: usize| book.text(&format!("xl/worksheets/sheet{n}.xml")).unwrap();
        assert!(sheet(1).contains("<v>2</v>") && !sheet(1).contains("<v>3</v>"));
        assert!(sheet(3).contains("ref=\"A1:A2\"") && sheet(3).contains("<v>5</v>"));
        // Written again, the same sheets are replaced.
        book.add_table_in(long, &table, 3).unwrap();
        assert_eq!(
            book.text("xl/workbook.xml")
                .unwrap()
                .matches("sheetId")
                .count(),
            3
        );
        assert_eq!(book.save().unwrap()[..2], *b"PK");
    }
}
