//! ODS (OpenDocument Spreadsheet) reader for `GET DATA /TYPE=ODS`, and the ZIP
//! and naming code it shares with [`crate::excel`].
//!
//! Zero external dependencies: includes a self-contained ZIP central-directory
//! reader, RFC 1951 DEFLATE decompressor, and minimal ODS `content.xml` parser.

use stubhead_core::{
    Alignment, Column, ColumnValues, Dataset, Dictionary, Error, Format, FormatKind, Measure,
    Result, VarType, Variable,
};

#[derive(Clone, Debug)]
pub struct SpreadsheetOptions {
    pub path: String,
    pub sheet_index: Option<usize>, // 1-based
    pub sheet_name: Option<String>,
    pub cell_range: Option<((usize, usize), (usize, usize))>, // ((r0, c0), (r1, c1)) 0-based inclusive
    pub readnames: bool,
}

#[derive(Clone, Debug)]
struct OdsCell {
    is_string: bool,
    text: String,
    numeric: Option<f64>,
    empty: bool,
}

/// Parse an ODS workbook already read from `opts.path`.
pub fn read_ods(opts: &SpreadsheetOptions, bytes: &[u8]) -> Result<(Dataset, Vec<String>)> {
    let xml_bytes = Zip::open(bytes)
        .and_then(|zip| zip.read("content.xml").ok().flatten())
        .ok_or_else(|| Error::semantic(format!("ODS file {} missing content.xml", opts.path)))?;
    let xml = String::from_utf8_lossy(&xml_bytes);
    let tables = parse_ods_tables(&xml);
    let table = if let Some(ref wanted) = opts.sheet_name {
        tables
            .iter()
            .find(|(name, _)| name == wanted)
            .map(|(_, rows)| rows)
    } else {
        let idx = opts.sheet_index.unwrap_or(1).saturating_sub(1);
        tables.get(idx).map(|(_, rows)| rows)
    };

    let Some(rows) = table else {
        let names: Vec<&str> = tables.iter().map(|(name, _)| name.as_str()).collect();
        let wanted = match &opts.sheet_name {
            Some(name) => format!("named {name}"),
            None => format!("number {}", opts.sheet_index.unwrap_or(1)),
        };
        return Err(Error::semantic(format!(
            "GET DATA: {} has no sheet {wanted}. Its sheets are: {}.",
            opts.path,
            names.join(", ")
        )));
    };
    let empty = || {
        let warning = format!(
            "warning: Selected sheet or range of spreadsheet `{}' is empty.",
            opts.path
        );
        Ok((Dataset::default(), vec![warning]))
    };

    // Determine bounding box of cells to read.
    let (r0, c0, r1, c1) = if let Some(((sr, sc), (er, ec))) = opts.cell_range {
        (sr, sc, er, ec)
    } else {
        let mut max_r = 0usize;
        let mut max_c = 0usize;
        let mut found = false;
        for (ri, row) in rows.iter().enumerate() {
            for (ci, cell) in row.iter().enumerate() {
                if !cell.empty {
                    found = true;
                    max_r = max_r.max(ri);
                    max_c = max_c.max(ci);
                }
            }
        }
        if !found {
            return empty();
        }
        (0, 0, max_r, max_c)
    };

    let ncols = c1.saturating_sub(c0) + 1;
    let data_r0 = if opts.readnames { r0 + 1 } else { r0 };

    // Extract variable names.
    let mut names: Vec<String> = Vec::with_capacity(ncols);
    let mut used_lower: Vec<String> = Vec::new();
    for offset in 0..ncols {
        let col_idx = c0 + offset;
        let raw_name = if opts.readnames {
            get_cell(rows, r0, col_idx)
                .filter(|c| !c.empty)
                .map(|c| c.text.trim().to_string())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let base = if raw_name.is_empty() {
            format!("VAR{:03}", offset + 1)
        } else {
            sanitize_var_name(&raw_name)
        };
        let unique = make_unique_name(&base, &used_lower);
        used_lower.push(unique.to_ascii_lowercase());
        names.push(unique);
    }

    // Trim trailing completely empty rows within [data_r0..=r1].
    let mut last_non_empty_row: Option<usize> = None;
    for r in data_r0..=r1 {
        let any = (c0..=c1).any(|c| get_cell(rows, r, c).is_some_and(|cell| !cell.empty));
        if any {
            last_non_empty_row = Some(r);
        }
    }
    let Some(data_r1) = last_non_empty_row else {
        return empty();
    };

    // Infer column types from the first non-empty data row in each column.
    let mut col_is_str: Vec<bool> = vec![false; ncols];
    let mut col_str_width: Vec<u32> = vec![8; ncols];
    for offset in 0..ncols {
        let col_idx = c0 + offset;
        for r in data_r0..=data_r1 {
            if let Some(cell) = get_cell(rows, r, col_idx)
                && !cell.empty
            {
                if cell.is_string && cell.numeric.is_none() {
                    col_is_str[offset] = true;
                }
                break;
            }
        }
        if col_is_str[offset] {
            let mut max_len = 8usize;
            for r in data_r0..=data_r1 {
                if let Some(cell) = get_cell(rows, r, col_idx) {
                    max_len = max_len.max(cell.text.trim_end().len());
                }
            }
            col_str_width[offset] = max_len.min(255) as u32;
        }
    }

    let n_cases = data_r1 - data_r0 + 1;
    let mut dict = Dictionary::default();
    dict.n_cases = n_cases;
    let mut columns: Vec<Column> = Vec::with_capacity(ncols);
    let mut warnings: Vec<String> = Vec::new();

    for offset in 0..ncols {
        if col_is_str[offset] {
            let w = col_str_width[offset];
            let mut var = Variable::new(names[offset].clone(), VarType::String(w));
            let fmt = Format::new(FormatKind::A, w as u8, 0);
            var.print_format = fmt;
            var.write_format = fmt;
            var.measure = Measure::Nominal;
            var.alignment = Alignment::Left;
            dict.vars.push(var);
            columns.push(Column {
                values: ColumnValues::Str(Vec::with_capacity(n_cases)),
            });
        } else {
            let mut var = Variable::new(names[offset].clone(), VarType::Numeric);
            let fmt = Format::f8_2();
            var.print_format = fmt;
            var.write_format = fmt;
            var.measure = Measure::Nominal;
            var.alignment = Alignment::Right;
            dict.vars.push(var);
            columns.push(Column {
                values: ColumnValues::Num(Vec::with_capacity(n_cases)),
            });
        }
    }

    for r in data_r0..=data_r1 {
        for offset in 0..ncols {
            let col_idx = c0 + offset;
            let cell = get_cell(rows, r, col_idx);
            if col_is_str[offset] {
                let s = cell
                    .filter(|c| !c.empty)
                    .map(|c| c.text.trim_end().to_string());
                if let ColumnValues::Str(v) = &mut columns[offset].values {
                    v.push(s);
                }
            } else {
                let val = match cell {
                    None => f64::NAN,
                    Some(c) if c.empty => f64::NAN,
                    Some(c) => {
                        if let Some(n) = c.numeric {
                            n
                        } else if let Ok(n) = c.text.trim().parse::<f64>() {
                            n
                        } else {
                            let cell_ref = format!("{}{}", col_index_to_letters(col_idx), r + 1);
                            warnings.push(format!(
                                "warning: Cannot convert the value in the spreadsheet cell {cell_ref} to format (F8.2): Field contents are not numeric."
                            ));
                            f64::NAN
                        }
                    }
                };
                if let ColumnValues::Num(v) = &mut columns[offset].values {
                    v.push(val);
                }
            }
        }
    }

    Ok((
        Dataset {
            dict,
            columns,
            deleted: Vec::new(),
        },
        warnings,
    ))
}

pub fn parse_cell_range(spec: &str) -> Option<((usize, usize), (usize, usize))> {
    let (a, b) = spec.trim().split_once(':')?;
    let p0 = parse_cell_ref(a.trim())?;
    let p1 = parse_cell_ref(b.trim())?;
    Some((
        (p0.0.min(p1.0), p0.1.min(p1.1)),
        (p0.0.max(p1.0), p0.1.max(p1.1)),
    ))
}

pub(crate) fn parse_cell_ref(s: &str) -> Option<(usize, usize)> {
    let mut col = 0usize;
    let mut row_start = 0usize;
    for (i, ch) in s.char_indices() {
        if ch.is_ascii_alphabetic() {
            col = col * 26 + (ch.to_ascii_uppercase() as usize - b'A' as usize + 1);
            row_start = i + ch.len_utf8();
        } else {
            break;
        }
    }
    if col == 0 {
        return None;
    }
    let row: usize = s[row_start..].parse().ok()?;
    if row == 0 {
        return None;
    }
    Some((row - 1, col - 1))
}

pub(crate) fn col_index_to_letters(mut col: usize) -> String {
    let mut chars = Vec::new();
    loop {
        chars.push((b'A' + (col % 26) as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    chars.into_iter().rev().collect()
}

fn get_cell(rows: &[Vec<OdsCell>], r: usize, c: usize) -> Option<&OdsCell> {
    rows.get(r).and_then(|row| row.get(c))
}

fn sanitize_var_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '.' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "VAR".to_string()
    } else {
        out
    }
}

/// Turn a spreadsheet header into a variable name the way SPSS does: drop the
/// spaces and other characters a name can't hold, and put `@` before a first
/// character that can't start one. `None` if nothing usable is left.
pub(crate) fn valid_var_name(raw: &str) -> Option<String> {
    let kept: String = raw
        .chars()
        .filter(|c| c.is_alphanumeric() || "._$#@".contains(*c))
        .collect();
    let kept = kept.trim_matches('.');
    let first = kept.chars().next()?;
    if !kept.contains(char::is_alphanumeric) {
        return None;
    }
    const RESERVED: [&str; 13] = [
        "ALL", "AND", "BY", "EQ", "GE", "GT", "LE", "LT", "NE", "NOT", "OR", "TO", "WITH",
    ];
    let reserved = RESERVED.iter().any(|w| w.eq_ignore_ascii_case(kept));
    let mut name = if first.is_alphabetic() || first == '@' {
        kept.to_string()
    } else {
        format!("@{kept}")
    };
    if reserved {
        name.insert(0, '@');
    }
    // 64 bytes, less room for a suffix that tells two apart.
    while name.len() > 60 {
        name.pop();
    }
    Some(name.trim_end_matches('.').to_string())
}

pub(crate) fn make_unique_name(base: &str, used_lower: &[String]) -> String {
    if !used_lower.contains(&base.to_ascii_lowercase()) {
        return base.to_string();
    }
    for idx in 0..26u8 {
        let cand = format!("{base}_{}", (b'A' + idx) as char);
        if !used_lower.contains(&cand.to_ascii_lowercase()) {
            return cand;
        }
    }
    let mut n = 1usize;
    loop {
        let cand = format!("{base}_{n}");
        if !used_lower.contains(&cand.to_ascii_lowercase()) {
            return cand;
        }
        n += 1;
    }
}

// ---------------------------------------------------------------------------
// Minimal ODS content.xml parser

fn parse_ods_tables(xml: &str) -> Vec<(String, Vec<Vec<OdsCell>>)> {
    let mut tables = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find("<table:table ") {
        let start = pos + rel;
        let Some(tag_end_rel) = xml[start..].find('>') else {
            break;
        };
        let open_tag = &xml[start..start + tag_end_rel + 1];
        let name = xml_attr(open_tag, "table:name").unwrap_or_default();
        let body_start = start + tag_end_rel + 1;
        let Some(close_rel) = xml[body_start..].find("</table:table>") else {
            break;
        };
        let body = &xml[body_start..body_start + close_rel];
        let rows = parse_ods_rows(body);
        tables.push((name, rows));
        pos = body_start + close_rel + "</table:table>".len();
    }
    tables
}

fn parse_ods_rows(body: &str) -> Vec<Vec<OdsCell>> {
    let mut rows: Vec<Vec<OdsCell>> = Vec::new();
    let mut pos = 0usize;
    while pos < body.len() {
        let Some(rel) = body[pos..].find("<table:table-row") else {
            break;
        };
        let start = pos + rel;
        let next_ch = body[start + "<table:table-row".len()..].chars().next();
        if !matches!(next_ch, Some(' ' | '>' | '/')) {
            pos = start + "<table:table-row".len();
            continue;
        }
        let Some(tag_end_rel) = body[start..].find('>') else {
            break;
        };
        let open_tag = &body[start..start + tag_end_rel + 1];
        let repeat = xml_attr(open_tag, "table:number-rows-repeated")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(1)
            .min(1 << 20);
        if open_tag.ends_with("/>") {
            for _ in 0..repeat {
                rows.push(Vec::new());
            }
            pos = start + tag_end_rel + 1;
            continue;
        }
        let inner_start = start + tag_end_rel + 1;
        let Some(close_rel) = body[inner_start..].find("</table:table-row>") else {
            break;
        };
        let inner = &body[inner_start..inner_start + close_rel];
        let row_cells = parse_ods_cells(inner);
        let is_all_empty = row_cells.iter().all(|c| c.empty);
        let eff_repeat = if is_all_empty && repeat > 256 {
            1
        } else {
            repeat
        };
        for _ in 0..eff_repeat {
            rows.push(row_cells.clone());
        }
        pos = inner_start + close_rel + "</table:table-row>".len();
    }
    rows
}

fn parse_ods_cells(row_xml: &str) -> Vec<OdsCell> {
    let mut cells: Vec<OdsCell> = Vec::new();
    let mut pos = 0usize;
    while pos < row_xml.len() {
        let Some(rel) = row_xml[pos..].find("<table:") else {
            break;
        };
        let start = pos + rel;
        let rest = &row_xml[start..];
        let is_cell = rest.starts_with("<table:table-cell")
            && matches!(
                rest["<table:table-cell".len()..].chars().next(),
                Some(' ' | '>' | '/')
            );
        let is_covered = rest.starts_with("<table:covered-table-cell")
            && matches!(
                rest["<table:covered-table-cell".len()..].chars().next(),
                Some(' ' | '>' | '/')
            );
        if !is_cell && !is_covered {
            pos = start + "<table:".len();
            continue;
        }
        let Some(tag_end_rel) = rest.find('>') else {
            break;
        };
        let open_tag = &rest[..tag_end_rel + 1];
        let repeat = xml_attr(open_tag, "table:number-columns-repeated")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(1);
        let self_closing = open_tag.ends_with("/>");
        let close_tag = if is_cell {
            "</table:table-cell>"
        } else {
            "</table:covered-table-cell>"
        };
        let inner = if self_closing {
            pos = start + tag_end_rel + 1;
            ""
        } else {
            let inner_start = start + tag_end_rel + 1;
            let Some(close_rel) = row_xml[inner_start..].find(close_tag) else {
                break;
            };
            pos = inner_start + close_rel + close_tag.len();
            &row_xml[inner_start..inner_start + close_rel]
        };

        let val_type = xml_attr(open_tag, "office:value-type").unwrap_or_default();
        let office_val = xml_attr(open_tag, "office:value");
        let text = extract_text_p(inner);
        let is_empty = val_type.is_empty() && text.is_empty();
        let cell = if is_empty {
            OdsCell {
                is_string: false,
                text: String::new(),
                numeric: None,
                empty: true,
            }
        } else if matches!(val_type.as_str(), "float" | "currency" | "percentage") {
            let num = office_val
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| text.trim().parse::<f64>().ok());
            OdsCell {
                is_string: false,
                text,
                numeric: num,
                empty: false,
            }
        } else {
            OdsCell {
                is_string: true,
                text,
                numeric: None,
                empty: false,
            }
        };

        // Ignore huge trailing repeated empty cells.
        if cell.empty && repeat > 256 {
            continue;
        }
        let cap = repeat.min(16_384);
        for _ in 0..cap {
            cells.push(cell.clone());
        }
    }
    cells
}

fn xml_attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let pos = tag.find(&needle)?;
    let start = pos + needle.len();
    let end = tag[start..].find('"')?;
    Some(xml_unescape(&tag[start..start + end]))
}

