//! Writer for SPSS system files (`$FL2` and `$FL3`).
//!
//! Emits the dictionary PSPP/ReadStat expect: variable records with long-name
//! and very-long-string tables, value labels (including long-string labels),
//! missing definitions, display parameters, documents and an encoding record,
//! followed by uncompressed or bytecode-compressed case data.

use std::collections::HashSet;
use std::io::Write;
use std::path::Path;

use encoding_rs::{Encoding, WINDOWS_1252};
use stubhead_core::{
    ColumnValues, Dataset, Error, Format, Measure, MissingRules, Result, Value, VarType, Variable,
};

use crate::{codepage_encoding, encode};

const COMPRESSION_BIAS: f64 = 100.0;
const ZBLOCK_SIZE: usize = 0x3ff000;

/// Compression mode for a written system file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    /// No compression (`$FL2`, header compression code 0).
    None,
    /// Bytecode compression (`$FL2`, header compression code 1).
    Bytecode,
    /// Bytecode inside zlib streams (`$FL3`, header compression code 2).
    Zlib,
}

/// Write a system file with the requested compression.
pub fn write_bytes(ds: &Dataset) -> Result<Vec<u8>> {
    write_bytes_with(ds, Compression::None)
}

/// Write a system file with the requested compression.
pub fn write_bytes_with(ds: &Dataset, compression: Compression) -> Result<Vec<u8>> {
    let widened;
    let ds = if fits_encoding(ds, dictionary_encoding(ds)) {
        ds
    } else {
        widened = as_utf8(ds);
        &widened
    };
    let layout = Layout::build(ds)?;
    let enc = dictionary_encoding(ds);
    let mut out = Vec::new();
    layout.write_header(&mut out, ds, compression, enc);
    layout.write_dictionary(&mut out, ds, enc);
    validate_columns(ds, &layout)?;
    match compression {
        Compression::None => layout.write_uncompressed(&mut out, ds, enc),
        Compression::Bytecode => {
            let stream = layout.bytecode(ds, enc);
            out.extend_from_slice(&stream);
        }
        Compression::Zlib => {
            let stream = layout.bytecode(ds, enc);
            write_zlib_section(&mut out, &stream);
        }
    }
    Ok(out)
}

/// Write a system file, choosing the container from the file extension:
/// `.zsav` uses `$FL3` zlib compression, everything else is uncompressed
/// `$FL2`.
pub fn write_path(path: impl AsRef<Path>, ds: &Dataset) -> Result<()> {
    let path = path.as_ref();
    let compression = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("zsav") => Compression::Zlib,
        Some("por") => return crate::write_por_path(path, ds),
        _ => Compression::None,
    };
    let bytes = write_bytes_with(ds, compression)?;
    std::fs::write(path, bytes).map_err(|source| Error::Io {
        context: path.display().to_string(),
        source,
    })
}

fn dictionary_encoding(ds: &Dataset) -> &'static Encoding {
    if ds.dict.encoding.is_empty() {
        return WINDOWS_1252;
    }
    Encoding::for_label(ds.dict.encoding.as_bytes()).unwrap_or(WINDOWS_1252)
}

/// Whether the encoding can hold every string in the dataset. One that can't
/// would write `&#26085;` in place of the character.
fn fits_encoding(ds: &Dataset, enc: &'static Encoding) -> bool {
    let ok = |s: &str| s.is_ascii() || !enc.encode(s).2;
    let dict = &ds.dict;
    if enc == encoding_rs::UTF_8 {
        return true;
    }
    ok(&dict.file_label)
        && dict.documents.iter().all(|s| ok(s))
        && dict.mrsets.iter().all(|m| ok(&m.name) && ok(&m.label))
        && dict.vars.iter().all(|v| {
            ok(&v.name)
                && ok(&v.label)
                && v.value_labels.iter().all(|set| {
                    set.labels.iter().all(|(value, label)| {
                        ok(label) && !matches!(value, Value::Str(s) if !ok(s))
                    })
                })
        })
        && ds.columns.iter().all(|c| match &c.values {
            ColumnValues::Str(values) => values.iter().flatten().all(|s| ok(s)),
            ColumnValues::Num(_) => true,
        })
}

/// The same data as UTF-8, with strings wide enough to lose nothing.
fn as_utf8(ds: &Dataset) -> Dataset {
    let mut ds = ds.clone();
    ds.dict.encoding = "UTF-8".to_string();
    for (var, column) in ds.dict.vars.iter_mut().zip(&ds.columns) {
        if let (VarType::String(width), ColumnValues::Str(values)) =
            (&mut var.var_type, &column.values)
        {
            let longest = values.iter().flatten().map(|s| s.trim_end().len()).max();
            let wanted = (longest.unwrap_or(0) as u32).min(32_767);
            if wanted > *width {
                *width = wanted;
                if var.print_format.kind == stubhead_core::FormatKind::A {
                    var.print_format.width = wanted.min(255) as u8;
                    var.write_format = var.print_format;
                }
            }
        }
    }
    ds
}

