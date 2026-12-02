//! Reader and writer for SPSS portable files (`.por`).
//!
//! Portable files are ASCII (in practice) and encode numbers in base 30.
//! Lines are 80 characters wide, padded with spaces; newlines are not
//! significant.

use std::path::Path;

use encoding_rs::WINDOWS_1252;
use stubhead_core::{
    Alignment, Column, ColumnValues, Dataset, Dictionary, Error, Format, Measure, MissingRules,
    Result, Value, ValueLabelSet, VarType, Variable,
};

use crate::write::short_names;

const MAX_POR_WIDTH: usize = 255;
const MAX_POR_STREAM: usize = 128 * 1024 * 1024;

type LabelGroups = Vec<(Vec<String>, Vec<(Value, String)>)>;

/// Read a portable file from memory.
pub(crate) fn read_por(data: &[u8]) -> Result<Dataset> {
    let stream = reconstruct_lines(data)?;
    if stream.len() < 464 {
        return Err(Error::format(0, "portable file is too short"));
    }
    if &stream[456..464] != b"SPSSPORT" {
        return Err(Error::format(
            456,
            "portable file is not ASCII-encoded (unsupported character set)",
        ));
    }
    // Vanity block 1 bytes 20..40 (stream offsets 60..80) carry the file label.
    let file_label = decode_bytes(&stream[60..80]);
    let mut r = PorReader {
        data: &stream,
        pos: 464,
    };

    let _version = r.peek().unwrap_or(b'A');
    r.pos += 1;
    let _date = r.read_string()?;
    let _time = r.read_string()?;

    let mut weight_name: Option<String> = None;
    let mut variables: Vec<Variable> = Vec::new();
    let mut value_labels: LabelGroups = Vec::new();
    let mut documents: Vec<String> = Vec::new();

    loop {
        let Some(tag) = r.peek() else {
            return Err(Error::format(
                r.pos as u64,
                "portable file ends in the dictionary",
            ));
        };
        match tag {
            b'1' | b'2' | b'3' => {
                r.pos += 1;
                let _ = r.read_string()?;
            }
            b'4' => {
                r.pos += 1;
                let n = r.read_int()?;
                if n < 0 || n as usize > 1_000_000 {
                    return Err(Error::format(r.pos as u64, "invalid variable count"));
                }
            }
            b'5' => {
                r.pos += 1;
                let _ = r.read_int()?;
            }
            b'6' => {
                r.pos += 1;
                weight_name = Some(decode_bytes(&r.read_string()?));
            }
            b'7' => {
                r.pos += 1;
                let mut var = read_variable(&mut r)?;
                let mut missing_num: Vec<f64> = Vec::new();
                let mut missing_str: Vec<String> = Vec::new();
                let mut range: Option<(f64, f64)> = None;
                while let Some(next) = r.peek() {
                    match next {
                        b'8' => {
                            r.pos += 1;
                            if var.is_numeric() {
                                missing_num.push(r.read_float()?);
                            } else {
                                let raw = r.read_string()?;
                                missing_str.push(decode_bytes(&raw));
                            }
                        }
                        b'9' => {
                            r.pos += 1;
                            let hi = r.read_float()?;
                            range = Some((crate::SPSS_LOWEST, hi));
                        }
                        b'A' => {
                            r.pos += 1;
                            let lo = r.read_float()?;
                            range = Some((lo, crate::SPSS_HIGHEST));
                        }
                        b'B' => {
                            r.pos += 1;
                            let lo = r.read_float()?;
                            let hi = r.read_float()?;
                            range = Some((lo, hi));
                        }
                        b'C' => {
                            r.pos += 1;
                            var.label = decode_bytes(&r.read_string()?);
                        }
                        _ => break,
                    }
                }
                if var.is_numeric() {
                    var.missing = match (range, missing_num.as_slice()) {
                        (Some((lo, hi)), [d, ..]) => MissingRules::RangePlus {
                            lo,
                            hi,
                            discrete: *d,
                        },
                        (Some((lo, hi)), []) => MissingRules::Range(lo, hi),
                        (None, [one]) => MissingRules::One(*one),
                        (None, []) => MissingRules::None,
                        (None, many) => MissingRules::Discrete(many.to_vec()),
                    };
                } else if !missing_str.is_empty() {
                    var.missing = MissingRules::Strings(missing_str);
                }
                if variables
                    .iter()
                    .any(|existing| existing.name.eq_ignore_ascii_case(&var.name))
                {
                    let mut n = 1u32;
                    loop {
                        let suffix = format!("_{n}");
                        let stem: String = var
                            .name
                            .chars()
                            .take(8usize.saturating_sub(suffix.len()))
                            .collect();
                        let candidate = format!("{stem}{suffix}");
                        if !variables
                            .iter()
                            .any(|v| v.name.eq_ignore_ascii_case(&candidate))
                        {
                            var.name = candidate;
                            break;
                        }
                        n += 1;
                    }
                }
                variables.push(var);
            }
            b'D' => {
                r.pos += 1;
                let n_vars = r.read_int()?.max(0) as usize;
                let mut names = Vec::new();
                for _ in 0..n_vars.min(1_000_000) {
                    names.push(decode_bytes(&r.read_string()?));
                }
                let is_string = names
                    .iter()
                    .find_map(|name| variables.iter().find(|v| v.name.eq_ignore_ascii_case(name)))
                    .map(|v| !v.is_numeric())
                    .unwrap_or(false);
                let n_labels = r.read_int()?.max(0) as usize;
                let mut labels = Vec::new();
                for _ in 0..n_labels.min(1_000_000) {
                    let value = if is_string {
                        Value::Str(decode_bytes(&r.read_string()?))
                    } else {
                        Value::Num(r.read_float()?)
                    };
                    let label = decode_bytes(&r.read_string()?);
                    labels.push((value, label));
                }
                value_labels.push((names, labels));
            }
            b'E' => {
                r.pos += 1;
                let n = r.read_int()?.max(0) as usize;
                for _ in 0..n.min(1_000_000) {
                    documents.push(decode_bytes(&r.read_string()?));
                }
            }
            b'F' => {
                r.pos += 1;
                break;
            }
            b'Z' => break,
            other => {
                return Err(Error::format(
                    r.pos as u64,
                    format!("unexpected portable tag {:?}", other as char),
                ));
            }
        }
    }

    // Attach value labels.
    for (names, labels) in &value_labels {
        for name in names {
            let var = variables
                .iter_mut()
                .find(|v| v.name.eq_ignore_ascii_case(name));
            let Some(var) = var else { continue };
            let mut set = ValueLabelSet::default();
            for (value, label) in labels {
                match value {
                    Value::Num(n) if var.is_numeric() => {
                        set.labels.push((Value::Num(*n), label.clone()))
                    }
                    Value::Str(s) if !var.is_numeric() => {
                        set.labels.push((Value::Str(s.clone()), label.clone()))
                    }
                    _ => {}
                }
            }
            var.value_labels = Some(set);
        }
    }

    // Data section.
    let mut columns: Vec<Column> = variables
        .iter()
        .map(|v| Column {
            values: match v.var_type {
                VarType::Numeric => ColumnValues::Num(Vec::new()),
                VarType::String(_) => ColumnValues::Str(Vec::new()),
            },
        })
        .collect();
    let mut cases = 0usize;
    if !variables.is_empty() {
        while let Some(next) = r.peek() {
            if next == b'Z' {
                break;
            }
            if next == b' ' || next == b'\0' {
                r.pos += 1;
                continue;
            }
            let mut row_present = true;
            for (idx, var) in variables.iter().enumerate() {
                if var.is_numeric() {
                    match r.peek() {
                        Some(b'Z') | None => {
                            row_present = false;
                            break;
                        }
                        _ => {}
                    }
                    let value = r.read_float()?;
                    if let ColumnValues::Num(col) = &mut columns[idx].values {
                        col.push(value);
                    }
                } else {
                    match r.peek() {
                        Some(b'Z') | None => {
                            row_present = false;
                            break;
                        }
                        _ => {}
                    }
                    let raw = r.read_string()?;
                    let text = decode_bytes(&raw);
                    if let ColumnValues::Str(col) = &mut columns[idx].values {
                        col.push(Some(text));
                    }
                }
            }
            if !row_present {
                break;
            }
            cases += 1;
        }
    }

    let weight = weight_name.and_then(|name| {
        variables
            .iter()
            .position(|v| v.name.eq_ignore_ascii_case(&name))
    });
    let dict = Dictionary {
        vars: variables,
        n_cases: cases,
        weight,
        filter: None,
        split: Vec::new(),
        encoding: "windows-1252".to_string(),
        file_label,
        documents,
        created_seconds: None,
        mrsets: Vec::new(),
    };
    Ok(Dataset {
        dict,
        columns,
        deleted: Vec::new(),
    })
}

