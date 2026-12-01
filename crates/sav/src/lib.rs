//! Reader for SPSS system files (`.sav`, `.zsav`).
//!
//! Implemented from the published System File Format (PSPP developer manual,
//! chapter "System File Format") and IBM's data-file format documentation.
//! Supports uncompressed, bytecode-compressed and ZLIB-compressed data, long
//! variable names, very long strings, value labels, missing values, documents,
//! display parameters and character encodings.

use std::collections::VecDeque;
use std::path::Path;

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
use stubhead_core::{
    Column, ColumnValues, Dataset, Dictionary, Error, Format, MissingRules, Result, Value,
    ValueLabelSet, VarType, Variable,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn u32(self, b: &[u8]) -> u32 {
        match self {
            Endian::Little => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Endian::Big => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        }
    }
    fn i32(self, b: &[u8]) -> i32 {
        self.u32(b) as i32
    }
    fn i64(self, b: &[u8]) -> i64 {
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        match self {
            Endian::Little => i64::from_le_bytes(a),
            Endian::Big => i64::from_be_bytes(a),
        }
    }
    fn f64(self, b: &[u8]) -> f64 {
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        match self {
            Endian::Little => f64::from_le_bytes(a),
            Endian::Big => f64::from_be_bytes(a),
        }
    }
}

struct FileReader<'a> {
    data: &'a [u8],
    pos: usize,
    endian: Endian,
}

impl<'a> FileReader<'a> {
    fn new(data: &'a [u8], pos: usize, endian: Endian) -> Self {
        FileReader { data, pos, endian }
    }
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.remaining() < n {
            return Err(Error::format(
                self.pos as u64,
                format!("unexpected end of file (wanted {n} bytes, {} left)", self.remaining()),
            ));
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(self.endian.u32(b))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }
    fn i64(&mut self) -> Result<i64> {
        let b = self.take(8)?;
        Ok(self.endian.i64(b))
    }
    fn f64(&mut self) -> Result<f64> {
        let b = self.take(8)?;
        Ok(self.endian.f64(b))
    }
}

fn detect_endian(data: &[u8]) -> Result<Endian> {
    if data.len() < 176 {
        return Err(Error::format(0, "file too short for a system file header"));
    }
    let layout = &data[64..68];
    let le = u32::from_le_bytes([layout[0], layout[1], layout[2], layout[3]]);
    let be = u32::from_be_bytes([layout[0], layout[1], layout[2], layout[3]]);
    if le == 2 || le == 3 {
        Ok(Endian::Little)
    } else if be == 2 || be == 3 {
        Ok(Endian::Big)
    } else if f64::from_le_bytes(data[80..88].try_into().unwrap()) == 100.0 {
        Ok(Endian::Little)
    } else {
        Ok(Endian::Big)
    }
}

fn decode(bytes: &[u8], enc: &'static Encoding) -> String {
    let (cow, _, _) = enc.decode(bytes);
    let mut s = cow.into_owned();
    while s.ends_with(' ') || s.ends_with('\0') {
        s.pop();
    }
    s
}

fn format_from_u32(value: u32) -> Format {
    let decimals = (value & 0xff) as u8;
    let width = ((value >> 8) & 0xff) as u8;
    let kind = ((value >> 16) & 0xff) as u8;
    Format::from_io(kind, width, decimals).unwrap_or(Format::f8_2())
}

fn parse_long_names(bytes: &[u8], enc: &'static Encoding) -> Vec<(String, String)> {
    bytes
        .split(|&b| b == b'\t')
        .filter_map(|pair| {
            let eq = pair.iter().position(|&b| b == b'=')?;
            let key = decode(&pair[..eq], enc);
            let val = decode(&pair[eq + 1..], enc);
            (!key.is_empty() && !val.is_empty()).then_some((key, val))
        })
        .collect()
}