fn codepage_for(enc: &'static Encoding) -> i32 {
    let name = enc.name();
    if name.eq_ignore_ascii_case("utf-8") {
        return 65001;
    }
    if let Some(rest) = name.strip_prefix("windows-")
        && let Ok(code) = rest.parse::<i32>()
    {
        if (1250..=1258).contains(&code) || code == 874 {
            return code;
        }
        if codepage_encoding(code).is_some() {
            return code;
        }
    }
    if let Some(rest) = name.strip_prefix("iso-8859-")
        && let Ok(code) = rest.parse::<i32>()
    {
        return 28590 + code;
    }
    match name {
        "shift_jis" => 932,
        "gbk" => 936,
        "euc-kr" => 949,
        "big5" => 950,
        "us-ascii" => 20127,
        _ => 2,
    }
}

fn encode_fit(s: &str, enc: &'static Encoding, max: usize) -> Vec<u8> {
    let full = encode(s, enc);
    if full.len() <= max {
        return full;
    }
    let mut text = s;
    loop {
        let bytes = encode(text, enc);
        if bytes.len() <= max {
            return bytes;
        }
        if text.is_empty() {
            return Vec::new();
        }
        text = &text[..text.len() - text.chars().next_back().map(char::len_utf8).unwrap_or(1)];
    }
}

fn push_padded(out: &mut Vec<u8>, bytes: &[u8], width: usize, pad: u8) {
    let n = bytes.len().min(width);
    out.extend_from_slice(&bytes[..n]);
    out.extend(std::iter::repeat_n(pad, width - n));
}