fn read_variable(r: &mut PorReader<'_>) -> Result<Variable> {
    let width = r.read_int()?;
    if !(0..=MAX_POR_WIDTH as i64).contains(&width) {
        return Err(Error::format(
            r.pos as u64,
            "portable variable width out of range",
        ));
    }
    let name = decode_bytes(&r.read_string()?);
    let print = read_format(r)?;
    let write = read_format(r)?;
    let var_type = if width == 0 {
        VarType::Numeric
    } else {
        VarType::String(width as u32)
    };
    let mut var = Variable::new(name, var_type);
    var.print_format = print;
    var.write_format = write;
    if var.is_numeric() {
        if var.print_format.is_string() {
            var.print_format = Format::f8_2();
        }
        if var.write_format.is_string() {
            var.write_format = var.print_format;
        }
        var.display_width = var.print_format.width.max(1) as u16;
    } else {
        var.print_format = Format::a(width as u8);
        var.write_format = var.print_format;
        var.display_width = width as u16;
    }
    var.measure = Measure::Unknown;
    var.alignment = Alignment::Unknown;
    Ok(var)
}

fn read_format(r: &mut PorReader<'_>) -> Result<Format> {
    let kind = r.read_int()?.clamp(0, 255) as u8;
    let width = r.read_int()?.clamp(0, 255) as u8;
    let decimals = r.read_int()?.clamp(0, 255) as u8;
    Ok(Format::from_io(kind, width, decimals).unwrap_or_else(|_| {
        if kind == 1 {
            Format::a(width.max(1))
        } else {
            Format::f8_2()
        }
    }))
}