fn parse_vls(bytes: &[u8], enc: &'static Encoding) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let push = |chunk: &[u8], out: &mut Vec<(String, u32)>| {
        if let Some(eq) = chunk.iter().position(|&b| b == b'=') {
            let key = decode(&chunk[..eq], enc);
            if let Ok(len) = String::from_utf8_lossy(&chunk[eq + 1..]).trim().parse::<u32>() {
                out.push((key, len));
            }
        }
    };
    while i < bytes.len() {
        if bytes[i] == 0 {
            push(&bytes[start..i], &mut out);
            i += if i + 1 < bytes.len() && bytes[i + 1] == 9 { 2 } else { 1 };
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        push(&bytes[start..], &mut out);
    }
    out
}

#[derive(Clone, Default)]
struct RawVar {
    var_type: i32,
    n_missing: i32,
    print: u32,
    write: u32,
    short_name: String,
    name: String,
    label: String,
    missing: Vec<f64>,
}

#[derive(Default)]
struct RawLabels {
    values: Vec<[u8; 8]>,
    labels: Vec<String>,
}

struct Segment {
    raw_index: usize,
    elements: usize,
    width: usize,
}

struct LogicalVar {
    var: Variable,
    segments: Vec<Segment>,
}

/// One 8-byte unit of case data. `None` is a system-missing value.
enum Unit {
    Bytes([u8; 8]),
    Missing,
}

/// Bytecode-compressed data reader.
struct OpsReader {
    buf: Vec<u8>,
    pos: usize,
    ops: VecDeque<u8>,
    lits: VecDeque<[u8; 8]>,
}

impl OpsReader {
    fn new(buf: Vec<u8>) -> Self {
        OpsReader {
            buf,
            pos: 0,
            ops: VecDeque::new(),
            lits: VecDeque::new(),
        }
    }

    fn refill(&mut self) -> bool {
        if self.pos >= self.buf.len() {
            return false;
        }
        let end = (self.pos + 8).min(self.buf.len());
        let block: Vec<u8> = self.buf[self.pos..end].to_vec();
        self.pos = end;
        self.ops = block.iter().copied().collect();
        self.lits.clear();
        let n_literals = block.iter().filter(|&&b| b == 253).count();
        for _ in 0..n_literals {
            if self.pos + 8 > self.buf.len() {
                break;
            }
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&self.buf[self.pos..self.pos + 8]);
            self.pos += 8;
            self.lits.push_back(arr);
        }
        true
    }

    fn next(&mut self) -> Option<u8> {
        loop {
            if let Some(op) = self.ops.pop_front() {
                if op != 0 {
                    return Some(op);
                }
            } else if !self.refill() {
                return None;
            }
        }
    }
}

enum DataReader<'a> {
    Plain(&'a [u8], usize),
    Ops(Box<OpsReader>),
}

impl DataReader<'_> {
    /// Next numeric value; `None` at end of data.
    fn next_num(&mut self, endian: Endian, bias: f64) -> Option<f64> {
        match self {
            DataReader::Plain(data, pos) => {
                if *pos + 8 > data.len() {
                    return None;
                }
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&data[*pos..*pos + 8]);
                *pos += 8;
                Some(endian.f64(&arr))
            }
            DataReader::Ops(ops) => match ops.next()? {
                253 => {
                    let lit = ops.lits.pop_front()?;
                    Some(endian.f64(&lit))
                }
                254 => Some(0.0),
                255 => Some(f64::NAN),
                op => Some(op as f64 - bias),
            },
        }
    }

    /// Next 8-byte string unit; `None` at end of data, `Unit::Missing` for sysmis.
    fn next_unit(&mut self, endian: Endian, bias: f64) -> Option<Unit> {
        match self {
            DataReader::Plain(data, pos) => {
                if *pos + 8 > data.len() {
                    return None;
                }
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&data[*pos..*pos + 8]);
                *pos += 8;
                Some(Unit::Bytes(arr))
            }
            DataReader::Ops(ops) => match ops.next()? {
                253 => Some(Unit::Bytes(ops.lits.pop_front()?)),
                254 => Some(Unit::Bytes(*b"        ")),
                255 => Some(Unit::Missing),
                op => {
                    let value = op as f64 - bias;
                    let bytes = match endian {
                        Endian::Little => value.to_le_bytes(),
                        Endian::Big => value.to_be_bytes(),
                    };
                    Some(Unit::Bytes(bytes))
                }
            },
        }
    }
}

