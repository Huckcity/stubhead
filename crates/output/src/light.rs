//! The SPV "light" table binary member.
//!
//! A light member packs a whole pivot table into one binary file: header,
//! titles, footnotes, styling, dimensions, categories and cells.  This module
//! encodes our [`Table`] IR into that format and decodes foreign tables back to
//! the closest table the IR can express.
//!
//! The encoding follows `doc/dev/spv-file-format.texi` and PSPP's
//! `src/output/spv/spv-writer.c` byte for byte: little-endian integers unless
//! a field is documented as big-endian, 32-bit string lengths, and version 3
//! member framing.

use stubhead_core::{Cell, Error, Result, Table};

const VERSION: u32 = 3;

/// A table decoded from a light member, with the ids the structure member and
/// header carry.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedTable {
    pub table: Table,
    pub table_id: u64,
}

// ---------------------------------------------------------------------------
// Writer

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn new() -> Self {
        Writer { buf: Vec::new() }
    }

    fn u8(&mut self, b: u8) {
        self.buf.push(b);
    }

    fn bool(&mut self, b: bool) {
        self.buf.push(if b { 1 } else { 0 });
    }

    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn be32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn string(&mut self, s: &str) {
        let bytes = s.as_bytes();
        self.u32(bytes.len() as u32);
        self.bytes(bytes);
    }

    fn bestring(&mut self, s: &str) {
        let bytes = s.as_bytes();
        self.be32(bytes.len() as u32);
        self.bytes(bytes);
    }

    fn count_start(&mut self) -> usize {
        let at = self.buf.len();
        self.u32(0);
        at
    }

    fn count_end(&mut self, at: usize) {
        let len = self.buf.len() - at - 4;
        self.buf[at..at + 4].copy_from_slice(&(len as u32).to_le_bytes());
    }

    fn becount_end(&mut self, at: usize) {
        let len = self.buf.len() - at - 4;
        self.buf[at..at + 4].copy_from_slice(&(len as u32).to_be_bytes());
    }
}

fn put_empty_value_mod(w: &mut Writer) {
    w.u8(0x58);
}

fn put_text_value(w: &mut Writer, text: &str) {
    w.u8(3); // text value, localized + canonical form
    w.string(text);
    put_empty_value_mod(w);
    w.string(""); // id
    w.string(text); // English form
    w.bool(true); // fixed text
}

fn put_num_value(w: &mut Writer, x: f64, decimals: u8) {
    // SPSS represents system-missing as the most negative double.
    let x = if x.is_nan() { f64::MIN } else { x };
    w.u8(1);
    put_empty_value_mod(w);
    let fmt = ((5u32) << 16) | ((40u32) << 8) | decimals.min(15) as u32;
    w.u32(fmt);
    w.f64(x);
}

fn put_optional_text(w: &mut Writer, text: Option<&str>) {
    match text {
        Some(text) => {
            w.u8(0x31);
            put_text_value(w, text);
        }
        None => w.u8(0x58),
    }
}