fn decode_bytes(bytes: &[u8]) -> String {
    crate::decode(bytes, WINDOWS_1252)
}

/// Expands 80-column lines: drops CR, pads short lines with spaces.
fn reconstruct_lines(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len().min(1 << 20));
    let mut col = 0usize;
    for &b in data {
        match b {
            b'\r' => {}
            b'\n' => {
                if col < 80 {
                    let pad = 80 - col;
                    if out.len() + pad > MAX_POR_STREAM {
                        return Err(Error::format(
                            out.len() as u64,
                            "portable file exceeds supported size",
                        ));
                    }
                    out.extend(std::iter::repeat_n(b' ', pad));
                }
                col = 0;
            }
            _ => {
                if out.len() >= MAX_POR_STREAM {
                    return Err(Error::format(
                        out.len() as u64,
                        "portable file exceeds supported size",
                    ));
                }
                out.push(b);
                col += 1;
            }
        }
    }
    Ok(out)
}

struct PorReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl PorReader<'_> {
    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn skip_spaces(&mut self) {
        while self.data.get(self.pos) == Some(&b' ') {
            self.pos += 1;
        }
    }

    fn read_string(&mut self) -> Result<Vec<u8>> {
        let n = self.read_int()?;
        if n < 0 || n as usize > self.data.len().saturating_sub(self.pos) {
            return Err(Error::format(
                self.pos as u64,
                "portable string length out of range",
            ));
        }
        let n = n as usize;
        let bytes = self.data[self.pos..self.pos + n].to_vec();
        self.pos += n;
        Ok(bytes)
    }

    fn read_int(&mut self) -> Result<i64> {
        let value = self.read_number()?;
        if value.is_nan() || !value.is_finite() {
            return Err(Error::format(
                self.pos as u64,
                "portable integer is missing or invalid",
            ));
        }
        if value.fract() != 0.0 || value.abs() > 9.0e15 {
            return Err(Error::format(
                self.pos as u64,
                "portable integer is out of range",
            ));
        }
        Ok(value as i64)
    }

    fn read_float(&mut self) -> Result<f64> {
        self.read_number()
    }

    /// Parses a base-30 integer or floating-point field, including "*." for
    /// missing and a trailing signed base-30 exponent.
    fn read_number(&mut self) -> Result<f64> {
        self.skip_spaces();
        let start = self.pos;
        if self.peek() == Some(b'*') {
            self.pos += 1;
            if self.pos < self.data.len() {
                self.pos += 1;
            }
            if self.peek() == Some(b'/') {
                self.pos += 1;
            }
            return Ok(f64::NAN);
        }
        let mut negative = false;
        if let Some(sign @ (b'+' | b'-')) = self.peek() {
            negative = sign == b'-';
            self.pos += 1;
        }
        let mut value = 0.0f64;
        let mut saw_digit = false;
        while let Some(d) = self.digit() {
            value = value * 30.0 + d as f64;
            saw_digit = true;
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let mut scale = 1.0 / 30.0;
            while let Some(d) = self.digit() {
                value += d as f64 * scale;
                scale /= 30.0;
                saw_digit = true;
                self.pos += 1;
            }
        }
        if !saw_digit {
            return Err(Error::format(start as u64, "malformed portable number"));
        }
        if let Some(sign @ (b'+' | b'-')) = self.peek() {
            self.pos += 1;
            let mut exp = 0i32;
            let mut saw = false;
            while let Some(d) = self.digit() {
                exp = exp.saturating_mul(30).saturating_add(d as i32);
                saw = true;
                self.pos += 1;
            }
            if !saw {
                return Err(Error::format(start as u64, "malformed portable exponent"));
            }
            if sign == b'-' {
                exp = -exp;
            }
            let clamped = exp.clamp(-400, 400);
            let half = clamped / 2;
            value = value * 30f64.powi(half) * 30f64.powi(clamped - half);
        }
        if self.peek() == Some(b'/') {
            self.pos += 1;
        }
        Ok(if negative { -value } else { value })
    }

    fn digit(&self) -> Option<u32> {
        match self.data.get(self.pos) {
            Some(b'0'..=b'9') => Some((self.data[self.pos] - b'0') as u32),
            Some(b'A'..=b'T') => Some((self.data[self.pos] - b'A') as u32 + 10),
            Some(b'a'..=b't') => Some((self.data[self.pos] - b'a') as u32 + 10),
            _ => None,
        }
    }
}