fn decompress_zlib(data: &[u8], start: usize, endian: Endian) -> Result<Vec<u8>> {
    use flate2::read::ZlibDecoder;
    use std::io::Read;
    let read_i64 = |off: usize| -> Result<i64> {
        if off + 8 > data.len() {
            return Err(Error::format(off as u64, "zlib header out of range"));
        }
        Ok(endian.i64(&data[off..off + 8]))
    };
    let read_i32 = |off: usize| -> Result<i32> {
        if off + 4 > data.len() {
            return Err(Error::format(off as u64, "zlib header out of range"));
        }
        Ok(endian.i32(&data[off..off + 4]))
    };
    let trailer_ofs = read_i64(start + 8)? as usize;
    let n_blocks = read_i32(trailer_ofs + 16)?.max(0) as usize;
    let mut out = Vec::new();
    for block in 0..n_blocks {
        let desc = trailer_ofs + 24 + block * 24;
        let compressed_ofs = read_i64(desc + 8)? as usize;
        let compressed_size = read_i32(desc + 20)?.max(0) as usize;
        if compressed_ofs + compressed_size > data.len() {
            return Err(Error::format(desc as u64, "zlib block out of range"));
        }
        let mut decoder = ZlibDecoder::new(&data[compressed_ofs..compressed_ofs + compressed_size]);
        let mut chunk = Vec::new();
        decoder
            .read_to_end(&mut chunk)
            .map_err(|e| Error::format(compressed_ofs as u64, format!("zlib: {e}")))?;
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Read an SPSS system file from disk.
pub fn read_path(path: impl AsRef<Path>) -> Result<Dataset> {
    let data = std::fs::read(path.as_ref()).map_err(|source| Error::Io {
        context: path.as_ref().display().to_string(),
        source,
    })?;
    read_bytes(&data)
}

/// Read an SPSS system file from memory.
pub fn read_bytes(data: &[u8]) -> Result<Dataset> {
    let endian = detect_endian(data)?;
    let mut r = FileReader::new(data, 0, endian);

    let magic = r.take(4)?;
    if magic != b"$FL2" && magic != b"$FL3" {
        return Err(Error::format(
            0,
            format!("not an SPSS system file (magic {:?})", String::from_utf8_lossy(magic)),
        ));
    }
    let _prod_name = String::from_utf8_lossy(r.take(60)?).trim_end().to_string();
    let _layout_code = r.i32()?;
    let _nominal_case_size = r.i32()?;
    let compression_header = r.i32()?;
    let weight_index = r.i32()?;
    let ncases = r.i32()?;
    let bias = r.f64()?;
    r.skip(9 + 8)?;
    let file_label = decode(r.take(64)?, WINDOWS_1252);
    r.skip(3)?;

    let mut compression = if magic == b"$FL3" { 2 } else { 0 };
    if compression_header != 0 {
        compression = compression_header;
    }

    let mut raw_vars: Vec<RawVar> = Vec::new();
    let mut long_names: Vec<(String, String)> = Vec::new();
    let mut vls: Vec<(String, u32)> = Vec::new();
    let mut encoding: &'static Encoding = WINDOWS_1252;
    let mut encoding_declared = false;
    let mut documents: Vec<String> = Vec::new();
    let mut display: Vec<(i32, i32, i32)> = Vec::new();
    let mut labels: Vec<(Vec<usize>, RawLabels)> = Vec::new();
    let mut long_labels: Vec<(String, ValueLabelSet)> = Vec::new();
    let mut long_missing: Vec<(String, Vec<String>)> = Vec::new();
    let mut pending_labels: Option<RawLabels> = None;

    loop {
        let rec_type = r.i32()?;
        match rec_type {
            2 => {
                let var_type = r.i32()?;
                let has_label = r.i32()? != 0;
                let n_missing = r.i32()?;
                let print = r.u32()?;
                let write = r.u32()?;
                let name = decode(r.take(8)?, encoding);
                let mut label = String::new();
                if has_label {
                    let len = r.i32()?.max(0) as usize;
                    let raw = r.take(len)?;
                    let padded = (len + 3) & !3;
                    r.skip(padded - len)?;
                    label = decode(raw, encoding);
                }
                let mut missing = Vec::new();
                for _ in 0..n_missing.unsigned_abs() {
                    missing.push(r.f64()?);
                }
                raw_vars.push(RawVar {
                    var_type,
                    n_missing,
                    print,
                    write,
                    short_name: name.clone(),
                    name,
                    label,
                    missing,
                });
            }
            3 => {
                let count = r.i32()?.max(0) as usize;
                let mut set = RawLabels::default();
                for _ in 0..count {
                    let mut arr = [0u8; 8];
                    arr.copy_from_slice(r.take(8)?);
                    let len = r.take(1)?[0] as usize;
                    let total = (1 + len).div_ceil(8) * 8;
                    let label_bytes = r.take(len)?;
                    r.skip(total - 1 - len)?;
                    set.values.push(arr);
                    set.labels.push(decode(label_bytes, encoding));
                }
                pending_labels = Some(set);
            }
            4 => {
                let n = r.i32()?.max(0) as usize;
                let mut idxs = Vec::new();
                for _ in 0..n {
                    idxs.push(r.i32()?.max(0) as usize);
                }
                if let Some(set) = pending_labels.take() {
                    labels.push((idxs, set));
                }
            }
            6 => {
                let n = r.i32()?.max(0) as usize;
                for _ in 0..n {
                    documents.push(decode(r.take(80)?, encoding));
                }
            }
            7 => {
                let subtype = r.i32()?;
                let size = r.i32()?.max(0) as usize;
                let count = r.i32()?.max(0) as usize;
                let payload = r.take(size.saturating_mul(count))?;
                match subtype {
                    3 => {
                        // machine integer info; last int is the code page
                        let ints: Vec<i32> = payload
                            .chunks_exact(4)
                            .map(|c| endian.i32(c))
                            .collect();
                        if let Some(&codepage) = ints.get(7) {
                            if !encoding_declared {
                                if codepage == 65001 {
                                    encoding = UTF_8;
                                } else if let Some(enc) = codepage_encoding(codepage) {
                                    encoding = enc;
                                }
                            }
                        }
                    }
                    11 => {
                        for chunk in payload.chunks_exact(12) {
                            display.push((
                                endian.i32(&chunk[4..8]),
                                endian.i32(&chunk[8..12]),
                                endian.i32(&chunk[0..4]),
                            ));
                        }
                    }
                    21 => {
                        let mut pos = 0usize;
                        while pos + 12 <= payload.len() {
                            let name_len = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                            pos += 4;
                            if pos + name_len + 8 > payload.len() {
                                break;
                            }
                            let name = decode(&payload[pos..pos + name_len], encoding);
                            pos += name_len;
                            let width = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                            pos += 4;
                            let n_labels = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                            pos += 4;
                            let mut set = ValueLabelSet::default();
                            for _ in 0..n_labels {
                                if pos + 4 > payload.len() {
                                    break;
                                }
                                let value_len = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                                pos += 4;
                                if pos + value_len + 4 > payload.len() {
                                    break;
                                }
                                let value = decode(&payload[pos..pos + value_len], encoding);
                                pos += value_len;
                                let label_len = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                                pos += 4;
                                if pos + label_len > payload.len() {
                                    break;
                                }
                                let label = decode(&payload[pos..pos + label_len], encoding);
                                pos += label_len;
                                let _ = width;
                                set.labels.push((Value::Str(value), label));
                            }
                            long_labels.push((name, set));
                        }
                    }
                    22 => {
                        let mut pos = 0usize;
                        while pos + 4 <= payload.len() {
                            let name_len = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                            pos += 4;
                            if pos + name_len + 5 > payload.len() {
                                break;
                            }
                            let name = decode(&payload[pos..pos + name_len], encoding);
                            pos += name_len;
                            let n = payload[pos] as usize;
                            pos += 1;
                            let value_len = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                            pos += 4;
                            let mut values = Vec::new();
                            for _ in 0..n {
                                if pos + value_len > payload.len() {
                                    break;
                                }
                                values.push(decode(&payload[pos..pos + value_len], encoding));
                                pos += value_len;
                            }
                            long_missing.push((name, values));
                        }
                    }
                    13 => long_names = parse_long_names(payload, encoding),
                    14 => vls = parse_vls(payload, encoding),
                    20 => {
                        let name = String::from_utf8_lossy(payload).trim().to_string();
                        let enc = if name.eq_ignore_ascii_case("UTF-8") {
                            Some(UTF_8)
                        } else {
                            Encoding::for_label(name.as_bytes())
                        };
                        if let Some(enc) = enc {
                            encoding = enc;
                            encoding_declared = true;
                        }
                    }
                    _ => {}
                }
            }
            999 => {
                r.skip(4)?;
                break;
            }
            other => {
                return Err(Error::format(
                    r.pos as u64 - 4,
                    format!("unknown record type {other}"),
                ));
            }
        }
    }

    // Build logical variables. Continuation records of short strings and
    // segments of very long strings are folded into one logical variable.
    let mut logical: Vec<LogicalVar> = Vec::new();
    let mut raw_to_logical: Vec<Option<usize>> = vec![None; raw_vars.len()];
    let mut i = 0usize;
    while i < raw_vars.len() {
        let rv = &raw_vars[i];
        if rv.var_type < 0 {
            i += 1;
            continue;
        }
        let vls_width = vls
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&rv.short_name))
            .or_else(|| vls.iter().find(|(name, _)| name.eq_ignore_ascii_case(&rv.name)))
            .map(|(_, w)| *w);

        if rv.var_type > 0 {
            // A string variable is a first record plus any number of `-1`
            // continuation records. Very long strings repeat that run once per
            // 252-byte segment; the VLS record supplies the true width.
            let mut width = vls_width.unwrap_or(rv.var_type as u32);
            if width <= 255 && rv.var_type > 255 {
                width = rv.var_type as u32;
            }
            let seg_count = if width > 255 {
                ((width as usize) + 251) / 252
            } else {
                1
            };
            let mut segments = Vec::new();
            let mut j = i;
            for _ in 0..seg_count {
                while j < raw_vars.len() && raw_vars[j].var_type < 0 {
                    j += 1;
                }
                if j >= raw_vars.len() {
                    break;
                }
                let t = raw_vars[j].var_type;
                if t <= 0 {
                    break;
                }
                let seg_width = t as usize;
                let span = seg_width.div_ceil(8);
                raw_to_logical[j] = Some(logical.len());
                segments.push(Segment {
                    raw_index: j,
                    elements: span,
                    width: seg_width,
                });
                j += 1;
                // Continuations of this segment.
                while j < raw_vars.len() && raw_vars[j].var_type < 0 {
                    raw_to_logical[j] = Some(logical.len());
                    j += 1;
                }
            }
            let mut var = Variable::new(rv.name.clone(), VarType::String(width));
            var.label = rv.label.clone();
            var.print_format = Format::a(width.min(255) as u8);
            var.write_format = var.print_format;
            var.missing = missing_rules(rv, true);
            var.measure = stubhead_core::Measure::Nominal;
            logical.push(LogicalVar { var, segments });
            i = j;
            continue;
        }

        let mut var = Variable::new(rv.name.clone(), VarType::Numeric);
        var.label = rv.label.clone();
        var.print_format = format_from_u32(rv.print);
        var.write_format = format_from_u32(rv.write);
        var.missing = missing_rules(rv, false);
        var.measure = stubhead_core::Measure::Scale;
        raw_to_logical[i] = Some(logical.len());
        logical.push(LogicalVar {
            var,
            segments: vec![Segment {
                raw_index: i,
                elements: 1,
                width: 8,
            }],
        });
        i += 1;
    }

    // Long variable names apply to the first record of each variable.
    for lv in logical.iter_mut() {
        let short = &raw_vars[lv.segments[0].raw_index].short_name;
        if let Some((_, long)) = long_names
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(short))
        {
            lv.var.name = long.clone();
        }
    }

    // Display parameters: one element per logical variable.
    for (k, lv) in logical.iter_mut().enumerate() {
        if let Some(&(width, align, measure)) = display.get(k) {
            if width > 0 {
                lv.var.display_width = width as u16;
            }
            lv.var.alignment = match align {
                0 => stubhead_core::Alignment::Left,
                1 => stubhead_core::Alignment::Right,
                _ => stubhead_core::Alignment::Center,
            };
            lv.var.measure = match measure {
                0 => stubhead_core::Measure::Unknown,
                1 => stubhead_core::Measure::Nominal,
                2 => stubhead_core::Measure::Ordinal,
                3 => stubhead_core::Measure::Scale,
                _ => lv.var.measure,
            };
        }
    }

    // Attach value labels (short strings and numeric).
    for (idxs, set) in &labels {
        for &dict_index in idxs {
            let raw_index = dict_index.saturating_sub(1);
            let Some(&Some(logical_index)) = raw_to_logical.get(raw_index) else {
                continue;
            };
            let lv = &mut logical[logical_index];
            let mut vl = ValueLabelSet::default();
            for (raw, label) in set.values.iter().zip(&set.labels) {
                if lv.var.var_type.is_numeric() {
                    vl.labels.push((Value::Num(endian.f64(raw)), label.clone()));
                } else {
                    vl.labels.push((Value::Str(decode(raw, encoding)), label.clone()));
                }
            }
            lv.var.value_labels = Some(vl);
        }
    }

    // Long string value labels and missing values.
    for (name, set) in &long_labels {
        if let Some(lv) = logical
            .iter_mut()
            .find(|l| l.var.name.eq_ignore_ascii_case(name))
        {
            lv.var.value_labels = Some(set.clone());
        }
    }
    for (name, values) in &long_missing {
        if let Some(lv) = logical
            .iter_mut()
            .find(|l| l.var.name.eq_ignore_ascii_case(name))
        {
            lv.var.missing = MissingRules::Strings(values.clone());
        }
    }

    // Weight variable: header stores a 1-based dictionary index.
    let weight = weight_index
        .checked_sub(1)
        .and_then(|idx| raw_to_logical.get(idx as usize).copied().flatten());

    let vars: Vec<Variable> = logical.iter().map(|l| l.var.clone()).collect();
    let mut dict = Dictionary {
        vars,
        n_cases: 0,
        weight,
        filter: None,
        split: Vec::new(),
        encoding: encoding.name().to_string(),
        file_label,
        documents,
        created_seconds: None,
    };

    // Data section.
    let data_start = r.pos;
    let mut reader = match compression {
        0 => DataReader::Plain(data, data_start),
        1 => DataReader::Ops(Box::new(OpsReader::new(data[data_start..].to_vec()))),
        2 => {
            let decompressed = decompress_zlib(data, data_start, endian)?;
            DataReader::Ops(Box::new(OpsReader::new(decompressed)))
        }
        other => {
            return Err(Error::format(
                data_start as u64,
                format!("unsupported compression mode {other}"),
            ));
        }
    };

    let mut columns: Vec<Column> = logical
        .iter()
        .map(|l| Column {
            values: match l.var.var_type {
                VarType::Numeric => ColumnValues::Num(Vec::new()),
                VarType::String(_) => ColumnValues::Str(Vec::new()),
            },
        })
        .collect();

    enum Temp {
        Num(f64),
        Str(Option<String>),
    }

    let limit = if ncases > 0 { ncases as usize } else { usize::MAX };
    let mut cases = 0usize;
    'cases: while cases < limit {
        let mut row: Vec<Temp> = Vec::with_capacity(logical.len());
        for lv in &logical {
            match &lv.var.var_type {
                VarType::Numeric => {
                    let Some(v) = reader.next_num(endian, bias) else {
                        break 'cases;
                    };
                    row.push(Temp::Num(v));
                }
                VarType::String(width) => {
                    let mut bytes = Vec::new();
                    let mut missing = false;
                    let mut remaining = *width as usize;
                    let mut complete = true;
                    for seg in &lv.segments {
                        let mut seg_bytes = Vec::new();
                        for _ in 0..seg.elements {
                            match reader.next_unit(endian, bias) {
                                Some(Unit::Bytes(b)) => seg_bytes.extend_from_slice(&b),
                                Some(Unit::Missing) => missing = true,
                                None => {
                                    complete = false;
                                    break;
                                }
                            }
                        }
                        if !complete {
                            break;
                        }
                        let take = remaining.min(seg.width);
                        bytes.extend_from_slice(&seg_bytes[..take.min(seg_bytes.len())]);
                        remaining -= take;
                        if remaining == 0 {
                            break;
                        }
                    }
                    if !complete {
                        break 'cases;
                    }
                    row.push(Temp::Str(if missing {
                        None
                    } else {
                        Some(decode(&bytes, encoding))
                    }));
                }
            }
        }
        for (idx, value) in row.into_iter().enumerate() {
            match (&mut columns[idx].values, value) {
                (ColumnValues::Num(vec), Temp::Num(v)) => vec.push(v),
                (ColumnValues::Str(vec), Temp::Str(v)) => vec.push(v),
                _ => {}
            }
        }
        cases += 1;
    }

    dict.n_cases = cases;
    Ok(Dataset {
        dict,
        columns,
        deleted: Vec::new(),
    })
}