fn push_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_f64(out: &mut Vec<u8>, value: f64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn record_header(out: &mut Vec<u8>, subtype: i32, size: i32, count: usize) {
    push_i32(out, 7);
    push_i32(out, subtype);
    push_i32(out, size);
    push_i32(out, count.min(i32::MAX as usize) as i32);
}

#[derive(Clone)]
struct SegmentLayout {
    width: usize,
    elements: usize,
    short_name: String,
}

struct VarLayout {
    index: usize,
    numeric: bool,
    width: usize,
    short_name: String,
    long_name: String,
    segments: Vec<SegmentLayout>,
}

struct Layout {
    vars: Vec<VarLayout>,
    total_octs: usize,
}

impl Layout {
    fn build(ds: &Dataset) -> Result<Self> {
        let short_names = short_names(ds);
        let mut used: HashSet<String> = short_names.iter().cloned().collect();
        let mut vars = Vec::with_capacity(ds.dict.vars.len());
        let mut total_octs = 0usize;
        for (index, var) in ds.dict.vars.iter().enumerate() {
            let numeric = var.var_type.is_numeric();
            let width = match var.var_type {
                VarType::Numeric => 0,
                VarType::String(w) => w as usize,
            };
            if width > 32767 {
                return Err(Error::semantic(format!(
                    "variable {} is wider than 32767 bytes",
                    var.name
                )));
            }
            if !numeric && width == 0 {
                return Err(Error::semantic(format!(
                    "string variable {} has zero width",
                    var.name
                )));
            }
            let short_name = short_names[index].clone();
            let long_name = if var.name.is_empty() {
                short_name.clone()
            } else {
                var.name.clone()
            };
            let mut segments = Vec::new();
            if numeric {
                segments.push(SegmentLayout {
                    width: 8,
                    elements: 1,
                    short_name: short_name.clone(),
                });
            } else {
                let n_segments = if width > 255 { width.div_ceil(252) } else { 1 };
                for seg in 0..n_segments {
                    let seg_width = if n_segments == 1 {
                        width
                    } else if seg < n_segments - 1 {
                        255
                    } else {
                        width - seg * 252
                    };
                    let seg_short = if seg == 0 {
                        short_name.clone()
                    } else {
                        unique_segment_name(&short_name, seg, &mut used)
                    };
                    segments.push(SegmentLayout {
                        width: seg_width,
                        elements: seg_width.div_ceil(8),
                        short_name: seg_short,
                    });
                }
            }
            total_octs += segments.iter().map(|s| s.elements).sum::<usize>();
            vars.push(VarLayout {
                index,
                numeric,
                width,
                short_name,
                long_name,
                segments,
            });
        }
        Ok(Layout { vars, total_octs })
    }

    fn weight_oct_index(&self, ds: &Dataset) -> Option<usize> {
        let weight = ds.dict.weight?;
        let mut oct = 0usize;
        for layout in &self.vars {
            if layout.index == weight {
                return Some(oct);
            }
            oct += layout.segments.iter().map(|s| s.elements).sum::<usize>();
        }
        None
    }

    fn write_header(
        &self,
        out: &mut Vec<u8>,
        ds: &Dataset,
        comp: Compression,
        enc: &'static Encoding,
    ) {
        let zlib = comp == Compression::Zlib;
        out.extend_from_slice(if zlib { b"$FL3" } else { b"$FL2" });
        let product = format!(
            "@(#) SPSS DATA FILE stubhead {} - {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS
        );
        let product = encode_fit(&product, WINDOWS_1252, 60);
        push_padded(out, &product, 60, b' ');
        push_i32(out, 2);
        push_i32(out, self.total_octs.min(i32::MAX as usize) as i32);
        push_i32(
            out,
            match comp {
                Compression::None => 0,
                Compression::Bytecode => 1,
                Compression::Zlib => 2,
            },
        );
        push_i32(
            out,
            self.weight_oct_index(ds)
                .map(|i| (i + 1).min(i32::MAX as usize) as i32)
                .unwrap_or(0),
        );
        push_i32(out, ds.dict.n_cases.min(i32::MAX as usize) as i32);
        push_f64(out, COMPRESSION_BIAS);
        let date = encode_fit("01 Jan 00", WINDOWS_1252, 9);
        push_padded(out, &date, 9, b' ');
        let time = encode_fit("00:00:00", WINDOWS_1252, 8);
        push_padded(out, &time, 8, b' ');
        let label = encode_fit(&ds.dict.file_label, enc, 64);
        push_padded(out, &label, 64, b' ');
        out.extend_from_slice(&[0, 0, 0]);
    }

    fn write_dictionary(&self, out: &mut Vec<u8>, ds: &Dataset, enc: &'static Encoding) {
        for layout in &self.vars {
            let var = &ds.dict.vars[layout.index];
            self.write_variable(out, var, layout, enc);
        }
        self.write_value_labels(out, ds, enc);
        if !ds.dict.documents.is_empty() {
            push_i32(out, 6);
            push_i32(out, ds.dict.documents.len().min(i32::MAX as usize) as i32);
            for line in &ds.dict.documents {
                let bytes = encode_fit(line, enc, 80);
                push_padded(out, &bytes, 80, b' ');
            }
        }
        // Machine integer info.
        record_header(out, 3, 4, 8);
        for value in [21, 0, 0, -1, 1, 1, 2, codepage_for(enc)] {
            push_i32(out, value);
        }
        // Machine floating point info: SYSMIS, HIGHEST, LOWEST.
        record_header(out, 4, 8, 3);
        push_f64(out, -f64::MAX);
        push_f64(out, f64::MAX);
        push_f64(out, f64::from_bits(0xFFEFFFFFFFFFFFFE));
        // Display parameters, one triple per physical segment. When the
        // source file carried no display record (measure and alignment both
        // unknown), omit the record so the "unspecified" state survives;
        // the format itself has no Unknown alignment value.
        let omit_display = ds.dict.vars.iter().all(|v| {
            v.alignment == stubhead_core::Alignment::Unknown && v.measure == Measure::Unknown
        });
        let n_segments: usize = self.vars.iter().map(|v| v.segments.len()).sum();
        if !omit_display {
            record_header(out, 11, 4, n_segments * 3);
        }
        for layout in &self.vars {
            if omit_display {
                break;
            }
            let var = &ds.dict.vars[layout.index];
            let measure = match var.measure {
                Measure::Nominal => 1,
                Measure::Ordinal => 2,
                Measure::Scale => 3,
                Measure::Unknown => 0,
            };
            let alignment = match var.alignment {
                stubhead_core::Alignment::Left => 0,
                stubhead_core::Alignment::Right => 1,
                stubhead_core::Alignment::Center => 2,
                stubhead_core::Alignment::Unknown => 0,
            };
            for (seg, _segment) in layout.segments.iter().enumerate() {
                let width = if seg == 0 {
                    var.display_width.max(1) as i32
                } else {
                    8
                };
                push_i32(out, measure);
                push_i32(out, width);
                push_i32(out, alignment);
            }
        }
        // Long variable names.
        let mut names = Vec::new();
        for layout in &self.vars {
            if !names.is_empty() {
                names.push(b'\t');
            }
            names.extend_from_slice(layout.short_name.as_bytes());
            names.push(b'=');
            names.extend_from_slice(&encode_fit(&layout.long_name, enc, 64));
        }
        if !names.is_empty() {
            record_header(out, 13, 1, names.len());
            out.extend_from_slice(&names);
        }
        // Very long strings.
        let mut vls = Vec::new();
        for layout in &self.vars {
            if !layout.numeric && layout.width > 255 {
                vls.extend_from_slice(layout.short_name.as_bytes());
                vls.push(b'=');
                vls.extend_from_slice(format!("{:05}", layout.width).as_bytes());
                vls.extend_from_slice(&[0, b'\t']);
            }
        }
        if !vls.is_empty() {
            record_header(out, 14, 1, vls.len());
            out.extend_from_slice(&vls);
        }
        // Long string value labels.
        let mut labels = Vec::new();
        for layout in &self.vars {
            let var = &ds.dict.vars[layout.index];
            if layout.numeric || layout.width <= 8 {
                continue;
            }
            let Some(set) = &var.value_labels else {
                continue;
            };
            if set.labels.is_empty() {
                continue;
            }
            write_long_labels_entry(&mut labels, &layout.long_name, layout.width, set, enc);
        }
        if !labels.is_empty() {
            record_header(out, 21, 1, labels.len());
            out.extend_from_slice(&labels);
        }
        // Long string missing values.
        let mut missing = Vec::new();
        for layout in &self.vars {
            let var = &ds.dict.vars[layout.index];
            if layout.numeric || layout.width <= 8 {
                continue;
            }
            let MissingRules::Strings(values) = &var.missing else {
                continue;
            };
            if values.is_empty() {
                continue;
            }
            let name = encode_fit(&layout.long_name, enc, 64);
            missing.extend_from_slice(&(name.len() as i32).to_le_bytes());
            missing.extend_from_slice(&name);
            missing.push(values.len().min(3) as u8);
            missing.extend_from_slice(&8i32.to_le_bytes());
            for value in values.iter().take(3) {
                let bytes = encode_fit(value, enc, 8);
                push_padded(&mut missing, &bytes, 8, b' ');
            }
        }
        if !missing.is_empty() {
            record_header(out, 22, 1, missing.len());
            out.extend_from_slice(&missing);
        }
        // Character encoding record.
        let name = enc.name().to_uppercase();
        let bytes = name.as_bytes().to_vec();
        record_header(out, 20, 1, bytes.len());
        out.extend_from_slice(&bytes);
        // End of dictionary.
        push_i32(out, 999);
        push_i32(out, 0);
    }

    fn write_variable(
        &self,
        out: &mut Vec<u8>,
        var: &Variable,
        layout: &VarLayout,
        enc: &'static Encoding,
    ) {
        let label = if var.label.is_empty() {
            Vec::new()
        } else {
            encode_fit(&var.label, enc, 1 << 20)
        };
        let (n_missing, missing_values) = missing_for_record(var, layout, enc);
        for (seg, segment) in layout.segments.iter().enumerate() {
            push_i32(out, 2);
            let var_type = if layout.numeric {
                0
            } else {
                segment.width as i32
            };
            push_i32(out, var_type);
            push_i32(out, i32::from(seg == 0 && !label.is_empty()));
            push_i32(out, if seg == 0 { n_missing } else { 0 });
            let (print, write) = if seg == 0 {
                (format_word(var.print_format), format_word(var.write_format))
            } else {
                let fmt = Format::a(segment.width.min(255) as u8);
                (format_word(fmt), format_word(fmt))
            };
            push_u32(out, print);
            push_u32(out, write);
            let name = encode_fit(&segment.short_name, WINDOWS_1252, 8);
            push_padded(out, &name, 8, b' ');
            if seg == 0 && !label.is_empty() {
                push_i32(out, label.len() as i32);
                out.extend_from_slice(&label);
                let padded = (label.len() + 3) & !3;
                out.extend(std::iter::repeat_n(0u8, padded - label.len()));
            }
            if seg == 0 {
                for raw in &missing_values {
                    out.extend_from_slice(raw);
                }
            }
            // Continuation records for the remaining 8-byte units.
            for _ in 1..segment.elements {
                push_i32(out, 2);
                push_i32(out, -1);
                push_i32(out, 0);
                push_i32(out, 0);
                push_i32(out, 0);
                push_i32(out, 0);
                out.extend_from_slice(&[0u8; 8]);
            }
        }
    }

    fn write_value_labels(&self, out: &mut Vec<u8>, ds: &Dataset, enc: &'static Encoding) {
        for layout in &self.vars {
            let var = &ds.dict.vars[layout.index];
            let Some(set) = &var.value_labels else {
                continue;
            };
            if set.labels.is_empty() || (!layout.numeric && layout.width > 8) {
                continue;
            }
            push_i32(out, 3);
            push_i32(out, set.labels.len().min(i32::MAX as usize) as i32);
            for (value, label) in &set.labels {
                let raw = match value {
                    Value::Num(n) => n.to_le_bytes(),
                    Value::Str(s) => {
                        let bytes = encode_fit(s, enc, 8);
                        let mut arr = [b' '; 8];
                        arr[..bytes.len()].copy_from_slice(&bytes);
                        arr
                    }
                };
                out.extend_from_slice(&raw);
                let bytes = encode_fit(label, enc, 255);
                out.push(bytes.len() as u8);
                out.extend_from_slice(&bytes);
                let total = (1 + bytes.len()).div_ceil(8) * 8;
                out.extend(std::iter::repeat_n(0u8, total - 1 - bytes.len()));
            }
            push_i32(out, 4);
            push_i32(out, 1);
            push_i32(out, self.oct_index(layout) as i32 + 1);
        }
    }

    fn oct_index(&self, target: &VarLayout) -> usize {
        let mut oct = 0usize;
        for layout in &self.vars {
            if layout.index == target.index {
                return oct;
            }
            oct += layout.segments.iter().map(|s| s.elements).sum::<usize>();
        }
        oct
    }

    fn write_uncompressed(&self, out: &mut Vec<u8>, ds: &Dataset, enc: &'static Encoding) {
        for case in 0..ds.n_cases() {
            for layout in &self.vars {
                let column = ds.columns.get(layout.index).map(|c| &c.values);
                if layout.numeric {
                    let value = match column {
                        Some(ColumnValues::Num(values)) => {
                            values.get(case).copied().unwrap_or(f64::NAN)
                        }
                        _ => f64::NAN,
                    };
                    let value = if value.is_nan() { -f64::MAX } else { value };
                    push_f64(out, value);
                } else {
                    let text = match column {
                        Some(ColumnValues::Str(values)) => {
                            values.get(case).and_then(|v| v.as_deref()).unwrap_or("")
                        }
                        _ => "",
                    };
                    let bytes = encode_fit(text, enc, layout.width);
                    for segment in &layout.segments {
                        let start = segment_start(layout, segment);
                        let used = segment_used(layout, segment, &layout.segments);
                        let mut buf = vec![b' '; segment.elements * 8];
                        let avail = bytes.len().saturating_sub(start).min(used);
                        if avail > 0 {
                            buf[..avail].copy_from_slice(&bytes[start..start + avail]);
                        }
                        out.extend_from_slice(&buf);
                    }
                }
            }
        }
    }

    fn bytecode(&self, ds: &Dataset, enc: &'static Encoding) -> Vec<u8> {
        let mut cmp = CmpWriter::new();
        for case in 0..ds.n_cases() {
            for layout in &self.vars {
                let column = ds.columns.get(layout.index).map(|c| &c.values);
                if layout.numeric {
                    let value = match column {
                        Some(ColumnValues::Num(values)) => {
                            values.get(case).copied().unwrap_or(f64::NAN)
                        }
                        _ => f64::NAN,
                    };
                    if value.is_nan() {
                        cmp.op(255);
                    } else if (1.0 - COMPRESSION_BIAS..=251.0 - COMPRESSION_BIAS).contains(&value)
                        && value == value.trunc()
                    {
                        cmp.op((value + COMPRESSION_BIAS) as u8);
                    } else {
                        cmp.literal(value.to_le_bytes());
                    }
                } else {
                    let text = match column {
                        Some(ColumnValues::Str(values)) => {
                            values.get(case).and_then(|v| v.as_deref()).unwrap_or("")
                        }
                        _ => "",
                    };
                    let bytes = encode_fit(text, enc, layout.width);
                    for segment in &layout.segments {
                        let start = segment_start(layout, segment);
                        let used = segment_used(layout, segment, &layout.segments);
                        for unit in 0..segment.elements {
                            let byte_start = start + unit * 8;
                            let used_here = used.saturating_sub(unit * 8).min(8);
                            let mut buf = [b' '; 8];
                            if byte_start < bytes.len() && used_here > 0 {
                                let n = used_here.min(bytes.len() - byte_start);
                                buf[..n].copy_from_slice(&bytes[byte_start..byte_start + n]);
                            }
                            if buf.iter().all(|&b| b == b' ') {
                                cmp.op(254);
                            } else {
                                cmp.literal(buf);
                            }
                        }
                    }
                }
            }
        }
        cmp.op(252);
        cmp.finish()
    }
}

fn segment_start(layout: &VarLayout, segment: &SegmentLayout) -> usize {
    segment_start_of(layout, segment, &layout.segments)
}

fn segment_start_of(
    layout: &VarLayout,
    segment: &SegmentLayout,
    segments: &[SegmentLayout],
) -> usize {
    if layout.width > 255 {
        let idx = segments
            .iter()
            .position(|s| std::ptr::eq(s, segment))
            .unwrap_or(0);
        idx * 255
    } else {
        0
    }
}

/// Number of logical bytes stored in a physical segment of a very long string.
fn segment_used(layout: &VarLayout, segment: &SegmentLayout, segments: &[SegmentLayout]) -> usize {
    if layout.width <= 255 {
        return layout.width;
    }
    let idx = segments
        .iter()
        .position(|s| std::ptr::eq(s, segment))
        .unwrap_or(0);
    layout.width.saturating_sub(idx * 255).min(255)
}

fn format_word(fmt: Format) -> u32 {
    if fmt.is_string() {
        let width = fmt.width.max(1) as u32;
        (1u32 << 16) | (width << 8)
    } else {
        (fmt.to_io() as u32) << 16 | (fmt.width as u32) << 8 | fmt.decimals as u32
    }
}

fn missing_for_record(
    var: &Variable,
    layout: &VarLayout,
    enc: &'static Encoding,
) -> (i32, Vec<[u8; 8]>) {
    if layout.numeric {
        match &var.missing {
            MissingRules::None => (0, Vec::new()),
            MissingRules::One(v) => (1, vec![v.to_le_bytes()]),
            MissingRules::Discrete(values) if !values.is_empty() => {
                let values: Vec<f64> = values.iter().copied().take(3).collect();
                (
                    values.len() as i32,
                    values.into_iter().map(f64::to_le_bytes).collect(),
                )
            }
            MissingRules::Range(lo, hi) => {
                let lo = if crate::is_lowest(*lo) {
                    crate::SPSS_LOWEST
                } else {
                    *lo
                };
                let hi = if crate::is_highest(*hi) {
                    crate::SPSS_HIGHEST
                } else {
                    *hi
                };
                (-2, vec![lo.to_le_bytes(), hi.to_le_bytes()])
            }
            MissingRules::RangePlus { lo, hi, discrete } => {
                let lo = if crate::is_lowest(*lo) {
                    crate::SPSS_LOWEST
                } else {
                    *lo
                };
                let hi = if crate::is_highest(*hi) {
                    crate::SPSS_HIGHEST
                } else {
                    *hi
                };
                (
                    -3,
                    vec![lo.to_le_bytes(), hi.to_le_bytes(), discrete.to_le_bytes()],
                )
            }
            MissingRules::Discrete(_) | MissingRules::Strings(_) => (0, Vec::new()),
        }
    } else if layout.width <= 8 {
        match &var.missing {
            MissingRules::Strings(values) if !values.is_empty() => {
                let mut out = Vec::new();
                for value in values.iter().take(3) {
                    let bytes = encode_fit(value, enc, layout.width);
                    let mut arr = [b' '; 8];
                    arr[..bytes.len()].copy_from_slice(&bytes);
                    out.push(arr);
                }
                (out.len() as i32, out)
            }
            _ => (0, Vec::new()),
        }
    } else {
        (0, Vec::new())
    }
}

fn write_long_labels_entry(
    out: &mut Vec<u8>,
    name: &str,
    width: usize,
    set: &stubhead_core::ValueLabelSet,
    enc: &'static Encoding,
) {
    let name = encode_fit(name, enc, 64);
    out.extend_from_slice(&(name.len() as i32).to_le_bytes());
    out.extend_from_slice(&name);
    out.extend_from_slice(&(width as i32).to_le_bytes());
    let labels: Vec<&(Value, String)> = set.labels.iter().collect();
    out.extend_from_slice(&(labels.len() as i32).to_le_bytes());
    for (value, label) in labels {
        let raw = match value {
            Value::Str(s) => encode_fit(s, enc, width),
            Value::Num(_) => Vec::new(),
        };
        out.extend_from_slice(&(width as i32).to_le_bytes());
        push_padded(out, &raw, width, b' ');
        let text = encode_fit(label, enc, 255);
        out.extend_from_slice(&(text.len() as i32).to_le_bytes());
        out.extend_from_slice(&text);
    }
}

fn validate_columns(ds: &Dataset, layout: &Layout) -> Result<()> {
    if ds.columns.len() != ds.dict.vars.len() {
        return Err(Error::semantic(format!(
            "dataset has {} variables but {} columns",
            ds.dict.vars.len(),
            ds.columns.len()
        )));
    }
    for layout in &layout.vars {
        let var = &ds.dict.vars[layout.index];
        let column = &ds.columns[layout.index];
        if column.values.len() != ds.dict.n_cases {
            return Err(Error::semantic(format!(
                "column {} has {} values, expected {}",
                var.name,
                column.values.len(),
                ds.dict.n_cases
            )));
        }
        match (&var.var_type, &column.values) {
            (VarType::Numeric, ColumnValues::Num(_)) => {}
            (VarType::String(_), ColumnValues::Str(_)) => {}
            _ => {
                return Err(Error::semantic(format!(
                    "column {} does not match its variable type",
                    var.name
                )));
            }
        }
    }
    Ok(())
}

/// Generates unique, valid SPSS short names for every variable.
pub(crate) fn short_names(ds: &Dataset) -> Vec<String> {
    let mut used = HashSet::new();
    let mut out = Vec::with_capacity(ds.dict.vars.len());
    for (idx, var) in ds.dict.vars.iter().enumerate() {
        let base = if var.name.is_empty() {
            format!("V{idx}")
        } else {
            var.name.clone()
        };
        let mut cleaned: Vec<char> = base
            .chars()
            .map(|c| {
                let up = c.to_ascii_uppercase();
                if up.is_ascii_alphanumeric() || matches!(up, '@' | '#' | '$' | '_' | '.') {
                    up
                } else {
                    '_'
                }
            })
            .collect();
        if cleaned.is_empty() {
            cleaned.push('V');
        }
        if !matches!(cleaned[0], 'A'..='Z' | '@' | '#' | '$') {
            cleaned.insert(0, 'V');
        }
        while cleaned.len() > 8 {
            cleaned.pop();
        }
        let mut candidate: String = cleaned.iter().collect();
        let mut n = 1u32;
        while used.contains(&candidate) {
            let digits = n.to_string();
            let keep = 8usize.saturating_sub(digits.len());
            candidate = cleaned.iter().take(keep).collect::<String>() + &digits;
            n += 1;
        }
        used.insert(candidate.clone());
        out.push(candidate);
    }
    out
}

fn unique_segment_name(base: &str, seg: usize, used: &mut HashSet<String>) -> String {
    let digits = seg.to_string();
    let keep = 8usize.saturating_sub(digits.len() + 1);
    let stem: String = base.chars().take(keep).collect();
    let mut candidate = format!("{stem}_{digits}");
    let mut n = 1u32;
    while used.contains(&candidate) {
        let extra = n.to_string();
        let keep = 8usize.saturating_sub(digits.len() + extra.len() + 2);
        let stem: String = base.chars().take(keep).collect();
        candidate = format!("{stem}_{digits}{extra}");
        n += 1;
    }
    used.insert(candidate.clone());
    candidate
}

struct CmpWriter {
    out: Vec<u8>,
    ops: Vec<u8>,
    lits: Vec<[u8; 8]>,
}

impl CmpWriter {
    fn new() -> Self {
        CmpWriter {
            out: Vec::new(),
            ops: Vec::with_capacity(8),
            lits: Vec::new(),
        }
    }
    fn op(&mut self, op: u8) {
        if self.ops.len() == 8 {
            self.flush();
        }
        self.ops.push(op);
    }
    fn literal(&mut self, bytes: [u8; 8]) {
        self.op(253);
        self.lits.push(bytes);
    }
    fn flush(&mut self) {
        if self.ops.is_empty() && self.lits.is_empty() {
            return;
        }
        let mut ops = [0u8; 8];
        for (dst, src) in ops.iter_mut().zip(&self.ops) {
            *dst = *src;
        }
        self.out.extend_from_slice(&ops);
        for lit in self.lits.drain(..) {
            self.out.extend_from_slice(&lit);
        }
        self.ops.clear();
    }
    fn finish(mut self) -> Vec<u8> {
        self.flush();
        self.out
    }
}

fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = encoder.write_all(data);
    encoder.finish().unwrap_or_default()
}