fn extract_text_p(inner: &str) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    while let Some(rel) = inner[pos..].find("<text:p") {
        let start = pos + rel;
        let Some(gt) = inner[start..].find('>') else {
            break;
        };
        let open = &inner[start..start + gt + 1];
        if open.ends_with("/>") {
            pos = start + gt + 1;
            continue;
        }
        let body_start = start + gt + 1;
        let Some(end_rel) = inner[body_start..].find("</text:p>") else {
            break;
        };
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&strip_xml_tags(&inner[body_start..body_start + end_rel]));
        pos = body_start + end_rel + "</text:p>".len();
    }
    out
}

fn strip_xml_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in s.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    xml_unescape(&out)
}

/// Replace the five named entities and character references, once each:
/// `&amp;lt;` is the text `&lt;`.
pub(crate) fn xml_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let known = rest.find(';').and_then(|end| {
            let c = match &rest[1..end] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                name => {
                    let code = name.strip_prefix('#')?;
                    let code = match code.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => code.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end + 1))
        });
        let (c, len) = known.unwrap_or(('&', 1));
        out.push(c);
        rest = &rest[len..];
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------------
// Self-contained ZIP reader + RFC 1951 DEFLATE decompressor

fn u16_le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_le(b: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(..8)?.try_into().ok()?))
}