/// Write a portable file to memory.
pub fn write_por(ds: &Dataset) -> Result<Vec<u8>> {
    validate(ds)?;
    let names = short_names(ds);
    let mut w = PorWriter::new();
    w.header(&ds.dict.file_label);
    w.version();
    w.tag(b'3');
    w.string(concat!("stubhead-", env!("CARGO_PKG_VERSION")).as_bytes());
    if let Some(weight) = ds.dict.weight {
        w.tag(b'6');
        w.string(names[weight].as_bytes());
    }
    w.tag(b'4');
    w.int(ds.dict.vars.len() as i64);
    w.tag(b'5');
    w.int(20);

    for (idx, var) in ds.dict.vars.iter().enumerate() {
        let width = match var.var_type {
            VarType::Numeric => 0usize,
            VarType::String(w) => (w as usize).min(MAX_POR_WIDTH),
        };
        w.tag(b'7');
        w.int(width as i64);
        w.string(names[idx].as_bytes());
        write_format(&mut w, var.print_format, width);
        write_format(&mut w, var.write_format, width);
        write_missing(&mut w, var, width);
        if !var.label.is_empty() {
            w.tag(b'C');
            w.string(&por_bytes(&var.label));
        }
    }

    for (idx, var) in ds.dict.vars.iter().enumerate() {
        let Some(set) = &var.value_labels else {
            continue;
        };
        if set.labels.is_empty() {
            continue;
        }
        let width = match var.var_type {
            VarType::Numeric => 0usize,
            VarType::String(w) => (w as usize).min(MAX_POR_WIDTH),
        };
        w.tag(b'D');
        w.int(1);
        w.string(names[idx].as_bytes());
        w.int(set.labels.len() as i64);
        for (value, label) in &set.labels {
            match value {
                Value::Num(n) => w.float(*n),
                Value::Str(s) => w.value_string(&por_bytes(s), width),
            }
            w.string(&por_bytes(label));
        }
    }

    if !ds.dict.documents.is_empty() {
        w.tag(b'E');
        w.int(ds.dict.documents.len() as i64);
        for line in &ds.dict.documents {
            w.string(&por_bytes(line));
        }
    }

    w.tag(b'F');
    for case in 0..ds.n_cases() {
        for (idx, var) in ds.dict.vars.iter().enumerate() {
            let width = match var.var_type {
                VarType::Numeric => 0usize,
                VarType::String(w) => (w as usize).min(MAX_POR_WIDTH),
            };
            match &ds.columns[idx].values {
                ColumnValues::Num(values) => {
                    w.float(values.get(case).copied().unwrap_or(f64::NAN));
                }
                ColumnValues::Str(values) => {
                    let text = values.get(case).and_then(|v| v.as_deref()).unwrap_or("");
                    w.value_string(&por_bytes(text), width);
                }
            }
        }
    }
    w.finish();
    Ok(w.out)
}