fn write_zlib_section(out: &mut Vec<u8>, stream: &[u8]) {
    let zstart = out.len();
    out.extend_from_slice(&[0u8; 24]);
    #[derive(Clone, Copy)]
    struct Block {
        compressed_ofs: usize,
        uncompressed_size: usize,
        compressed_size: usize,
    }
    let mut blocks = Vec::new();
    if stream.is_empty() {
        // No blocks at all; the trailer still needs to be well formed.
    } else {
        for chunk in stream.chunks(ZBLOCK_SIZE) {
            let compressed = zlib_compress(chunk);
            blocks.push(Block {
                compressed_ofs: out.len(),
                uncompressed_size: chunk.len(),
                compressed_size: compressed.len(),
            });
            out.extend_from_slice(&compressed);
        }
    }
    let trailer_ofs = out.len();
    push_i64(out, -(COMPRESSION_BIAS as i64));
    push_i64(out, 0);
    push_i32(out, ZBLOCK_SIZE as i32);
    push_i32(out, blocks.len() as i32);
    let mut uncompressed_ofs = zstart;
    for block in &blocks {
        push_i64(out, uncompressed_ofs as i64);
        push_i64(out, block.compressed_ofs as i64);
        push_i32(out, block.uncompressed_size as i32);
        push_i32(out, block.compressed_size as i32);
        uncompressed_ofs += block.uncompressed_size;
    }
    let trailer_len = out.len() - trailer_ofs;
    let header = &mut out[zstart..zstart + 24];
    header[0..8].copy_from_slice(&(zstart as i64).to_le_bytes());
    header[8..16].copy_from_slice(&(trailer_ofs as i64).to_le_bytes());
    header[16..24].copy_from_slice(&(trailer_len as i64).to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use stubhead_core::{Column, Dataset, Dictionary, ValueLabelSet, Variable};

    fn sample() -> Dataset {
        let mut ds = Dataset::default();
        let mut a = Variable::new("Alpha", VarType::Numeric);
        a.label = "First variable".into();
        a.value_labels = Some(ValueLabelSet {
            labels: vec![
                (Value::Num(1.0), "One".into()),
                (Value::Num(2.0), "Two".into()),
            ],
        });
        a.missing = MissingRules::Discrete(vec![9.0, 99.0]);
        let mut b = Variable::new("B_long_name", VarType::String(12));
        b.label = "Short string".into();
        b.missing = MissingRules::Strings(vec!["NA".into()]);
        let mut c = Variable::new("Wide", VarType::String(2000));
        c.value_labels = Some(ValueLabelSet {
            labels: vec![(Value::Str("x".repeat(2000)), "x value".into())],
        });
        c.missing = MissingRules::Strings(vec!["MISS".into()]);
        ds.dict = Dictionary {
            vars: vec![a.clone(), b.clone(), c.clone()],
            n_cases: 3,
            weight: Some(0),
            encoding: "UTF-8".into(),
            file_label: "labels".into(),
            documents: vec!["A document line".into()],
            ..Default::default()
        };
        ds.columns = vec![
            Column {
                values: ColumnValues::Num(vec![1.0, f64::NAN, 9.0]),
            },
            Column {
                values: ColumnValues::Str(vec![Some("hello".into()), None, Some("world".into())]),
            },
            Column {
                values: ColumnValues::Str(vec![Some("y".repeat(2000)), None, Some("short".into())]),
            },
        ];
        ds
    }

    #[test]
    fn text_the_code_page_cannot_hold_is_written_as_utf8() {
        let mut ds = Dataset::default();
        let mut var = Variable::new("t", VarType::String(4));
        var.label = "city".into();
        ds.dict.vars.push(var);
        ds.dict.n_cases = 2;
        ds.columns.push(Column {
            values: ColumnValues::Str(vec![Some("café".into()), Some("日本".into())]),
        });
        let back = crate::read_bytes(&write_bytes(&ds).unwrap()).unwrap();
        assert_eq!(back.dict.encoding.to_uppercase(), "UTF-8");
        let ColumnValues::Str(got) = &back.columns[0].values else {
            panic!("string column");
        };
        let got: Vec<&str> = got.iter().flatten().map(|s| s.trim_end()).collect();
        assert_eq!(got, ["café", "日本"]);
        // Western text keeps the default code page.
        ds.columns[0].values = ColumnValues::Str(vec![Some("café".into()), None]);
        let back = crate::read_bytes(&write_bytes(&ds).unwrap()).unwrap();
        assert_ne!(back.dict.encoding.to_uppercase(), "UTF-8");
    }

    #[test]
    fn roundtrip_uncompressed() {
        let ds = sample();
        for compression in [Compression::None, Compression::Bytecode, Compression::Zlib] {
            let bytes = write_bytes_with(&ds, compression).unwrap();
            let back = crate::read_bytes(&bytes).unwrap();
            assert_eq!(back.dict.n_cases, 3);
            assert_eq!(back.dict.vars.len(), 3);
            assert_eq!(back.dict.vars[0].name, "Alpha");
            assert_eq!(back.dict.vars[1].name, "B_long_name");
            assert_eq!(back.dict.vars[2].name, "Wide");
            assert_eq!(back.dict.weight, Some(0));
            assert_eq!(back.dict.file_label, "labels");
            assert_eq!(back.dict.documents, vec!["A document line".to_string()]);
            assert!(back.num_column(0).unwrap()[1].is_nan());
            assert_eq!(back.str_column(1).unwrap()[0].as_deref(), Some("hello"));
            assert_eq!(
                back.str_column(2).unwrap()[0].as_deref(),
                Some(&"y".repeat(2000)[..])
            );
            assert_eq!(
                back.dict.vars[0].missing,
                MissingRules::Discrete(vec![9.0, 99.0])
            );
            assert_eq!(
                back.dict.vars[2].value_labels.as_ref().unwrap().labels[0].1,
                "x value"
            );
        }
    }

    #[test]
    fn very_long_string_stitches_segments_and_keeps_cases_aligned() {
        let text: String = (0..20000)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        let mut ds = Dataset::default();
        let mut wide = Variable::new("WIDE", VarType::String(20000));
        wide.value_labels = Some(ValueLabelSet {
            labels: vec![(Value::Str(text.clone()), "whole value".into())],
        });
        wide.missing = MissingRules::Strings(vec!["MISS".into()]);
        ds.dict = Dictionary {
            vars: vec![wide, Variable::new("AFTER", VarType::Numeric)],
            n_cases: 2,
            encoding: "UTF-8".into(),
            ..Default::default()
        };
        ds.columns = vec![
            Column {
                values: ColumnValues::Str(vec![Some(text.clone()), Some("MISS".into())]),
            },
            Column {
                values: ColumnValues::Num(vec![11.0, 22.0]),
            },
        ];
        for compression in [Compression::None, Compression::Bytecode, Compression::Zlib] {
            let bytes = write_bytes_with(&ds, compression).unwrap();
            let back = crate::read_bytes(&bytes).unwrap();
            assert_eq!(back.dict.n_cases, 2);
            assert_eq!(back.str_column(0).unwrap()[0].as_deref(), Some(&text[..]));
            assert_eq!(back.str_column(0).unwrap()[1].as_deref(), Some("MISS"));
            assert_eq!(back.num_column(1).unwrap(), &[11.0, 22.0]);
            assert_eq!(
                back.dict.vars[0].value_labels.as_ref().unwrap().labels[0].1,
                "whole value"
            );
        }
    }

    #[test]
    fn short_names_are_valid_and_unique() {
        let mut ds = Dataset::default();
        for name in ["a very long name", "a-very-long-name", "1 numeric"] {
            ds.dict.vars.push(Variable::new(name, VarType::Numeric));
        }
        let names = short_names(&ds);
        assert_eq!(names.len(), 3);
        let mut seen = HashSet::new();
        for name in &names {
            assert!(name.len() <= 8, "{name}");
            assert!(seen.insert(name.clone()), "duplicate {name}");
            assert!(name.chars().next().unwrap().is_ascii_uppercase());
        }
    }

    #[test]
    fn open_ended_missing_ranges_normalize_infinities_to_spss_sentinels() {
        let mut ds = Dataset::default();
        let mut lo_var = Variable::new("LO", VarType::Numeric);
        lo_var.missing = MissingRules::Range(f64::NEG_INFINITY, -1.0);
        let mut hi_var = Variable::new("HI", VarType::Numeric);
        hi_var.missing = MissingRules::RangePlus {
            lo: 90.0,
            hi: f64::INFINITY,
            discrete: -9.0,
        };
        ds.dict = Dictionary {
            vars: vec![lo_var, hi_var],
            n_cases: 1,
            encoding: "UTF-8".into(),
            ..Default::default()
        };
        ds.columns = vec![
            Column {
                values: ColumnValues::Num(vec![-5.0]),
            },
            Column {
                values: ColumnValues::Num(vec![95.0]),
            },
        ];
        let bytes = write_bytes_with(&ds, Compression::Bytecode).unwrap();
        let back = crate::read_bytes(&bytes).unwrap();
        match &back.dict.vars[0].missing {
            MissingRules::Range(lo, hi) => {
                assert!(crate::is_lowest(*lo));
                assert_eq!(*hi, -1.0);
            }
            other => panic!("unexpected missing rule: {other:?}"),
        }
        match &back.dict.vars[1].missing {
            MissingRules::RangePlus { lo, hi, discrete } => {
                assert_eq!(*lo, 90.0);
                assert!(crate::is_highest(*hi));
                assert_eq!(*discrete, -9.0);
            }
            other => panic!("unexpected missing rule: {other:?}"),
        }
    }
}