struct ZipEntry {
    name: String,
    method: u16,
    crc: u32,
    packed: usize,
    size: usize,
    offset: usize,
}

/// The members of a ZIP archive, from its central directory.
pub(crate) struct Zip<'a> {
    bytes: &'a [u8],
    entries: Vec<ZipEntry>,
}

/// A member bigger than this once unpacked is refused.
const MAX_MEMBER: usize = 4 << 30;

impl<'a> Zip<'a> {
    pub(crate) fn open(bytes: &'a [u8]) -> Option<Self> {
        // Locate End of Central Directory record (PK\x05\x06).
        let last = bytes.len().checked_sub(22)?;
        let eocd = (bytes.len().saturating_sub(65_557)..=last)
            .rev()
            .find(|p| bytes[*p..].starts_with(b"PK\x05\x06"))?;
        let count = u16_le(bytes, eocd + 10) as usize;
        let mut p = u32_le(bytes, eocd + 16) as usize;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let head = bytes.get(p..p.checked_add(46)?)?;
            if !head.starts_with(b"PK\x01\x02") {
                return None;
            }
            let name_len = u16_le(head, 28) as usize;
            let extra_len = u16_le(head, 30) as usize;
            let name = bytes.get(p + 46..p + 46 + name_len)?;
            let mut extra = bytes.get(p + 46 + name_len..p + 46 + name_len + extra_len)?;
            let mut size = u64::from(u32_le(head, 24));
            let mut packed = u64::from(u32_le(head, 20));
            let mut offset = u64::from(u32_le(head, 42));
            // Fields that don't fit in 32 bits (or that a streaming writer
            // didn't try to fit) are in the ZIP64 extra field, in this order.
            while extra.len() >= 4 {
                let len = u16_le(extra, 2) as usize;
                let body = extra.get(4..4 + len)?;
                if u16_le(extra, 0) == 1 {
                    let mut wide = body;
                    for field in [&mut size, &mut packed, &mut offset] {
                        if *field == u64::from(u32::MAX) {
                            *field = u64_le(wide)?;
                            wide = &wide[8..];
                        }
                    }
                }
                extra = &extra[4 + len..];
            }
            entries.push(ZipEntry {
                // Some writers use backslashes.
                name: String::from_utf8_lossy(name).replace('\\', "/"),
                method: u16_le(head, 10),
                crc: u32_le(head, 16),
                packed: usize::try_from(packed).ok()?,
                size: usize::try_from(size).ok()?,
                offset: usize::try_from(offset).ok()?,
            });
            p += 46 + name_len + extra_len + u16_le(head, 32) as usize;
        }
        Some(Zip { bytes, entries })
    }

    /// One member unpacked and checked, or `None` if there is no such member.
    pub(crate) fn read(&self, wanted: &str) -> std::result::Result<Option<Vec<u8>>, String> {
        let Some(entry) = self.entries.iter().find(|e| e.name == wanted).or_else(|| {
            // Part names don't differ by case alone.
            self.entries
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(wanted))
        }) else {
            return Ok(None);
        };
        if entry.size > MAX_MEMBER {
            return Err(format!("{wanted} is too big to read"));
        }
        let unpacked = || {
            let start = entry.offset;
            let head = self.bytes.get(start..start.checked_add(30)?)?;
            if !head.starts_with(b"PK\x03\x04") {
                return None;
            }
            let data = start + 30 + u16_le(head, 26) as usize + u16_le(head, 28) as usize;
            let payload = self.bytes.get(data..data.checked_add(entry.packed)?)?;
            match entry.method {
                0 => Some(payload.to_vec()),
                8 => inflate_raw(payload, entry.size),
                _ => None,
            }
        };
        unpacked()
            .filter(|out| out.len() == entry.size && crc32(out) == entry.crc)
            .map(Some)
            .ok_or_else(|| format!("{wanted} can't be unpacked"))
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        *slot = (0..8).fold(i as u32, |c, _| {
            if c & 1 == 1 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            }
        });
    }
    !data.iter().fold(!0u32, |crc, b| {
        table[((crc ^ u32::from(*b)) & 0xff) as usize] ^ (crc >> 8)
    })
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn ensure(&mut self, n: u8) -> Option<()> {
        while self.bit_cnt < n {
            if self.pos >= self.data.len() {
                return None;
            }
            self.bit_buf |= (self.data[self.pos] as u32) << self.bit_cnt;
            self.pos += 1;
            self.bit_cnt += 8;
        }
        Some(())
    }

    fn read_bits(&mut self, n: u8) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        self.ensure(n)?;
        let val = self.bit_buf & ((1u32 << n) - 1);
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Some(val)
    }

    fn align_byte(&mut self) {
        let drop = self.bit_cnt % 8;
        self.bit_buf >>= drop;
        self.bit_cnt -= drop;
    }

    fn read_u16_aligned(&mut self) -> Option<u16> {
        let lo = self.read_bits(8)?;
        let hi = self.read_bits(8)?;
        Some((lo | (hi << 8)) as u16)
    }
}