/// Encodes a table as a light detail member.
pub fn encode(table: &Table, table_id: u64) -> Result<Vec<u8>> {
    let mut w = Writer::new();
    let n_rows = table.rows.len();
    let width = table
        .rows
        .iter()
        .map(Vec::len)
        .chain(std::iter::once(table.column_titles.len()))
        .max()
        .unwrap_or(0);
    let n_cols = width;

    // Header.
    w.bytes(&[0x01, 0x00]);
    w.u32(VERSION);
    w.bool(true); // x0
    w.bool(false); // x1
    w.bool(false); // rotate inner column labels
    w.bool(false); // rotate outer row labels
    w.bool(true); // x2
    w.u32(0x15); // x3
    w.u32(48); // min col heading width
    w.u32(480); // max col heading width
    w.u32(48); // min row heading width
    w.u32(480); // max row heading width
    w.u64(table_id);

    // Titles.
    put_text_value(&mut w, &table.title);
    put_text_value(&mut w, &table.title); // subtype
    w.u8(0x31);
    put_text_value(&mut w, &table.title); // user title
    put_optional_text(&mut w, None); // corner text
    put_optional_text(&mut w, None); // caption

    // Footnotes.
    w.u32(table.footnotes.len() as u32);
    for note in &table.footnotes {
        put_text_value(&mut w, note);
        w.u8(0x58); // no custom marker
        w.i32(1); // show
    }

    // Areas: title, caption, footer, corner, column labels, row labels,
    // data, layers.
    for index in 1..=8u8 {
        let (halign, bold) = match index {
            1 => (0u32, true),
            5 => (0, true),
            6 => (2, false),
            7 => (4, false),
            _ => (0, false),
        };
        w.u8(index);
        w.u8(0x31);
        w.string("SansSerif");
        w.f32(12.0);
        w.u32(if bold { 1 } else { 0 }); // bold bit
        w.bool(false); // underline
        w.u32(halign);
        w.u32(0); // valign center
        w.string("#000000");
        w.string("#ffffff");
        w.bool(false); // alternate rows
        w.string("");
        w.string("");
        w.u32(40); // left margin
        w.u32(40); // right margin
        w.u32(20); // top margin
        w.u32(20); // bottom margin
    }

    // Borders: 19 border types, big-endian framing.
    let at = w.count_start();
    w.be32(1); // endian marker
    w.be32(19);
    for border_type in 0..19u32 {
        let stroke = match border_type {
            0 => 0,       // title: none
            1..=8 => 1,   // frames: solid
            11..=18 => 4, // dimension/category rules: thin
            _ => 0,
        };
        w.be32(border_type);
        w.be32(stroke);
        w.be32(0xff00_0000);
    }
    w.bool(false); // show grid lines
    w.bytes(&[0, 0, 0]);
    w.count_end(at);

    // Print settings.
    let at = w.count_start();
    w.be32(1); // endian marker
    w.bool(false); // all layers
    w.bool(false); // paginate layers
    w.bool(false); // fit width
    w.bool(false); // fit length
    w.bool(false); // top continuation
    w.bool(false); // bottom continuation
    w.be32(0); // orphan lines
    w.bestring(""); // continuation string
    w.count_end(at);

    // Table settings: one entry plus null padding.
    let at = w.count_start();
    w.be32(1); // endian marker
    w.be32(4); // x5
    w.be32(0); // current layer
    w.bool(false); // omit empty
    w.bool(false); // row labels in corner
    w.bool(true); // show alphabetic markers
    w.bool(true); // footnote marker superscripts
    w.u8(0); // x6
    let keep = w.count_start();
    w.be32(0); // row breaks
    w.be32(0); // column breaks
    w.be32(0); // row keeps
    w.be32(0); // column keeps
    w.be32(0); // row point keeps
    w.be32(0); // column point keeps
    w.becount_end(keep);
    w.bestring(""); // notes
    w.bestring(""); // table look
    w.bytes(&[0u8; 82]);
    w.count_end(at);

    // Formats: widths, locale, current layer, Y0/Y1/Y2 and the version 3
    // extra blocks.
    w.u32(0); // n-widths
    w.string("en_US.UTF-8");
    w.u32(0); // current layer
    w.bool(false); // x7
    w.bool(false); // x8
    w.bool(true); // x9
    put_y0(&mut w);
    put_custom_currency(&mut w);
    let formats = w.count_start();
    let x1_block = w.count_start();
    // X1
    w.bool(false); // x14
    w.u8(1); // show title
    w.bool(false); // x16
    w.u8(0); // lang
    w.u8(0); // show variables
    w.u8(0); // show values
    w.i32(-1); // x18
    w.i32(-1); // x19
    w.bytes(&[0u8; 17]);
    w.bool(false); // x20
    w.bool(true); // show caption
    let x2_block = w.count_start();
    w.u32(0); // n row heights
    w.u32(0); // n style map
    w.u32(0); // n styles
    w.u32(0); // empty count of (i0 i0)?
    w.count_end(x2_block);
    w.count_end(x1_block);
    let x3_block = w.count_start();
    w.bytes(&[0x01, 0x00]);
    w.u8(4); // x21
    w.bytes(&[0, 0, 0]);
    put_y1(&mut w);
    w.f64(0.0001); // small
    w.u8(1);
    w.string(""); // dataset
    w.string(""); // datafile
    w.u32(0); // i0
    w.u32(0); // date
    w.u32(0); // i0
    put_y2(&mut w);
    w.count_end(x3_block);
    w.count_end(formats);

    // Dimensions: one row dimension and one column dimension.
    w.u32(2);
    put_dimension(&mut w, "Rows", 0, 0, n_rows, |_| String::new());
    put_dimension(&mut w, "Columns", 1, 1, n_cols, |c| {
        table.column_titles.get(c).cloned().unwrap_or_default()
    });

    // Axes: 0 layers, 1 row dimension (dimension 0), 1 column (dimension 1).
    w.u32(0);
    w.u32(1);
    w.u32(1);
    w.u32(0);
    w.u32(1);

    // Cells.  Empty cells are omitted from the member; readers see them as
    // empty.  Index = row * n_cols + column (inner dimension first).
    let mut cells = Vec::new();
    for (r, row) in table.rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if matches!(cell, Cell::Empty) {
                continue;
            }
            cells.push((r as u64 * n_cols as u64 + c as u64, cell));
        }
    }
    w.u32(cells.len() as u32);
    for (index, cell) in cells {
        w.u64(index);
        match cell {
            Cell::Num(x, d) => put_num_value(&mut w, *x, *d),
            Cell::Text(s) => put_text_value(&mut w, s),
            Cell::Empty => unreachable!(),
        }
    }
    w.u8(0x01);
    Ok(w.buf)
}

fn put_y0(w: &mut Writer) {
    w.u32(1969); // epoch
    w.u8(b'.');
    w.u8(b',');
}

fn put_custom_currency(w: &mut Writer) {
    w.u32(5);
    for _ in 0..5 {
        w.string("-,,,");
    }
}

fn put_y1(w: &mut Writer) {
    w.string("Stubhead"); // command
    w.string(""); // command-local
    w.string("en"); // language
    w.string("UTF-8"); // charset
    w.string("en_US.UTF-8"); // locale
    w.bool(false); // x10
    w.bool(false); // include leading zero
    w.bool(true); // x12
    w.bool(true); // x13
    put_y0(w);
}

fn put_y2(w: &mut Writer) {
    put_custom_currency(w);
    w.u8(b'.'); // missing value character
    w.bool(false); // x17
}

fn put_dimension(
    w: &mut Writer,
    name: &str,
    axis: u8,
    index: usize,
    n_leaves: usize,
    leaf_name: impl Fn(usize) -> String,
) {
    put_text_value(w, name);
    w.u8(0); // x1
    w.u8(axis); // x2: 0 rows, 1 columns, 2 layers
    w.u32(2); // x3
    w.bool(true); // hide dimension label
    w.bool(false); // hide all labels
    w.u8(0x01);
    w.u32(index as u32);
    w.u32(n_leaves as u32);
    for leaf in 0..n_leaves {
        put_text_value(w, &leaf_name(leaf));
        w.bytes(&[0, 0, 0]); // leaf discriminator
        w.u32(2);
        w.u32(leaf as u32); // leaf index
        w.u32(0);
    }
}