/// Write a portable file to disk.
pub fn write_por_path(path: impl AsRef<Path>, ds: &Dataset) -> Result<()> {
    let path = path.as_ref();
    let bytes = write_por(ds)?;
    std::fs::write(path, bytes).map_err(|source| Error::Io {
        context: path.display().to_string(),
        source,
    })
}

fn validate(ds: &Dataset) -> Result<()> {
    if ds.columns.len() != ds.dict.vars.len() {
        return Err(Error::semantic(
            "dataset columns do not match its variables",
        ));
    }
    for (idx, var) in ds.dict.vars.iter().enumerate() {
        if ds.columns[idx].values.len() != ds.dict.n_cases {
            return Err(Error::semantic(format!(
                "column {} has the wrong number of values",
                var.name
            )));
        }
    }
    Ok(())
}

fn write_format(w: &mut PorWriter, fmt: Format, width: usize) {
    if fmt.is_string() {
        let w_width = (fmt.width as usize).max(1).min(width.max(1));
        w.int(1);
        w.int(w_width as i64);
        w.int(0);
    } else {
        w.int(fmt.to_io() as i64);
        w.int(fmt.width as i64);
        w.int(fmt.decimals as i64);
    }
}

fn write_missing(w: &mut PorWriter, var: &Variable, width: usize) {
    match &var.missing {
        MissingRules::None => {}
        MissingRules::One(v) => {
            w.tag(b'8');
            w.float(*v);
        }
        MissingRules::Discrete(values) => {
            for v in values.iter().take(3) {
                w.tag(b'8');
                w.float(*v);
            }
        }
        MissingRules::Range(lo, hi) => {
            if crate::is_lowest(*lo) {
                w.tag(b'9');
                w.float(*hi);
            } else if crate::is_highest(*hi) {
                w.tag(b'A');
                w.float(*lo);
            } else {
                w.tag(b'B');
                w.float(*lo);
                w.float(*hi);
            }
        }
        MissingRules::RangePlus { lo, hi, discrete } => {
            if crate::is_lowest(*lo) {
                w.tag(b'9');
                w.float(*hi);
            } else if crate::is_highest(*hi) {
                w.tag(b'A');
                w.float(*lo);
            } else {
                w.tag(b'B');
                w.float(*lo);
                w.float(*hi);
            }
            w.tag(b'8');
            w.float(*discrete);
        }
        MissingRules::Strings(values) => {
            for value in values.iter().take(3) {
                w.tag(b'8');
                w.value_string(&por_bytes(value), width.clamp(1, 8));
            }
        }
    }
}