struct HuffTable {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffTable {
    fn from_lengths(lengths: &[u8]) -> Option<Self> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len as usize >= 16 {
                return None;
            }
            if len > 0 {
                counts[len as usize] += 1;
            }
        }
        let mut offsets = [0u16; 16];
        let mut total = 0u16;
        for bits in 1..16 {
            offsets[bits] = total;
            total += counts[bits];
        }
        let mut symbols = vec![0u16; total as usize];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[len as usize] as usize;
                symbols[idx] = sym as u16;
                offsets[len as usize] += 1;
            }
        }
        Some(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader) -> Option<u16> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0usize;
        for bits in 1..16 {
            code |= br.read_bits(1)? as i32;
            let count = self.counts[bits] as i32;
            if code - count < first {
                return Some(self.symbols[index + (code - first) as usize]);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

/// `limit` is the size the archive declares; a stream that goes past it is
/// damaged or a bomb.
fn inflate_raw(input: &[u8], limit: usize) -> Option<Vec<u8>> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut br = BitReader::new(input);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                br.align_byte();
                let len = br.read_u16_aligned()? as usize;
                let _nlen = br.read_u16_aligned()?;
                for _ in 0..len {
                    out.push(br.read_bits(8)? as u8);
                }
            }
            1 | 2 => {
                let (lit_tbl, dist_tbl) = if btype == 1 {
                    let mut lit_lens = [0u8; 288];
                    lit_lens[..144].fill(8);
                    lit_lens[144..256].fill(9);
                    lit_lens[256..280].fill(7);
                    lit_lens[280..288].fill(8);
                    let dist_lens = [5u8; 32];
                    (
                        HuffTable::from_lengths(&lit_lens)?,
                        HuffTable::from_lengths(&dist_lens)?,
                    )
                } else {
                    let hlit = br.read_bits(5)? as usize + 257;
                    let hdist = br.read_bits(5)? as usize + 1;
                    let hclen = br.read_bits(4)? as usize + 4;
                    let mut cl_lens = [0u8; 19];
                    for i in 0..hclen {
                        cl_lens[CL_ORDER[i]] = br.read_bits(3)? as u8;
                    }
                    let cl_tbl = HuffTable::from_lengths(&cl_lens)?;
                    let total = hlit + hdist;
                    let mut lens = Vec::with_capacity(total);
                    while lens.len() < total {
                        let sym = cl_tbl.decode(&mut br)?;
                        match sym {
                            0..=15 => lens.push(sym as u8),
                            16 => {
                                let prev = *lens.last()?;
                                let rep = br.read_bits(2)? as usize + 3;
                                lens.resize(lens.len() + rep, prev);
                            }
                            17 => {
                                let rep = br.read_bits(3)? as usize + 3;
                                lens.resize(lens.len() + rep, 0);
                            }
                            18 => {
                                let rep = br.read_bits(7)? as usize + 11;
                                lens.resize(lens.len() + rep, 0);
                            }
                            _ => return None,
                        }
                    }
                    (
                        HuffTable::from_lengths(&lens[..hlit])?,
                        HuffTable::from_lengths(&lens[hlit..hlit + hdist])?,
                    )
                };

                loop {
                    let sym = lit_tbl.decode(&mut br)?;
                    if sym < 256 {
                        out.push(sym as u8);
                        if out.len() > limit {
                            return None;
                        }
                    } else if sym == 256 {
                        break;
                    } else {
                        let lidx = (sym as usize).checked_sub(257)?;
                        let len = *LEN_BASE.get(lidx)? as usize
                            + br.read_bits(*LEN_EXTRA.get(lidx)?)? as usize;
                        let dsym = dist_tbl.decode(&mut br)? as usize;
                        let dist = *DIST_BASE.get(dsym)? as usize
                            + br.read_bits(*DIST_EXTRA.get(dsym)?)? as usize;
                        if dist == 0 || dist > out.len() {
                            return None;
                        }
                        if out.len() + len > limit {
                            return None;
                        }
                        for _ in 0..len {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    }
                }
            }
            _ => return None,
        }
        if out.len() > limit {
            return None;
        }
        if bfinal == 1 {
            break;
        }
    }
    Some(out)
}