// ---------------------------------------------------------------------------
// Reader

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }

    fn err(&self, message: impl Into<String>) -> Error {
        Error::format(self.pos as u64, message)
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn need(&self, n: usize) -> Result<()> {
        if self.remaining() < n {
            return Err(self.err("light table member is truncated"));
        }
        Ok(())
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn u8(&mut self) -> Result<u8> {
        self.need(1)?;
        let b = self.data[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn bool(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }

    fn u16(&mut self) -> Result<u16> {
        self.need(2)?;
        let v = u16::from_le_bytes([self.data[self.pos], self.data[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }

    fn u32(&mut self) -> Result<u32> {
        self.need(4)?;
        let v = u32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        Ok(v)
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }

    fn u64(&mut self) -> Result<u64> {
        self.need(8)?;
        let v = u64::from_le_bytes(self.data[self.pos..self.pos + 8].try_into().unwrap());
        self.pos += 8;
        Ok(v)
    }

    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }

    fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.u64()?))
    }

    fn be32(&mut self) -> Result<u32> {
        self.need(4)?;
        let v = u32::from_be_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        Ok(v)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        self.need(n)?;
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn skip(&mut self, n: usize) -> Result<()> {
        self.need(n)?;
        self.pos += n;
        Ok(())
    }

    fn string(&mut self) -> Result<String> {
        let len = self.u32()? as usize;
        if len > self.remaining() {
            return Err(self.err("string length exceeds member size"));
        }
        let bytes = self.bytes(len)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn bestring(&mut self) -> Result<String> {
        let len = self.be32()? as usize;
        if len > self.remaining() {
            return Err(self.err("string length exceeds member size"));
        }
        let bytes = self.bytes(len)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    /// Reads a count and rejects counts that cannot possibly fit.
    fn count(&mut self, min_bytes: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n.saturating_mul(min_bytes.max(1)) > self.remaining() {
            return Err(self.err(format!("count {n} exceeds member size")));
        }
        Ok(n)
    }
}

#[derive(Clone, Debug)]
enum LightValue {
    Num(f64, u8, u32),
    Text(String),
    Template(String, Vec<Vec<LightValue>>),
}

impl LightValue {
    fn text(&self) -> String {
        match self {
            LightValue::Num(x, d, _) => format_number(*x, *d),
            LightValue::Text(s) => s.clone(),
            LightValue::Template(template, args) => render_template(template, args),
        }
    }
}

fn format_number(x: f64, decimals: u8) -> String {
    if x.is_nan() {
        return ".".into();
    }
    format!("{:.1$}", x, decimals.min(15) as usize)
}

fn read_value_mod(r: &mut Reader, version: u32) -> Result<()> {
    match r.u8()? {
        0x58 => Ok(()),
        0x31 => {
            let n_refs = r.count(2)?;
            r.skip(n_refs * 2)?;
            let n_subs = r.count(4)?;
            for _ in 0..n_subs {
                r.string()?;
            }
            if version == 1 {
                // v1(00 (i1 | i2) 00? 00? int32 00? 00?)
                let first = r.u8()?;
                if first != 0 {
                    return Err(r.err("malformed version 1 value modifier"));
                }
                let kind = r.u32()?;
                if kind != 1 && kind != 2 {
                    return Err(r.err("malformed version 1 value modifier"));
                }
                for _ in 0..2 {
                    if r.peek() == Some(0) {
                        r.skip(1)?;
                    }
                }
                let _ = r.u32()?;
                for _ in 0..2 {
                    if r.peek() == Some(0) {
                        r.skip(1)?;
                    }
                }
            } else {
                let len = r.u32()? as usize;
                if len > r.remaining() {
                    return Err(r.err("value modifier exceeds member size"));
                }
                let end = r.pos + len;
                let template_len = r.u32()? as usize;
                if template_len > end.saturating_sub(r.pos) {
                    return Err(r.err("template string exceeds value modifier"));
                }
                let template_end = r.pos + template_len;
                if template_len > 0 {
                    let inner_len = r.u32()? as usize;
                    if inner_len > template_end.saturating_sub(r.pos) {
                        return Err(r.err("template prefix exceeds template string"));
                    }
                    r.skip(inner_len)?;
                    if r.peek() == Some(0x31) {
                        r.skip(1)?;
                        r.string()?;
                    } else if r.peek() == Some(0x58) {
                        r.skip(1)?;
                    }
                }
                r.pos = template_end;
                // Style pair: font style and cell style, each present or 0x58.
                // We do not render per-cell styles, but we must consume them.
                match r.u8()? {
                    0x31 => skip_font_style(r, end)?,
                    0x58 => {}
                    _ => return Err(r.err("malformed style pair")),
                }
                match r.u8()? {
                    0x31 => skip_cell_style(r, end)?,
                    0x58 => {}
                    _ => return Err(r.err("malformed style pair")),
                }
                if r.pos != end {
                    // Tolerate padding but never read outside the section.
                    if r.pos > end {
                        return Err(r.err("value modifier overflow"));
                    }
                    r.pos = end;
                }
            }
            Ok(())
        }
        other => Err(r.err(format!("malformed value modifier tag {other:#04x}"))),
    }
}

fn check_style_end(r: &Reader, end: usize) -> Result<()> {
    if r.pos > end {
        return Err(r.err("inline style exceeds value modifier"));
    }
    Ok(())
}

fn skip_font_style(r: &mut Reader, end: usize) -> Result<()> {
    for _ in 0..4 {
        r.bool()?;
    }
    r.string()?;
    r.string()?;
    r.string()?;
    r.u8()?;
    check_style_end(r, end)
}

fn skip_cell_style(r: &mut Reader, end: usize) -> Result<()> {
    r.u32()?; // halign
    r.u32()?; // valign
    r.f64()?; // decimal offset
    for _ in 0..4 {
        r.u16()?;
    }
    check_style_end(r, end)
}

fn read_value(r: &mut Reader, version: u32) -> Result<LightValue> {
    for _ in 0..4 {
        if r.peek() != Some(0) {
            break;
        }
        r.skip(1)?;
    }
    match r.u8()? {
        1 => {
            read_value_mod(r, version)?;
            let format = r.u32()?;
            let x = r.f64()?;
            Ok(LightValue::Num(x, (format & 0xff) as u8, format))
        }
        2 => {
            read_value_mod(r, version)?;
            let format = r.u32()?;
            let x = r.f64()?;
            let _var_name = r.string()?;
            let value_label = r.string()?;
            let show = r.u8()?;
            if show == 2 && !value_label.is_empty() {
                Ok(LightValue::Text(value_label))
            } else {
                Ok(LightValue::Num(x, (format & 0xff) as u8, format))
            }
        }
        3 => {
            let local = r.string()?;
            read_value_mod(r, version)?;
            let _id = r.string()?;
            let c = r.string()?;
            let _fixed = r.bool()?;
            let text = if local.is_empty() { c } else { local };
            Ok(LightValue::Text(text))
        }
        4 => {
            read_value_mod(r, version)?;
            let _format = r.u32()?;
            let _value_label = r.string()?;
            let _var_name = r.string()?;
            let _show = r.u8()?;
            Ok(LightValue::Text(r.string()?))
        }
        5 => {
            read_value_mod(r, version)?;
            let var_name = r.string()?;
            let var_label = r.string()?;
            let show = r.u8()?;
            let text = if show == 2 && !var_label.is_empty() {
                var_label
            } else if show == 3 && !var_label.is_empty() {
                format!("{var_name} {var_label}")
            } else {
                var_name
            };
            Ok(LightValue::Text(text))
        }
        6 => {
            let local = r.string()?;
            read_value_mod(r, version)?;
            let _id = r.string()?;
            let c = r.string()?;
            let text = if local.is_empty() { c } else { local };
            Ok(LightValue::Text(text))
        }
        other => {
            // Templated value: a ValueMod followed by a template string and
            // its arguments.  Rewind the tag byte first.
            r.pos -= 1;
            if other != 0x31 && other != 0x58 {
                return Err(r.err(format!("unsupported value encoding {other:#04x}")));
            }
            read_value_mod(r, version)?;
            let template = r.string()?;
            let n_args = r.count(4)?;
            let mut args = Vec::with_capacity(n_args.min(64));
            for _ in 0..n_args {
                let n_values = r.u32()? as usize;
                if n_values == 0 {
                    let _zero = r.u32()?;
                    args.push(vec![read_value(r, version)?]);
                } else {
                    if n_values > r.remaining() / 5 + 1 {
                        return Err(r.err("template argument exceeds member size"));
                    }
                    let _zero = r.u32()?;
                    let mut values = Vec::with_capacity(n_values.min(1024));
                    for _ in 0..n_values {
                        values.push(read_value(r, version)?);
                    }
                    args.push(values);
                }
            }
            Ok(LightValue::Template(template, args))
        }
    }
}

fn read_optional_value(r: &mut Reader, version: u32) -> Result<Option<LightValue>> {
    match r.u8()? {
        0x31 => Ok(Some(read_value(r, version)?)),
        0x58 => Ok(None),
        other => Err(r.err(format!("malformed optional value tag {other:#04x}"))),
    }
}

#[derive(Clone, Debug)]
struct Category {
    name: String,
    leaf_index: Option<usize>,
    children: Vec<Category>,
}

fn read_category(
    r: &mut Reader,
    version: u32,
    depth: usize,
    budget: &mut usize,
) -> Result<Category> {
    if depth > 64 {
        return Err(r.err("category tree is too deep"));
    }
    if *budget == 0 {
        return Err(r.err("too many categories"));
    }
    *budget -= 1;
    let name = read_value(r, version)?.text();
    let b0 = r.u8()?;
    let b1 = r.u8()?;
    let b2 = r.u8()?;
    if b2 == 1 {
        if b1 != 0 {
            return Err(r.err("malformed category group"));
        }
        let _x23 = r.u32()?;
        let marker = r.u32()?;
        if marker != 0xffff_ffff {
            return Err(r.err("malformed category group marker"));
        }
        let n_subs = r.count(4)?;
        let mut children = Vec::with_capacity(n_subs.min(4096));
        for _ in 0..n_subs {
            children.push(read_category(r, version, depth + 1, budget)?);
        }
        Ok(Category {
            name,
            leaf_index: None,
            children,
        })
    } else {
        if b0 != 0 || b1 != 0 || b2 != 0 {
            return Err(r.err("malformed category"));
        }
        let leaf_type = r.u32()?;
        if leaf_type != 2 {
            return Err(r.err("unexpected category leaf type"));
        }
        let leaf_index = r.u32()? as usize;
        let _zero = r.u32()?;
        Ok(Category {
            name,
            leaf_index: Some(leaf_index),
            children: Vec::new(),
        })
    }
}

struct Dimension {
    leaves: Vec<(usize, String)>,
}

impl Dimension {
    fn n_leaves(&self) -> usize {
        self.leaves
            .iter()
            .map(|(idx, _)| idx + 1)
            .max()
            .unwrap_or(0)
    }

    fn leaf_name(&self, index: usize) -> String {
        self.leaves
            .iter()
            .find(|(idx, _)| *idx == index)
            .map(|(_, name)| name.clone())
            .unwrap_or_default()
    }
}

fn collect_leaves(category: &Category, prefix: &mut Vec<String>, out: &mut Vec<(usize, String)>) {
    if let Some(index) = category.leaf_index {
        let mut parts = prefix.clone();
        if !category.name.is_empty() {
            parts.push(category.name.clone());
        }
        out.push((index, parts.join(" ")));
        return;
    }
    if !category.name.is_empty() {
        prefix.push(category.name.clone());
    }
    for child in &category.children {
        collect_leaves(child, prefix, out);
    }
    if !category.name.is_empty() {
        prefix.pop();
    }
}

fn read_dimension(
    r: &mut Reader,
    version: u32,
    index: usize,
    budget: &mut usize,
) -> Result<Dimension> {
    let _name = read_value(r, version)?.text();
    let _x1 = r.u8()?;
    let _x2 = r.u8()?;
    let _x3 = r.u32()?;
    let _hide_dim_label = r.bool()?;
    let _hide_all_labels = r.bool()?;
    let marker = r.u8()?;
    if marker != 1 {
        return Err(r.err("malformed dimension properties"));
    }
    let _dim_index = r.u32()?;
    let n_cats = r.count(5)?;
    let mut leaves = Vec::new();
    for _ in 0..n_cats {
        let cat = read_category(r, version, 0, budget)?;
        let mut prefix = Vec::new();
        collect_leaves(&cat, &mut prefix, &mut leaves);
    }
    leaves.sort_by_key(|(idx, _)| *idx);
    let dim = Dimension { leaves };
    if dim.n_leaves() > 1_000_000 {
        return Err(r.err(format!("dimension {index} has too many categories")));
    }
    Ok(dim)
}

/// Decodes a light detail member.
pub fn decode(data: &[u8]) -> Result<DecodedTable> {
    let mut r = Reader::new(data);
    if r.bytes(2)? != [0x01, 0x00] {
        return Err(r.err("not a light table member"));
    }
    let version = r.u32()?;
    if version != 1 && version != 3 {
        return Err(r.err(format!("unknown light member version {version}")));
    }
    let _x0 = r.bool()?;
    let _x1 = r.bool()?;
    let _rotate_inner = r.bool()?;
    let _rotate_outer = r.bool()?;
    let _x2 = r.bool()?;
    let _x3 = r.u32()?;
    for _ in 0..4 {
        let _width = r.u32()?;
    }
    let table_id = r.u64()?;

    let title = read_value(&mut r, version)?.text();
    if r.peek() == Some(1) {
        r.skip(1)?;
    }
    let _subtype = read_value(&mut r, version)?.text();
    if r.peek() == Some(1) {
        r.skip(1)?;
    }
    if r.u8()? != 0x31 {
        return Err(r.err("missing user title"));
    }
    let _user_title = read_value(&mut r, version)?.text();
    if r.peek() == Some(1) {
        r.skip(1)?;
    }
    let _corner = read_optional_value(&mut r, version)?;
    let _caption = read_optional_value(&mut r, version)?;

    let n_footnotes = r.count(6)?;
    let mut footnotes = Vec::with_capacity(n_footnotes.min(4096));
    for _ in 0..n_footnotes {
        let text = read_value(&mut r, version)?.text();
        let _marker = read_optional_value(&mut r, version)?;
        let _show = r.i32()?;
        footnotes.push(text);
    }

    // Areas.
    if r.peek() == Some(0) {
        r.skip(1)?;
    }
    for _ in 0..8 {
        let _index = r.u8()?;
        if r.u8()? != 0x31 {
            return Err(r.err("malformed area"));
        }
        let _typeface = r.string()?;
        let _size = r.f32()?;
        let _style = r.u32()?;
        let _underline = r.bool()?;
        let _halign = r.u32()?;
        let _valign = r.u32()?;
        let _fg = r.string()?;
        let _bg = r.string()?;
        let _alternate = r.bool()?;
        let _alt_fg = r.string()?;
        let _alt_bg = r.string()?;
        if version == 3 {
            for _ in 0..4 {
                let _margin = r.u32()?;
            }
        }
    }

    // Borders.
    let borders_len = r.count(1)?;
    let borders_end = r.pos + borders_len;
    if borders_end > data.len() {
        return Err(r.err("borders section exceeds member size"));
    }
    let endian = r.be32()?;
    if endian != 1 {
        return Err(r.err("unexpected byte order in borders"));
    }
    let n_borders = r.be32()? as usize;
    if n_borders > 1024 {
        return Err(r.err("too many borders"));
    }
    for _ in 0..n_borders {
        let _type = r.be32()?;
        let _stroke = r.be32()?;
        let _color = r.be32()?;
    }
    let _grid = r.bool()?;
    r.pos = borders_end;

    // Print settings.
    let ps_len = r.count(1)?;
    let ps_end = r.pos + ps_len;
    if ps_end > data.len() {
        return Err(r.err("print settings section exceeds member size"));
    }
    let endian = r.be32()?;
    if endian != 1 {
        return Err(r.err("unexpected byte order in print settings"));
    }
    r.pos = ps_end;

    // Table settings.
    let ts_len = r.count(1)?;
    let ts_end = r.pos + ts_len;
    if ts_end > data.len() {
        return Err(r.err("table settings section exceeds member size"));
    }
    while r.pos < ts_end {
        if r.peek() == Some(0) {
            r.pos = ts_end;
            break;
        }
        let endian = r.be32()?;
        if endian != 1 {
            return Err(r.err("unexpected byte order in table settings"));
        }
        let _x5 = r.be32()?;
        let _current_layer = r.be32()?;
        for _ in 0..4 {
            let _flag = r.bool()?;
        }
        let _x6 = r.u8()?;
        let keeps_len = r.be32()? as usize;
        if keeps_len > ts_end.saturating_sub(r.pos) {
            return Err(r.err("keeps section exceeds table settings"));
        }
        r.skip(keeps_len)?;
        let _notes = r.bestring()?;
        let _look = r.bestring()?;
    }
    r.pos = ts_end;

    // Formats: widths, locale, Y0, custom currencies, then a versioned block
    // we do not need.  Parse just enough to reach the dimensions.
    let n_widths = r.count(4)?;
    r.skip(n_widths * 4)?;
    let _locale = r.string()?;
    let _current_layer = r.u32()?;
    let _x7 = r.bool()?;
    let _x8 = r.bool()?;
    let _x9 = r.bool()?;
    let _epoch = r.u32()?;
    let _decimal = r.u8()?;
    let _grouping = r.u8()?;
    let n_ccs = r.count(4)?;
    for _ in 0..n_ccs {
        r.string()?;
    }
    let formats_len = r.u32()? as usize;
    if formats_len > r.remaining() {
        return Err(r.err("formats section exceeds member size"));
    }
    r.skip(formats_len)?;

    // Dimensions.
    let n_dims = r.count(1)?;
    if n_dims > 256 {
        return Err(r.err("too many dimensions"));
    }
    let mut dims = Vec::with_capacity(n_dims);
    let mut category_budget = 1_000_000usize;
    for i in 0..n_dims {
        dims.push(read_dimension(&mut r, version, i, &mut category_budget)?);
    }

    // Axes.
    let n_layers = r.count(4)?;
    let n_rows_dims = r.count(4)?;
    let n_col_dims = r.count(4)?;
    if n_layers + n_rows_dims + n_col_dims != n_dims {
        return Err(r.err("axes do not cover every dimension"));
    }
    let mut axes = Vec::with_capacity(n_dims);
    for _ in 0..n_dims {
        let dim = r.u32()? as usize;
        if dim >= n_dims {
            return Err(r.err("axis refers to a missing dimension"));
        }
        axes.push(dim);
    }

    // Sanity cap: a hostile table must not make us allocate gigabytes.
    let n_leaves: Vec<usize> = dims.iter().map(Dimension::n_leaves).collect();
    let mut row_count = 1usize;
    for &d in &axes[n_layers..n_layers + n_rows_dims] {
        row_count = row_count.saturating_mul(n_leaves[d]).min(1_000_001);
    }
    let mut col_count = 1usize;
    for &d in &axes[n_layers + n_rows_dims..] {
        col_count = col_count.saturating_mul(n_leaves[d]).min(1_000_001);
    }
    if row_count > 1_000_000
        || col_count > 1_000_000
        || row_count.saturating_mul(col_count) > 20_000_000
    {
        return Err(r.err("table is too large"));
    }

    // Cells.
    let n_cells = r.count(9)?;
    let mut grid = vec![vec![Cell::Empty; col_count]; row_count];
    for _ in 0..n_cells {
        let index = r.u64()?;
        if version == 1 {
            let _pad = r.u8()?;
        }
        let value = read_value(&mut r, version)?;
        if n_dims == 0 {
            grid[0][0] = value_to_cell(value);
            continue;
        }
        let mut rem = index;
        let mut coords = vec![0usize; n_dims];
        let mut ok = true;
        for i in (0..n_dims).rev() {
            let n = n_leaves[i];
            if n == 0 {
                ok = false;
                break;
            }
            coords[i] = (rem % n as u64) as usize;
            rem /= n as u64;
        }
        if !ok || rem != 0 {
            continue; // Out-of-range cell: ignore rather than reject the table.
        }
        if axes[..n_layers].iter().any(|&d| coords[d] != 0) {
            continue; // Only layer 0 is representable in the IR.
        }
        let mut row = 0usize;
        for &d in axes[n_layers..n_layers + n_rows_dims].iter().rev() {
            row = row * n_leaves[d] + coords[d];
        }
        let mut col = 0usize;
        for &d in axes[n_layers + n_rows_dims..].iter().rev() {
            col = col * n_leaves[d] + coords[d];
        }
        if row >= row_count || col >= col_count {
            continue;
        }
        grid[row][col] = value_to_cell(value);
    }

    // Column titles: one per column coordinate, outer dimensions first.
    let col_dims = &axes[n_layers + n_rows_dims..];
    let mut column_titles = Vec::with_capacity(col_count);
    if col_dims.is_empty() {
        column_titles.push(String::new());
    } else {
        for col in 0..col_count {
            let mut rem = col;
            let mut coords = vec![0usize; col_dims.len()];
            for i in (0..col_dims.len()).rev() {
                let n = n_leaves[col_dims[i]].max(1);
                coords[i] = rem % n;
                rem /= n;
            }
            let mut parts = Vec::new();
            for (i, &d) in col_dims.iter().enumerate() {
                let name = dims[d].leaf_name(coords[i]);
                if !name.is_empty() {
                    parts.push(name);
                }
            }
            column_titles.push(parts.join(" / "));
        }
    }

    let row_dims = &axes[n_layers..n_layers + n_rows_dims];
    let row_labels: Vec<String> = if row_dims.is_empty() {
        Vec::new()
    } else {
        (0..row_count)
            .map(|row| {
                let mut rem = row;
                let mut coords = vec![0usize; row_dims.len()];
                for i in (0..row_dims.len()).rev() {
                    let n = n_leaves[row_dims[i]].max(1);
                    coords[i] = rem % n;
                    rem /= n;
                }
                let mut parts = Vec::new();
                for (i, &d) in row_dims.iter().enumerate() {
                    let name = dims[d].leaf_name(coords[i]);
                    if !name.is_empty() {
                        parts.push(name);
                    }
                }
                parts.join(" ")
            })
            .collect()
    };
    let have_labels = row_labels.iter().any(|s| !s.is_empty());

    let mut table = Table::new(title, column_titles);
    if have_labels {
        table.column_titles.insert(0, String::new());
    }
    for (row, data) in grid.iter().enumerate() {
        let mut cells = Vec::with_capacity(col_count + usize::from(have_labels));
        if have_labels {
            cells.push(Cell::Text(row_labels.get(row).cloned().unwrap_or_default()));
        }
        cells.extend(data.iter().cloned());
        table.push_row(cells);
    }
    table.footnotes = footnotes;

    Ok(DecodedTable { table, table_id })
}

/// Date and time formats are printed as text, because the IR's numeric cell
/// carries only decimals, not a calendar format.
///
/// SPSS stores calendar values as seconds since 1582-10-14 in the proleptic
/// Gregorian calendar; the Unix epoch is 141428 days later.
fn format_date_value(x: f64, format: u32) -> Option<String> {
    let kind = ((format >> 16) & 0xff) as u8;
    if !matches!(kind, 20..=30 | 38 | 39 | 41) {
        return None;
    }
    const SPSS_UNIX_OFFSET: i64 = 141_428 * 86_400;
    let seconds = (x - SPSS_UNIX_OFFSET as f64).floor() as i64;
    let days = seconds.div_euclid(86_400);
    let rem = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let month_name = MONTHS[(month - 1) as usize];
    let weekday = WEEKDAYS[(days + 4).rem_euclid(7) as usize];
    Some(match kind {
        20 => format!("{day:02}-{month_name}-{year:04}"),
        21 => {
            let total = (x.max(0.0)).floor() as i64;
            format!(
                "{:02}:{:02}:{:02}",
                total / 3600,
                (total % 3600) / 60,
                total % 60
            )
        }
        22 => format!("{day:02}-{month_name}-{year:04} {hour:02}:{minute:02}:{second:02}"),
        23 => format!("{month:02}/{day:02}/{year:04}"),
        24 => format!("{year:04}{:03}", day_of_year(year, month, day)),
        25 => {
            // DTIME stores days in the integer part and time in the fraction.
            let total = (x * 86_400.0) as i64;
            let days = total.div_euclid(86_400);
            let rem = total.rem_euclid(86_400);
            format!(
                "{days} {:02}:{:02}:{:02}",
                rem / 3600,
                (rem % 3600) / 60,
                rem % 60
            )
        }
        26 => weekday.to_string(),
        27 => month_name.to_string(),
        28 => format!("{month_name} {year:04}"),
        29 => format!("Q{} {year:04}", (month - 1) / 3 + 1),
        30 => format!("W{:02} {year:04}", day_of_year(year, month, day) / 7 + 1),
        38 => format!("{day:02}.{month:02}.{year:04}"),
        39 => format!("{year:04}/{month:02}/{day:02}"),
        41 => format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"),
        _ => return None,
    })
}

const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];
const WEEKDAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

fn day_of_year(year: i64, month: u32, day: u32) -> i64 {
    let mut total = 0i64;
    for m in 1..month {
        total += days_in_month(year, m);
    }
    total + day as i64
}

fn days_in_month(year: i64, month: u32) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

fn value_to_cell(value: LightValue) -> Cell {
    match value {
        LightValue::Num(x, d, format) => {
            if !x.is_finite() || x == f64::MIN {
                Cell::Text(".".into())
            } else if let Some(text) = format_date_value(x, format) {
                Cell::Text(text)
            } else {
                Cell::Num(x, d)
            }
        }
        LightValue::Text(s) => {
            if s.is_empty() {
                Cell::Empty
            } else {
                Cell::Text(s)
            }
        }
        LightValue::Template(template, args) => {
            let text = render_template(&template, &args);
            if text.is_empty() {
                Cell::Empty
            } else {
                Cell::Text(text)
            }
        }
    }
}

fn template_value_text(value: &LightValue) -> String {
    value.text()
}

fn render_template(template: &str, args: &[Vec<LightValue>]) -> String {
    let mut out = String::new();
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                let next = chars[i + 1];
                if next == 'n' {
                    out.push('\n');
                } else {
                    out.push(next);
                }
                i += 2;
            }
            '^' => {
                let (index, next) = read_arg_index(&chars, i + 1);
                if let Some(value) = index
                    .checked_sub(1)
                    .and_then(|n| args.get(n))
                    .and_then(|values| values.first())
                {
                    out.push_str(&template_value_text(value));
                }
                i = next;
            }
            '[' => {
                let (inner, after) = match find_bracket(&chars, i) {
                    Some(v) => v,
                    None => {
                        out.push('[');
                        i += 1;
                        continue;
                    }
                };
                let (index, next) = read_arg_index(&chars, after);
                if let Some(values) = index.checked_sub(1).and_then(|n| args.get(n)) {
                    out.push_str(&expand_bracket(&inner, values));
                }
                i = next;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn read_arg_index(chars: &[char], mut i: usize) -> (usize, usize) {
    let start = i;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }
    if start == i {
        return (0, i);
    }
    let digits: String = chars[start..i].iter().collect();
    (digits.parse().unwrap_or(0), i)
}

fn find_bracket(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut i = start + 1;
    let mut inner = String::new();
    while i < chars.len() {
        if chars[i] == ']' {
            return Some((inner, i + 1));
        }
        inner.push(chars[i]);
        i += 1;
    }
    None
}

fn expand_bracket(inner: &str, values: &[LightValue]) -> String {
    if inner.is_empty() {
        return String::new();
    }
    let (first, later) = if let Some(rest) = inner.strip_prefix(':') {
        let a = rest.strip_suffix(':').unwrap_or(rest);
        (a, a)
    } else if let Some((a, b)) = inner.split_once(':') {
        let b = b.strip_suffix(':').unwrap_or(b);
        (a, b)
    } else {
        (inner, inner)
    };
    let mut out = String::new();
    for (n, value) in values.iter().enumerate() {
        let fmt = if n == 0 { first } else { later };
        out.push_str(&expand_format(fmt, value));
    }
    out
}

fn expand_format(fmt: &str, value: &LightValue) -> String {
    let mut out = String::new();
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '%' | '^' => {
                let (index, next) = read_arg_index(&chars, i + 1);
                if index == 1 {
                    out.push_str(&template_value_text(value));
                }
                i = next;
            }
            '\\' if i + 1 < chars.len() => {
                out.push(chars[i + 1]);
                i += 2;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Table {
        let mut t = Table::new(
            "Descriptive Statistics",
            vec![String::new(), "N".into(), "Mean".into()],
        );
        t.push_row(vec![
            Cell::Text("score".into()),
            Cell::Num(12.0, 0),
            Cell::Num(3.5, 2),
        ]);
        t.push_row(vec![
            Cell::Text("Valid N (listwise)".into()),
            Cell::Num(12.0, 0),
        ]);
        t.push_row(vec![Cell::Empty, Cell::Empty, Cell::Text("x".into())]);
        t.with_footnote("a. score is measured in points.")
    }

    #[test]
    fn light_round_trip() {
        let table = sample();
        let bytes = encode(&table, 7).unwrap();
        let decoded = decode(&bytes).unwrap();
        assert_eq!(decoded.table_id, 7);
        assert_eq!(decoded.table.title, table.title);
        assert_eq!(decoded.table.footnotes, table.footnotes);
        assert_eq!(decoded.table.column_titles, table.column_titles);
        // Rows are rectangular in a pivot table: the short row gains a
        // trailing empty cell.
        assert_eq!(decoded.table.rows[0], table.rows[0]);
        assert_eq!(decoded.table.rows[1][..2], table.rows[1][..]);
        assert_eq!(decoded.table.rows[1][2], Cell::Empty);
        assert_eq!(decoded.table.rows[2], table.rows[2]);
    }

    #[test]
    fn nan_becomes_system_missing_and_empty_tables_round_trip() {
        let mut t = Table::new("t", vec!["x".into()]);
        t.push_row(vec![Cell::Num(f64::NAN, 2)]);
        let decoded = decode(&encode(&t, 1).unwrap()).unwrap();
        assert_eq!(decoded.table.rows[0][0], Cell::Text(".".into()));

        let empty = Table::new("Empty", vec!["a".into(), "b".into()]);
        let decoded = decode(&encode(&empty, 2).unwrap()).unwrap();
        assert_eq!(decoded.table.title, "Empty");
        assert_eq!(decoded.table.column_titles, vec!["a", "b"]);
        assert!(decoded.table.rows.is_empty());
    }

    #[test]
    fn rejects_truncated_and_garbage() {
        let bytes = encode(&sample(), 1).unwrap();
        for cut in [
            0usize,
            1,
            2,
            5,
            20,
            40,
            100,
            bytes.len() / 2,
            bytes.len() - 2,
        ] {
            assert!(decode(&bytes[..cut.min(bytes.len())]).is_err(), "cut {cut}");
        }
        let mut bad = bytes.clone();
        bad[0] = 0;
        assert!(decode(&bad).is_err());
        let mut bad = bytes.clone();
        bad[4..8].copy_from_slice(&9u32.to_le_bytes());
        assert!(decode(&bad).is_err());
    }

    #[test]
    fn date_formats_render_as_text() {
        // 2019-11-18 12:34:56 UTC in SPSS seconds (1582-10-14 epoch).
        let unix = 1_574_080_496i64;
        let x = (unix + 141_428 * 86_400) as f64;
        let datetime = (22u32 << 16) | (20u32 << 8);
        assert_eq!(
            format_date_value(x, datetime).as_deref(),
            Some("18-NOV-2019 12:34:56")
        );
        let date = (20u32 << 16) | (11u32 << 8);
        assert_eq!(format_date_value(x, date).as_deref(), Some("18-NOV-2019"));
        let wd = (26u32 << 16) | (9u32 << 8);
        assert_eq!(format_date_value(x, wd).as_deref(), Some("MON"));
        let numeric = (5u32 << 16) | (40u32 << 8) | 2;
        assert_eq!(format_date_value(x, numeric), None);
    }

    #[test]
    fn template_rendering() {
        let args = vec![vec![
            LightValue::Text("X".into()),
            LightValue::Text("Y".into()),
        ]];
        assert_eq!(render_template("^1", &args), "X");
        assert_eq!(render_template("[:^1:]1", &args), "XY");
        assert_eq!(render_template("[%1:, ^1:]1", &args), "X, Y");
        assert_eq!(render_template("a\\nb", &args), "a\nb");
    }
}