/// Writes portable fields wrapped at 80 columns.
struct PorWriter {
    out: Vec<u8>,
    col: usize,
}

impl PorWriter {
    fn new() -> Self {
        PorWriter {
            out: Vec::with_capacity(4096),
            col: 0,
        }
    }

    fn raw(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.out.push(b);
            self.col += 1;
            if self.col == 80 {
                self.out.extend_from_slice(b"\r\n");
                self.col = 0;
            }
        }
    }

    fn tag(&mut self, tag: u8) {
        self.raw(&[tag]);
    }

    fn int(&mut self, value: i64) {
        self.raw(format_int(value).as_bytes());
        self.raw(b"/");
    }

    fn float(&mut self, value: f64) {
        self.raw(format_float(value).as_bytes());
        if !value.is_nan() {
            self.raw(b"/");
        }
    }

    fn string(&mut self, bytes: &[u8]) {
        self.int(bytes.len() as i64);
        self.raw(bytes);
    }

    fn value_string(&mut self, bytes: &[u8], width: usize) {
        let width = width.min(MAX_POR_WIDTH);
        self.int(width as i64);
        self.raw(&pad_bytes(bytes, width));
    }

    fn header(&mut self, file_label: &str) {
        self.raw(b"ASCII SPSS PORT FILE                    ");
        self.raw(b"ASCII SPSS PORT FILE");
        self.raw(&pad_bytes(&por_bytes(file_label), 20));
        for _ in 0..3 {
            self.raw(b"ASCII SPSS PORT FILE                    ");
        }
        self.raw(PORTABLE_TO_ASCII.as_bytes());
        self.raw(b"SPSSPORT");
    }

    fn version(&mut self) {
        self.raw(b"A");
        self.string(b"20000101");
        self.string(b"000000");
        self.raw(b"1");
        self.string(b"stubhead");
    }

    fn finish(&mut self) {
        let pad = 80 - self.col;
        let z = vec![b'Z'; pad];
        self.raw(&z);
    }
}

fn por_bytes(text: &str) -> Vec<u8> {
    crate::encode(text, WINDOWS_1252)
}

fn pad_bytes(bytes: &[u8], width: usize) -> Vec<u8> {
    let mut out = vec![b' '; width];
    let n = bytes.len().min(width);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

fn digit(n: u32) -> u8 {
    if n < 10 {
        b'0' + n as u8
    } else {
        b'A' + (n - 10) as u8
    }
}

fn format_uint(mut value: u128) -> String {
    if value == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(digit((value % 30) as u32));
        value /= 30;
    }
    digits.reverse();
    String::from_utf8(digits).unwrap_or_default()
}

fn format_int(value: i64) -> String {
    if value < 0 {
        format!("-{}", format_uint(value.unsigned_abs() as u128))
    } else {
        format_uint(value as u128)
    }
}