fn codepage_encoding(codepage: i32) -> Option<&'static Encoding> {
    let label = match codepage {
        1250..=1258 => format!("windows-{codepage}"),
        874 => "windows-874".to_string(),
        932 => "shift_jis".to_string(),
        936 => "gbk".to_string(),
        949 => "euc-kr".to_string(),
        950 => "big5".to_string(),
        65001 => "utf-8".to_string(),
        20127 => "us-ascii".to_string(),
        28591..=28606 => format!("iso-8859-{}", codepage - 28590),
        _ => return None,
    };
    Encoding::for_label(label.as_bytes())
}

fn missing_rules(rv: &RawVar, is_string: bool) -> MissingRules {
    let v = &rv.missing;
    match rv.n_missing {
        0 => MissingRules::None,
        -2 if v.len() >= 2 => MissingRules::Range(v[0], v[1]),
        -3 if v.len() >= 3 => MissingRules::RangePlus {
            lo: v[0],
            hi: v[1],
            discrete: v[2],
        },
        n if n > 0 && is_string => MissingRules::Strings(
            v.iter()
                .map(|bits| decode(&bits.to_le_bytes(), WINDOWS_1252))
                .collect(),
        ),
        n if n > 0 => {
            if v.len() == 1 {
                MissingRules::One(v[0])
            } else {
                MissingRules::None
            }
        }
        _ => MissingRules::None,
    }
}

/// Number of 8-byte data elements a logical variable occupies.
pub fn data_elements(var: &Variable) -> usize {
    match var.var_type {
        VarType::Numeric => 1,
        VarType::String(w) => (w as usize).div_ceil(8),
    }
}