fn format_float(value: f64) -> String {
    if value.is_nan() {
        return "*.".to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    if !value.is_finite() {
        return "*.".to_string();
    }
    let negative = value < 0.0;
    let abs = value.abs();
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if (1e-6..1e12).contains(&abs) {
        let int_part = abs.trunc() as u128;
        let mut frac = abs - int_part as f64;
        let mut frac_digits = String::new();
        for _ in 0..20 {
            frac *= 30.0;
            let d = frac.floor();
            frac -= d;
            if frac == 0.0 && d == 0.0 && !frac_digits.is_empty() {
                break;
            }
            frac_digits.push(digit(d as u32) as char);
            if frac == 0.0 {
                break;
            }
        }
        while frac_digits.ends_with('0') {
            frac_digits.pop();
        }
        out.push_str(&format_uint(int_part));
        if !frac_digits.is_empty() {
            out.push('.');
            out.push_str(&frac_digits);
        }
        return out;
    }
    // Scientific notation: one integer trig followed by fraction trigs and a
    // signed base-30 exponent. Split large exponents to avoid intermediate
    // underflow/overflow of 30^exp near subnormal/MAX boundaries.
    let mut exp = (abs.ln() / 30f64.ln()).floor() as i32;
    let half = exp / 2;
    let mut mantissa = (abs / 30f64.powi(half)) / 30f64.powi(exp - half);
    while mantissa >= 30.0 {
        mantissa /= 30.0;
        exp += 1;
    }
    while mantissa > 0.0 && mantissa < 1.0 {
        mantissa *= 30.0;
        exp -= 1;
    }
    let int_part = (mantissa.trunc() as u32).min(29);
    let mut frac = (mantissa - int_part as f64).clamp(0.0, 1.0);
    let mut text = String::new();
    text.push(digit(int_part) as char);
    let mut frac_digits = String::new();
    for _ in 0..20 {
        frac *= 30.0;
        let d = (frac.floor() as u32).min(29);
        frac = (frac - d as f64).max(0.0);
        frac_digits.push(digit(d) as char);
        if frac == 0.0 {
            break;
        }
    }
    while frac_digits.ends_with('0') {
        frac_digits.pop();
    }
    if !frac_digits.is_empty() {
        text.push('.');
        text.push_str(&frac_digits);
    }
    if exp < 0 {
        text.push_str(&format_int(exp as i64));
    } else {
        text.push('+');
        text.push_str(&format_uint(exp as u128));
    }
    out.push_str(&text);
    out
}

/// The portable character set translation table (PSPP's `spss2ascii`).
const PORTABLE_TO_ASCII: &str = concat!(
    "0000000000000000000000000000000000000000000000000000000000000000",
    "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz .",
    "<(+|&[]!$*);^-/|,%_>?`:#@'=\"000000~-0000123456789000-()0{}\\00000",
    "0000000000000000000000000000000000000000000000000000000000000000",
);

#[cfg(test)]
mod tests {
    use super::*;
    use stubhead_core::{Column, ColumnValues, Dataset, Dictionary};

    fn sample() -> Dataset {
        let mut ds = Dataset::default();
        let mut a = Variable::new("alpha", VarType::Numeric);
        a.label = "First".into();
        a.missing = MissingRules::Range(1.0, 3.0);
        a.value_labels = Some(ValueLabelSet {
            labels: vec![(Value::Num(1.0), "one".into())],
        });
        let mut b = Variable::new("beta", VarType::String(8));
        b.missing = MissingRules::Strings(vec!["NA".into()]);
        ds.dict = Dictionary {
            vars: vec![a, b],
            n_cases: 4,
            weight: Some(0),
            documents: vec!["doc".into()],
            ..Default::default()
        };
        ds.columns = vec![
            Column {
                values: ColumnValues::Num(vec![1.0, -2.5, f64::NAN, 1e-9]),
            },
            Column {
                values: ColumnValues::Str(vec![
                    Some("café".into()),
                    Some("".into()),
                    None,
                    Some("NA".into()),
                ]),
            },
        ];
        ds
    }

    #[test]
    fn portable_table_has_256_bytes() {
        assert_eq!(PORTABLE_TO_ASCII.len(), 256);
        // Position 151 must map '#' (not duplicate '$').
        assert_eq!(PORTABLE_TO_ASCII.as_bytes()[151], b'#');
    }

    #[test]
    fn portable_roundtrip() {
        let mut ds = sample();
        ds.dict.file_label = "Portable Label #1".into();
        let bytes = write_por(&ds).unwrap();
        assert!(crate::looks_por(&bytes));
        let back = read_por(&bytes).unwrap();
        assert_eq!(back.dict.file_label, "Portable Label #1");
        assert_eq!(back.dict.vars.len(), 2);
        assert_eq!(back.dict.vars[0].name, "ALPHA");
        assert_eq!(back.dict.vars[0].measure, Measure::Unknown);
        assert_eq!(back.dict.vars[0].alignment, Alignment::Unknown);
        assert_eq!(back.dict.vars[1].display_width, 8);
        assert_eq!(back.dict.n_cases, 4);
        assert_eq!(back.num_column(0).unwrap()[1], -2.5);
        assert!(back.num_column(0).unwrap()[2].is_nan());
        assert!((back.num_column(0).unwrap()[3] - 1e-9).abs() < 1e-18);
        assert_eq!(back.str_column(1).unwrap()[0].as_deref(), Some("café"));
        assert_eq!(back.dict.weight, Some(0));
        assert_eq!(back.dict.documents, vec!["doc".to_string()]);
    }

    #[test]
    fn portable_open_ended_range_plus_roundtrips() {
        let mut ds = Dataset::default();
        let mut a = Variable::new("LOPLUS", VarType::Numeric);
        a.missing = MissingRules::RangePlus {
            lo: crate::SPSS_LOWEST,
            hi: -1.0,
            discrete: 99.0,
        };
        let mut b = Variable::new("HIPLUS", VarType::Numeric);
        b.missing = MissingRules::RangePlus {
            lo: 90.0,
            hi: crate::SPSS_HIGHEST,
            discrete: -9.0,
        };
        ds.dict = Dictionary {
            vars: vec![a, b],
            n_cases: 2,
            file_label: "Open RangePlus".into(),
            ..Default::default()
        };
        ds.columns = vec![
            Column {
                values: ColumnValues::Num(vec![-5.0, 99.0]),
            },
            Column {
                values: ColumnValues::Num(vec![95.0, -9.0]),
            },
        ];
        let bytes = write_por(&ds).unwrap();
        let back = read_por(&bytes).unwrap();
        assert_eq!(back.dict.file_label, "Open RangePlus");
        match &back.dict.vars[0].missing {
            MissingRules::RangePlus { lo, hi, discrete } => {
                assert!(crate::is_lowest(*lo));
                assert_eq!(*hi, -1.0);
                assert_eq!(*discrete, 99.0);
            }
            other => panic!("unexpected: {other:?}"),
        }
        match &back.dict.vars[1].missing {
            MissingRules::RangePlus { lo, hi, discrete } => {
                assert_eq!(*lo, 90.0);
                assert!(crate::is_highest(*hi));
                assert_eq!(*discrete, -9.0);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn float_formatting_roundtrips_typical_values() {
        for value in [
            0.0,
            -0.0,
            1.0,
            -1.0,
            0.1,
            -123.456,
            1e-9,
            1e20,
            30.0f64.powi(10),
            30.0f64.powi(-10),
            std::f64::consts::PI,
            f64::MAX / 2.0,
            1e-300,
            2.2250738585072014e-308,
        ] {
            let text = format!("{}/", format_float(value));
            assert!(
                text.bytes().all(|b| matches!(
                    b,
                    b'0'..=b'9' | b'A'..=b'T' | b'.' | b'+' | b'-' | b'/'
                )),
                "invalid base-30 char in {text} for {value}"
            );
            let mut r = PorReader {
                data: text.as_bytes(),
                pos: 0,
            };
            let parsed = r.read_float().unwrap();
            if value == 0.0 {
                assert_eq!(parsed, 0.0);
            } else {
                assert!(
                    (parsed - value).abs() <= value.abs() * 1e-12,
                    "{value} -> {text} -> {parsed}"
                );
            }
        }
    }
}
