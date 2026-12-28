//! Reader and writer for SPSS data files: system files (`.sav`, `.zsav`) and
//! portable files (`.por`).
//!
//! The system-file reader follows the published System File Format (PSPP
//! developer manual, chapter "System File Format") and IBM's data-file format
//! documentation. It supports uncompressed, bytecode-compressed and
//! ZLIB-compressed data, long variable names, very long strings, value labels
//! (including long-string labels), missing values, documents, display
//! parameters, big-endian files and character encodings.
//!
//! The writer emits `$FL2` files (uncompressed or bytecode-compressed) and
//! `$FL3` files (bytecode compressed inside independent zlib streams).

use std::collections::VecDeque;
use std::path::Path;

use encoding_rs::{Encoding, WINDOWS_1252};
use stubhead_core::{
    Alignment, Column, ColumnValues, Dataset, Dictionary, Error, Format, Measure, MissingRules,
    Result, Value, ValueLabelSet, VarType, Variable,
};

mod por;
mod write;

pub use por::{write_por, write_por_path};
pub use write::{Compression, write_bytes, write_bytes_with, write_path};

/// Byte order of a system file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Endian {
    Little,
    Big,
}

impl Endian {
    pub(crate) fn u32(self, b: &[u8]) -> u32 {
        let a = [b[0], b[1], b[2], b[3]];
        match self {
            Endian::Little => u32::from_le_bytes(a),
            Endian::Big => u32::from_be_bytes(a),
        }
    }
    pub(crate) fn i32(self, b: &[u8]) -> i32 {
        self.u32(b) as i32
    }
    pub(crate) fn i64(self, b: &[u8]) -> i64 {
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        match self {
            Endian::Little => i64::from_le_bytes(a),
            Endian::Big => i64::from_be_bytes(a),
        }
    }
    pub(crate) fn f64(self, b: &[u8]) -> f64 {
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        match self {
            Endian::Little => f64::from_le_bytes(a),
            Endian::Big => f64::from_be_bytes(a),
        }
    }
}

pub(crate) struct FileReader<'a> {
    data: &'a [u8],
    pos: usize,
    endian: Endian,
}

impl<'a> FileReader<'a> {
    pub(crate) fn new(data: &'a [u8], pos: usize, endian: Endian) -> Self {
        FileReader { data, pos, endian }
    }
    pub(crate) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.remaining() < n {
            return Err(Error::format(
                self.pos as u64,
                format!(
                    "unexpected end of file (wanted {n} bytes, {} left)",
                    self.remaining()
                ),
            ));
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub(crate) fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    pub(crate) fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(self.endian.u32(b))
    }
    pub(crate) fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }
    pub(crate) fn f64(&mut self) -> Result<f64> {
        let b = self.take(8)?;
        Ok(self.endian.f64(b))
    }
}

pub(crate) fn detect_endian(data: &[u8]) -> Result<Endian> {
    if data.len() < 176 {
        return Err(Error::format(0, "file too short for a system file header"));
    }
    let layout = &data[64..68];
    let le = u32::from_le_bytes([layout[0], layout[1], layout[2], layout[3]]);
    let be = u32::from_be_bytes([layout[0], layout[1], layout[2], layout[3]]);
    if le == 2 || le == 3 || le == 1 {
        Ok(Endian::Little)
    } else if be == 2 || be == 3 || be == 1 {
        Ok(Endian::Big)
    } else if f64::from_le_bytes(data[80..88].try_into().unwrap()) == 100.0 {
        Ok(Endian::Little)
    } else {
        Ok(Endian::Big)
    }
}

/// Decode bytes in `enc`, dropping the trailing space/NUL padding SPSS uses.
pub(crate) fn decode(bytes: &[u8], enc: &'static Encoding) -> String {
    let (cow, _, _) = enc.decode(bytes);
    let mut s = cow.into_owned();
    while s.ends_with(' ') || s.ends_with('\0') {
        s.pop();
    }
    // ReadStat drops an incomplete multi-byte sequence at the end of a field
    // (some writers truncate UTF-8 labels mid-character); match that.
    while s.ends_with('\u{FFFD}') {
        s.pop();
    }
    s
}

/// Compares two short-name keys, ignoring ASCII case and trailing padding.
fn key_eq(a: &[u8], b: &[u8]) -> bool {
    let trim = |x: &[u8]| {
        let mut end = x.len();
        while end > 0 && (x[end - 1] == b' ' || x[end - 1] == 0) {
            end -= 1;
        }
        x[..end].to_vec()
    };
    let a = trim(a);
    let b = trim(b);
    a.len() == b.len() && a.iter().zip(&b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}

/// Encode a string in `enc`, replacing unmappable characters.
pub(crate) fn encode(s: &str, enc: &'static Encoding) -> Vec<u8> {
    enc.encode(s).0.into_owned()
}

fn format_from_u32(value: u32) -> Format {
    let decimals = (value & 0xff) as u8;
    let width = ((value >> 8) & 0xff) as u8;
    let kind = ((value >> 16) & 0xff) as u8;
    Format::from_io(kind, width, decimals).unwrap_or_else(|_| {
        if kind == 1 {
            Format::a(width.max(1))
        } else {
            Format::f8_2()
        }
    })
}

fn parse_long_names_raw(bytes: &[u8], enc: &'static Encoding) -> Vec<(Vec<u8>, String)> {
    bytes
        .split(|&b| b == b'\t')
        .filter_map(|pair| {
            let eq = pair.iter().position(|&b| b == b'=')?;
            let key = pair[..eq].to_vec();
            let val = decode(&pair[eq + 1..], enc);
            (!key.is_empty() && !val.is_empty()).then_some((key, val))
        })
        .collect()
}

fn parse_vls_raw(bytes: &[u8]) -> Vec<(Vec<u8>, u32)> {
    let mut out = Vec::new();
    for chunk in bytes.split(|&b| b == 0 || b == b'\t') {
        let Some(eq) = chunk.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = chunk[..eq].to_vec();
        let digits: String = chunk[eq + 1..]
            .iter()
            .filter(|b| b.is_ascii_digit())
            .map(|&b| b as char)
            .collect();
        if key.is_empty() {
            continue;
        }
        if let Ok(width) = digits.parse::<u32>() {
            out.push((key, width));
        }
    }
    out
}

#[derive(Clone, Default)]
struct RawVar {
    var_type: i32,
    n_missing: i32,
    print: u32,
    write: u32,
    short_raw: [u8; 8],
    label: Vec<u8>,
    missing: Vec<[u8; 8]>,
}

#[derive(Default)]
struct RawLabels {
    values: Vec<[u8; 8]>,
    labels: Vec<Vec<u8>>,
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

/// One 8-byte unit of case data.
enum Unit {
    Bytes([u8; 8]),
    Missing,
}

/// Backing store for the bytecode reader.
enum OpsBuf<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
}

impl OpsBuf<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            OpsBuf::Borrowed(s) => s,
            OpsBuf::Owned(v) => v,
        }
    }
}

/// Bytecode-compressed data reader.
struct OpsReader<'a> {
    buf: OpsBuf<'a>,
    pos: usize,
    ops: VecDeque<u8>,
    lits: VecDeque<[u8; 8]>,
    ended: bool,
}

impl<'a> OpsReader<'a> {
    fn new(buf: OpsBuf<'a>) -> Self {
        OpsReader {
            buf,
            pos: 0,
            ops: VecDeque::new(),
            lits: VecDeque::new(),
            ended: false,
        }
    }

    fn refill(&mut self) -> bool {
        let data = self.buf.bytes();
        if self.pos >= data.len() {
            return false;
        }
        let end = (self.pos + 8).min(data.len());
        let block = &data[self.pos..end];
        self.pos = end;
        self.ops = block.iter().copied().collect();
        self.lits.clear();
        let n_literals = block.iter().filter(|&&b| b == 253).count();
        for _ in 0..n_literals {
            if self.pos + 8 > data.len() {
                break;
            }
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&data[self.pos..self.pos + 8]);
            self.pos += 8;
            self.lits.push_back(arr);
        }
        true
    }

    fn next(&mut self) -> Option<u8> {
        if self.ended {
            return None;
        }
        loop {
            if let Some(op) = self.ops.pop_front() {
                if op == 0 {
                    continue;
                }
                // 252 terminates compressed data.
                if op == 252 {
                    self.ended = true;
                    return None;
                }
                return Some(op);
            }
            if !self.refill() {
                return None;
            }
        }
    }
}

enum DataReader<'a> {
    Plain(&'a [u8], usize),
    Ops(Box<OpsReader<'a>>),
}

/// SPSS `LOWEST` sentinel (`-DBL_MAX` next representable double, `0xFFEFFFFFFFFFFFFE`).
pub(crate) const SPSS_LOWEST: f64 = f64::from_bits(0xFFEFFFFFFFFFFFFE);
/// SPSS `HIGHEST` sentinel (`DBL_MAX`, `0x7FEFFFFFFFFFFFFF`).
pub(crate) const SPSS_HIGHEST: f64 = f64::MAX;

pub(crate) fn is_lowest(value: f64) -> bool {
    (value.is_infinite() && value.is_sign_negative()) || value <= SPSS_LOWEST
}

pub(crate) fn is_highest(value: f64) -> bool {
    (value.is_infinite() && value.is_sign_positive()) || value >= SPSS_HIGHEST
}

/// The three double bit patterns SPSS reserves as system-missing sentinels.
#[derive(Clone, Copy)]
struct MissingPatterns {
    sysmis: u64,
    lowest: u64,
    highest: u64,
}

impl Default for MissingPatterns {
    fn default() -> Self {
        // -DBL_MAX, next representable value, DBL_MAX.
        MissingPatterns {
            sysmis: 0xFFEFFFFFFFFFFFFF,
            lowest: 0xFFEFFFFFFFFFFFFE,
            highest: 0x7FEFFFFFFFFFFFFF,
        }
    }
}

impl MissingPatterns {
    fn is_missing(self, value: f64) -> bool {
        value.is_nan() || {
            let bits = value.to_bits();
            bits == self.sysmis || bits == self.lowest || bits == self.highest
        }
    }
    fn sanitize(self, value: f64) -> f64 {
        if self.is_missing(value) {
            f64::NAN
        } else {
            value
        }
    }
}

impl DataReader<'_> {
    /// Next numeric value; `None` at end of data.
    fn next_num(&mut self, endian: Endian, bias: f64, patterns: MissingPatterns) -> Option<f64> {
        match self {
            DataReader::Plain(data, pos) => {
                if *pos + 8 > data.len() {
                    return None;
                }
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&data[*pos..*pos + 8]);
                *pos += 8;
                Some(patterns.sanitize(endian.f64(&arr)))
            }
            DataReader::Ops(ops) => match ops.next()? {
                253 => {
                    let lit = ops.lits.pop_front()?;
                    Some(patterns.sanitize(endian.f64(&lit)))
                }
                254 => Some(0.0),
                255 => Some(f64::NAN),
                op => Some(op as f64 - bias),
            },
        }
    }

    /// Next 8-byte string unit; `None` at end of data.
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

const ZBLOCK_SIZE: usize = 0x3ff000;
const MAX_DECOMPRESSED: usize = 256 * 1024 * 1024;

fn decompress_zlib(
    data: &[u8],
    start: usize,
    endian: Endian,
    max_decompressed: usize,
) -> Result<Vec<u8>> {
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    let limit = max_decompressed.min(MAX_DECOMPRESSED);

    let read_i64 = |off: usize| -> Result<i64> {
        if off.checked_add(8).is_none_or(|end| end > data.len()) {
            return Err(Error::format(off as u64, "zlib header out of range"));
        }
        Ok(endian.i64(&data[off..off + 8]))
    };
    let read_i32 = |off: usize| -> Result<i32> {
        if off.checked_add(4).is_none_or(|end| end > data.len()) {
            return Err(Error::format(off as u64, "zlib header out of range"));
        }
        Ok(endian.i32(&data[off..off + 4]))
    };

    let trailer_ofs = read_i64(start + 8)?;
    let trailer_len = read_i64(start + 16)?;
    if trailer_ofs < 0 || trailer_len < 24 {
        return Err(Error::format(
            start as u64,
            "zlib trailer header is invalid",
        ));
    }
    let trailer_ofs = trailer_ofs as usize;
    let trailer_len = trailer_len as usize;
    if trailer_ofs
        .checked_add(trailer_len)
        .is_none_or(|end| end > data.len())
    {
        return Err(Error::format(start as u64, "zlib trailer out of range"));
    }

    let n_blocks_hint = (trailer_len - 24) / 24;
    let n_blocks = read_i32(trailer_ofs + 20)?.max(0) as usize;
    let n_blocks = if n_blocks == n_blocks_hint {
        n_blocks
    } else {
        n_blocks_hint
    };
    if n_blocks == 0 {
        return Ok(Vec::new());
    }

    let mut blocks = Vec::with_capacity(n_blocks.min(4096));
    let mut total_compressed = 0usize;
    let mut total_uncompressed = 0usize;
    for block in 0..n_blocks {
        let desc = trailer_ofs + 24 + block * 24;
        if desc.checked_add(24).is_none_or(|end| end > data.len()) {
            return Err(Error::format(
                desc as u64,
                "zlib block descriptor out of range",
            ));
        }
        let compressed_ofs = read_i64(desc + 8)?;
        let uncompressed_size = read_i32(desc + 16)?;
        let compressed_size = read_i32(desc + 20)?;
        if compressed_ofs < 0 || compressed_size < 0 || uncompressed_size < 0 {
            return Err(Error::format(
                desc as u64,
                "zlib block descriptor is invalid",
            ));
        }
        let compressed_ofs = compressed_ofs as usize;
        let compressed_size = compressed_size as usize;
        let uncompressed_size = uncompressed_size as usize;
        if uncompressed_size > ZBLOCK_SIZE * 4 {
            return Err(Error::format(
                desc as u64,
                "zlib block claims an implausible size",
            ));
        }
        let Some(compressed_end) = compressed_ofs.checked_add(compressed_size) else {
            return Err(Error::format(desc as u64, "zlib block out of range"));
        };
        if compressed_end > data.len() {
            return Err(Error::format(desc as u64, "zlib block out of range"));
        }
        total_compressed = total_compressed.saturating_add(compressed_size);
        if total_compressed > data.len() {
            return Err(Error::format(
                desc as u64,
                "zlib block descriptors exceed file size",
            ));
        }
        total_uncompressed = total_uncompressed
            .checked_add(uncompressed_size)
            .ok_or_else(|| Error::format(desc as u64, "zlib data exceeds supported size"))?;
        if total_uncompressed > limit {
            return Err(Error::format(
                desc as u64,
                "zlib data exceeds supported size",
            ));
        }
        blocks.push((compressed_ofs, compressed_end, uncompressed_size));
    }

    // Reject aliased / overlapping compressed ranges (zlib block-reuse bombs).
    let mut ranges: Vec<(usize, usize)> = blocks
        .iter()
        .filter(|(s, e, _)| e > s)
        .map(|&(s, e, _)| (s, e))
        .collect();
    ranges.sort_unstable_by_key(|&(s, _)| s);
    for pair in ranges.windows(2) {
        if pair[1].0 < pair[0].1 {
            return Err(Error::format(
                pair[1].0 as u64,
                "zlib block descriptors overlap",
            ));
        }
    }

    let mut out = Vec::new();
    for (compressed_ofs, compressed_end, uncompressed_size) in blocks {
        if uncompressed_size == 0 {
            continue;
        }
        let decoder = ZlibDecoder::new(&data[compressed_ofs..compressed_end]);
        let mut chunk = Vec::with_capacity(uncompressed_size.min(1 << 20));
        decoder
            .take(uncompressed_size as u64 + 1)
            .read_to_end(&mut chunk)
            .map_err(|e| Error::format(compressed_ofs as u64, format!("zlib: {e}")))?;
        if chunk.len() != uncompressed_size {
            return Err(Error::format(
                compressed_ofs as u64,
                "zlib block length does not match its descriptor",
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Read a data file (`.sav`, `.zsav` or `.por`) from disk.
pub fn read_path(path: impl AsRef<Path>) -> Result<Dataset> {
    let data = std::fs::read(path.as_ref()).map_err(|source| Error::Io {
        context: path.as_ref().display().to_string(),
        source,
    })?;
    read_bytes(&data)
}

/// Read a data file (`.sav`, `.zsav` or `.por`) from memory.
pub fn read_bytes(data: &[u8]) -> Result<Dataset> {
    if looks_por(data) {
        return por::read_por(data);
    }
    read_sav(data)
}

fn looks_por(data: &[u8]) -> bool {
    data.starts_with(b"* SPSS PORT FILE")
        || data[..data.len().min(1024)]
            .windows(8)
            .any(|w| w == b"SPSSPORT")
}

/// Read an SPSS system file (`$FL2`/`$FL3`) from memory.
fn read_sav(data: &[u8]) -> Result<Dataset> {
    let endian = detect_endian(data)?;
    let mut r = FileReader::new(data, 0, endian);

    let magic = r.take(4)?;
    if magic != b"$FL2" && magic != b"$FL3" {
        return Err(Error::format(
            0,
            format!(
                "not an SPSS system file (magic {:?})",
                String::from_utf8_lossy(magic)
            ),
        ));
    }
    let _prod_name = String::from_utf8_lossy(r.take(60)?).trim_end().to_string();
    let _layout_code = r.i32()?;
    let _nominal_case_size = r.i32()?;
    let compression_header = r.i32()?;
    let weight_index = r.i32()?;
    let ncases = r.i32()?;
    let bias = r.f64()?;
    let _creation_date = r.take(9)?;
    let _creation_time = r.take(8)?;
    let file_label_raw = r.take(64)?.to_vec();
    r.skip(3)?;

    let mut compression = if magic == b"$FL3" { 2 } else { 0 };
    if compression_header != 0 {
        compression = compression_header;
    }

    let mut raw_vars: Vec<RawVar> = Vec::new();
    let mut long_names_raw: Option<Vec<u8>> = None;
    let mut vls_raw: Option<Vec<u8>> = None;
    let mut encoding_name_raw: Option<Vec<u8>> = None;
    let mut codepage: Option<i32> = None;
    let mut patterns = MissingPatterns::default();
    let mut documents: Vec<[u8; 80]> = Vec::new();
    let mut display: Vec<(i32, i32, i32)> = Vec::new();
    let mut labels: Vec<(Vec<u32>, RawLabels)> = Vec::new();
    // (name, [(value, label), ...])
    #[allow(clippy::type_complexity)]
    let mut long_labels: Vec<(Vec<u8>, Vec<(Vec<u8>, Vec<u8>)>)> = Vec::new();
    let mut long_missing: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
    let mut pending_labels: Option<RawLabels> = None;

    loop {
        let rec_pos = r.pos;
        let rec_type = r.i32()?;
        match rec_type {
            2 => {
                let var_type = r.i32()?;
                let has_label = r.i32()? != 0;
                let n_missing = r.i32()?;
                let print = r.u32()?;
                let write = r.u32()?;
                let mut short_raw = [0u8; 8];
                short_raw.copy_from_slice(r.take(8)?);
                let mut label = Vec::new();
                if has_label {
                    let len = r.i32()?.clamp(0, 1 << 20) as usize;
                    label = r.take(len)?.to_vec();
                    let padded = (len + 3) & !3;
                    r.skip(padded - len)?;
                }
                let mut missing = Vec::new();
                let n = n_missing.unsigned_abs() as usize;
                for _ in 0..n {
                    let mut arr = [0u8; 8];
                    arr.copy_from_slice(r.take(8)?);
                    missing.push(arr);
                }
                raw_vars.push(RawVar {
                    var_type,
                    n_missing,
                    print,
                    write,
                    short_raw,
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
                    let label_bytes = r.take(len)?.to_vec();
                    r.skip(total - 1 - len)?;
                    set.values.push(arr);
                    set.labels.push(label_bytes);
                }
                pending_labels = Some(set);
            }
            4 => {
                let n = r.i32()?.max(0) as usize;
                let mut idxs = Vec::new();
                for _ in 0..n {
                    idxs.push(r.i32()?.max(0) as u32);
                }
                if let Some(set) = pending_labels.take() {
                    labels.push((idxs, set));
                }
            }
            6 => {
                let n = r.i32()?.max(0) as usize;
                for _ in 0..n {
                    let mut line = [0u8; 80];
                    line.copy_from_slice(r.take(80)?);
                    documents.push(line);
                }
            }
            7 => {
                let subtype = r.i32()?;
                let size = r.i32()?.max(0) as usize;
                let count = r.i32()?.max(0) as usize;
                let total = size.checked_mul(count).ok_or_else(|| {
                    Error::format(r.pos as u64, "extension record size overflows")
                })?;
                let payload = r.take(total)?;
                match subtype {
                    3 => {
                        let word = if size == 0 { 4 } else { size };
                        let ints: Vec<i32> = payload
                            .chunks_exact(word)
                            .map(|c| if c.len() == 4 { endian.i32(c) } else { 0 })
                            .collect();
                        if let Some(&cp) = ints.get(7) {
                            codepage = Some(cp);
                        }
                    }
                    4 => {
                        if payload.len() >= 24 {
                            patterns = MissingPatterns {
                                sysmis: endian.f64(&payload[0..8]).to_bits(),
                                highest: endian.f64(&payload[8..16]).to_bits(),
                                lowest: endian.f64(&payload[16..24]).to_bits(),
                            };
                        }
                    }
                    11 => {
                        if count.is_multiple_of(3) {
                            for chunk in payload.as_chunks::<12>().0 {
                                display.push((
                                    endian.i32(&chunk[0..4]),
                                    endian.i32(&chunk[4..8]),
                                    endian.i32(&chunk[8..12]),
                                ));
                            }
                        } else if count.is_multiple_of(2) {
                            for chunk in payload.as_chunks::<8>().0 {
                                display.push((
                                    endian.i32(&chunk[0..4]),
                                    0,
                                    endian.i32(&chunk[4..8]),
                                ));
                            }
                        }
                    }
                    13 => long_names_raw = Some(payload.to_vec()),
                    14 => vls_raw = Some(payload.to_vec()),
                    20 => encoding_name_raw = Some(payload.to_vec()),
                    21 => {
                        let mut pos = 0usize;
                        while pos + 4 <= payload.len() {
                            let name_len = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                            pos += 4;
                            if pos + name_len + 8 > payload.len() {
                                break;
                            }
                            let name = payload[pos..pos + name_len].to_vec();
                            pos += name_len;
                            let _width = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                            pos += 4;
                            let n_labels = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                            pos += 4;
                            let mut entries = Vec::new();
                            let mut ok = true;
                            for _ in 0..n_labels {
                                if pos + 4 > payload.len() {
                                    ok = false;
                                    break;
                                }
                                let value_len = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                                pos += 4;
                                if pos + value_len + 4 > payload.len() {
                                    ok = false;
                                    break;
                                }
                                let value = payload[pos..pos + value_len].to_vec();
                                pos += value_len;
                                let label_len = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                                pos += 4;
                                if pos + label_len > payload.len() {
                                    ok = false;
                                    break;
                                }
                                let label = payload[pos..pos + label_len].to_vec();
                                pos += label_len;
                                entries.push((value, label));
                            }
                            if ok {
                                long_labels.push((name, entries));
                            }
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
                            let name = payload[pos..pos + name_len].to_vec();
                            pos += name_len;
                            let n = payload[pos] as usize;
                            pos += 1;
                            let value_len = endian.i32(&payload[pos..pos + 4]).max(0) as usize;
                            pos += 4;
                            let mut values = Vec::new();
                            let mut ok = n > 0 && n <= 3;
                            for k in 0..n {
                                let this_len = if k > 0
                                    && value_len != 8
                                    && pos + 4 <= payload.len()
                                    && endian.i32(&payload[pos..pos + 4]) == 8
                                {
                                    pos += 4;
                                    8
                                } else {
                                    value_len
                                };
                                if pos + this_len > payload.len() {
                                    ok = false;
                                    break;
                                }
                                values.push(payload[pos..pos + this_len].to_vec());
                                pos += this_len;
                            }
                            if ok {
                                long_missing.push((name, values));
                            }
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
                    rec_pos as u64,
                    format!("unknown record type {other}"),
                ));
            }
        }
    }

    // Encoding precedence: explicit encoding record, then the machine code
    // page from the integer-info record, then Windows-1252.
    let mut enc: &'static Encoding = WINDOWS_1252;
    let mut declared = false;
    if let Some(raw) = &encoding_name_raw {
        let name = String::from_utf8_lossy(raw).trim().to_string();
        if let Some(found) = Encoding::for_label(name.as_bytes()) {
            enc = found;
            declared = true;
        }
    }
    if !declared && let Some(found) = codepage.and_then(codepage_encoding) {
        enc = found;
    }

    let long_names = long_names_raw
        .as_deref()
        .map(|raw| parse_long_names_raw(raw, enc))
        .unwrap_or_default();
    let vls = vls_raw.as_deref().map(parse_vls_raw).unwrap_or_default();

    // Build logical variables. Continuation records of short strings and
    // segments of very long strings fold into one logical variable.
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
            .find(|(name, _)| key_eq(name, &rv.short_raw))
            .map(|(_, w)| *w);

        if rv.var_type > 0 {
            let mut width = rv.var_type as u32;
            if let Some(w) = vls_width
                && w > 0
            {
                width = w;
            }
            let seg_count = if width > 255 {
                (width as usize).div_ceil(252)
            } else {
                1
            };
            let mut segments = Vec::new();
            let mut j = i;
            for _ in 0..seg_count {
                while j < raw_vars.len() && raw_vars[j].var_type < 0 {
                    raw_to_logical[j] = Some(logical.len());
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
                while j < raw_vars.len() && raw_vars[j].var_type < 0 {
                    raw_to_logical[j] = Some(logical.len());
                    j += 1;
                }
            }
            if segments.is_empty() {
                i = j.max(i + 1);
                continue;
            }
            let mut var = Variable::new(decode(&rv.short_raw, enc), VarType::String(width));
            var.alignment = Alignment::Unknown;
            var.print_format = format_from_u32(rv.print);
            var.write_format = format_from_u32(rv.write);
            if !var.print_format.is_string() || var.print_format.width == 0 {
                var.print_format = Format::a(width.min(255) as u8);
            }
            if !var.write_format.is_string() || var.write_format.width == 0 {
                var.write_format = var.print_format;
            }
            var.display_width = if width > 255 {
                width.min(u16::MAX as u32) as u16
            } else if var.print_format.width > 0 {
                var.print_format.width as u16
            } else {
                8
            };
            var.missing = missing_rules(rv, true, endian, enc);
            var.measure = Measure::Unknown;
            logical.push(LogicalVar { var, segments });
            i = j;
            continue;
        }

        let mut var = Variable::new(decode(&rv.short_raw, enc), VarType::Numeric);
        var.alignment = Alignment::Unknown;
        var.print_format = format_from_u32(rv.print);
        var.write_format = format_from_u32(rv.write);
        var.display_width = if var.print_format.width > 0 {
            var.print_format.width as u16
        } else {
            8
        };
        var.missing = missing_rules(rv, false, endian, enc);
        var.measure = Measure::Unknown;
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
        let short = &raw_vars[lv.segments[0].raw_index].short_raw;
        if let Some((_, long)) = long_names.iter().find(|(name, _)| key_eq(name, short)) {
            lv.var.name = long.clone();
        }
        lv.var.label = decode(&raw_vars[lv.segments[0].raw_index].label, enc);
    }

    // Display parameters are written once per physical segment by SPSS,
    // PSPP and ReadStat, but the published specification describes one entry
    // per logical variable. Accept either layout.
    let first_records: Vec<usize> = raw_vars
        .iter()
        .enumerate()
        .filter(|(_, v)| v.var_type >= 0)
        .map(|(idx, _)| idx)
        .collect();
    let apply_display = |lv: &mut LogicalVar, (measure, width, align): (i32, i32, i32)| {
        if width > 0 {
            lv.var.display_width = width.min(u16::MAX as i32) as u16;
        }
        lv.var.alignment = match align {
            0 => Alignment::Left,
            1 => Alignment::Right,
            2 => Alignment::Center,
            _ => Alignment::Left,
        };
        lv.var.measure = match measure {
            0 => Measure::Unknown,
            1 => Measure::Nominal,
            2 => Measure::Ordinal,
            3 => Measure::Scale,
            _ => lv.var.measure,
        };
    };
    if display.len() == first_records.len() && first_records.len() != logical.len() {
        for (d, &raw_idx) in first_records.iter().enumerate() {
            let Some(&Some(li)) = raw_to_logical.get(raw_idx) else {
                continue;
            };
            if logical[li].segments.first().map(|s| s.raw_index) != Some(raw_idx) {
                continue;
            }
            if let Some(&entry) = display.get(d) {
                apply_display(&mut logical[li], entry);
            }
        }
    } else {
        for (d, lv) in logical.iter_mut().enumerate() {
            if let Some(&entry) = display.get(d) {
                apply_display(lv, entry);
            }
        }
    }

    // Value labels for numeric variables and short strings.
    for (idxs, set) in &labels {
        for &dict_index in idxs {
            let raw_index = dict_index.saturating_sub(1) as usize;
            let Some(&Some(logical_index)) = raw_to_logical.get(raw_index) else {
                continue;
            };
            let lv = &mut logical[logical_index];
            let mut vl = ValueLabelSet::default();
            for (raw, label) in set.values.iter().zip(&set.labels) {
                if lv.var.var_type.is_numeric() {
                    vl.labels
                        .push((Value::Num(endian.f64(raw)), decode(label, enc)));
                } else {
                    vl.labels
                        .push((Value::Str(decode(raw, enc)), decode(label, enc)));
                }
            }
            lv.var.value_labels = Some(vl);
        }
    }

    // Long string value labels and missing values.
    for (name_bytes, entries) in &long_labels {
        let name = decode(name_bytes, enc);
        if let Some(lv) = logical.iter_mut().find(|l| {
            l.var.name.eq_ignore_ascii_case(&name)
                || key_eq(
                    &raw_vars[l.segments[0].raw_index].short_raw,
                    name.as_bytes(),
                )
        }) {
            let mut set = ValueLabelSet::default();
            for (value, label) in entries {
                set.labels
                    .push((Value::Str(decode(value, enc)), decode(label, enc)));
            }
            lv.var.value_labels = Some(set);
        }
    }
    for (name_bytes, values) in &long_missing {
        let name = decode(name_bytes, enc);
        if let Some(lv) = logical.iter_mut().find(|l| {
            l.var.name.eq_ignore_ascii_case(&name)
                || key_eq(
                    &raw_vars[l.segments[0].raw_index].short_raw,
                    name.as_bytes(),
                )
        }) {
            lv.var.missing = MissingRules::Strings(values.iter().map(|v| decode(v, enc)).collect());
        }
    }

    // Weight variable: the header stores a 1-based octet index.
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
        encoding: enc.name().to_string(),
        file_label: decode(&file_label_raw, enc),
        documents: documents.iter().map(|l| decode(l, enc)).collect(),
        created_seconds: None,
        mrsets: Vec::new(),
    };

    // Data section.
    let data_start = r.pos;
    let total_octs: usize = logical
        .iter()
        .map(|lv| lv.segments.iter().map(|s| s.elements).sum::<usize>())
        .sum();
    let max_decompressed = if ncases >= 0 {
        // Each 8-byte unit takes at most 9 bytecode bytes (1 opcode + 8 literal bytes),
        // plus block slack for small files.
        let est = (ncases as u128)
            .saturating_mul(total_octs.max(1) as u128)
            .saturating_mul(9)
            .saturating_add(ZBLOCK_SIZE as u128 * 2);
        est.min(MAX_DECOMPRESSED as u128) as usize
    } else {
        MAX_DECOMPRESSED
    };
    let mut reader = match compression {
        0 => DataReader::Plain(&data[data_start..], 0),
        1 => DataReader::Ops(Box::new(OpsReader::new(OpsBuf::Borrowed(
            &data[data_start..],
        )))),
        2 => {
            let decompressed = decompress_zlib(data, data_start, endian, max_decompressed)?;
            DataReader::Ops(Box::new(OpsReader::new(OpsBuf::Owned(decompressed))))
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

    let limit = if ncases >= 0 {
        ncases as usize
    } else {
        usize::MAX
    };
    let mut cases = 0usize;
    if !logical.is_empty() {
        'cases: while cases < limit {
            let mut row: Vec<Temp> = Vec::with_capacity(logical.len());
            for lv in &logical {
                match &lv.var.var_type {
                    VarType::Numeric => {
                        let Some(v) = reader.next_num(endian, bias, patterns) else {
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
                            if take > 0 {
                                bytes.extend_from_slice(&seg_bytes[..take.min(seg_bytes.len())]);
                                remaining -= take;
                            }
                        }
                        if !complete {
                            break 'cases;
                        }
                        row.push(Temp::Str(if missing {
                            None
                        } else {
                            Some(decode(&bytes, enc))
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
    }

    dict.n_cases = cases;
    Ok(Dataset {
        dict,
        columns,
        deleted: Vec::new(),
    })
}

/// The encoding of a Windows code page number.
pub fn codepage_encoding(codepage: i32) -> Option<&'static Encoding> {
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

fn missing_rules(
    rv: &RawVar,
    is_string: bool,
    endian: Endian,
    enc: &'static Encoding,
) -> MissingRules {
    let values: Vec<f64> = rv.missing.iter().map(|raw| endian.f64(raw)).collect();
    match rv.n_missing {
        0 => MissingRules::None,
        -2 if values.len() >= 2 => MissingRules::Range(values[0], values[1]),
        -3 if values.len() >= 3 => MissingRules::RangePlus {
            lo: values[0],
            hi: values[1],
            discrete: values[2],
        },
        n if n > 0 && is_string => {
            MissingRules::Strings(rv.missing.iter().map(|raw| decode(raw, enc)).collect())
        }
        n if n > 0 => match values.len() {
            1 => MissingRules::One(values[0]),
            _ => MissingRules::Discrete(values),
        },
        _ => MissingRules::None,
    }
}

/// Number of 8-byte data elements a logical variable occupies in a system file.
pub fn data_elements(var: &Variable) -> usize {
    match var.var_type {
        VarType::Numeric => 1,
        VarType::String(w) => {
            if w > 255 {
                let segments = (w as usize).div_ceil(252);
                let last = w as usize - (segments - 1) * 252;
                (segments - 1) * 32 + last.div_ceil(8)
            } else {
                (w as usize).div_ceil(8)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysmis_sentinel_is_nan() {
        let p = MissingPatterns::default();
        assert!(p.sanitize(f64::MAX).is_nan());
        assert!(p.sanitize(-f64::MAX).is_nan());
        assert!(p.sanitize(f64::NAN).is_nan());
        assert_eq!(p.sanitize(1.5), 1.5);
    }

    #[test]
    fn element_counts_match_segments() {
        let mut v = Variable::new("S", VarType::String(255));
        assert_eq!(data_elements(&v), 32);
        v.var_type = VarType::String(256);
        assert_eq!(data_elements(&v), 32 + 1);
        v.var_type = VarType::String(20000);
        assert_eq!(data_elements(&v), 79 * 32 + 12);
    }

    #[test]
    fn rejects_garbage_without_panicking() {
        for len in 0..200 {
            let data = vec![0xffu8; len];
            assert!(read_bytes(&data).is_err());
        }
    }

    #[test]
    fn zero_variables_and_zero_cases_do_not_hang() {
        // Valid 0-variable header with ncases = -1 (unknown) and trailing bytes.
        let mut data = Vec::new();
        data.extend_from_slice(b"$FL2");
        data.extend(std::iter::repeat_n(b' ', 60));
        data.extend_from_slice(&2i32.to_le_bytes()); // layout
        data.extend_from_slice(&0i32.to_le_bytes()); // nominal case size
        data.extend_from_slice(&0i32.to_le_bytes()); // uncompressed
        data.extend_from_slice(&0i32.to_le_bytes()); // weight
        data.extend_from_slice(&(-1i32).to_le_bytes()); // unknown cases
        data.extend_from_slice(&100.0f64.to_le_bytes()); // bias
        data.extend_from_slice(b"01 Jan 00");
        data.extend_from_slice(b"00:00:00");
        data.extend(std::iter::repeat_n(b' ', 64));
        data.extend_from_slice(&[0, 0, 0]);
        data.extend_from_slice(&999i32.to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&[0u8; 32]);
        let ds = read_bytes(&data).expect("0-variable sav must succeed cleanly");
        assert_eq!(ds.n_cases(), 0);
        assert!(ds.dict.vars.is_empty());

        // 1-variable header with ncases == 0 and trailing padding bytes must stop at 0 cases.
        let mut ds0 = Dataset::default();
        ds0.dict.vars.push(Variable::new("X", VarType::Numeric));
        ds0.columns.push(Column {
            values: ColumnValues::Num(Vec::new()),
        });
        let mut bytes = write_bytes_with(&ds0, Compression::None).unwrap();
        bytes.extend_from_slice(&[0u8; 32]);
        let back = read_bytes(&bytes).unwrap();
        assert_eq!(back.n_cases(), 0);
    }

    #[test]
    fn zsav_zip_bomb_and_aliasing_guards_reject_malicious_streams() {
        use std::io::Write;
        // Build a minimal valid $FL3 header + 1 numeric variable + record 999.
        let mut base = Dataset::default();
        base.dict.vars.push(Variable::new("X", VarType::Numeric));
        base.dict.n_cases = 1;
        base.columns.push(Column {
            values: ColumnValues::Num(vec![1.0]),
        });
        let valid_zsav = write_bytes_with(&base, Compression::Zlib).unwrap();
        // Locate record 999 (999i32, 0i32) -> zstart right after.
        let rec999 = [999i32.to_le_bytes(), 0i32.to_le_bytes()].concat();
        let zstart = valid_zsav
            .windows(8)
            .position(|w| w == rec999)
            .expect("record 999")
            + 8;

        // 1) Block descriptor claiming > ZBLOCK_SIZE * 4 must be rejected.
        let mut bomb1 = valid_zsav[..zstart].to_vec();
        let fake_z = {
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
            enc.write_all(&vec![0u8; 1024]).unwrap();
            enc.finish().unwrap()
        };
        let comp_ofs = zstart + 24;
        let trailer_ofs = comp_ofs + fake_z.len();
        let trailer_len = 48usize;
        bomb1.extend_from_slice(&(zstart as i64).to_le_bytes());
        bomb1.extend_from_slice(&(trailer_ofs as i64).to_le_bytes());
        bomb1.extend_from_slice(&(trailer_len as i64).to_le_bytes());
        bomb1.extend_from_slice(&fake_z);
        bomb1.extend_from_slice(&(-100i64).to_le_bytes());
        bomb1.extend_from_slice(&0i64.to_le_bytes());
        bomb1.extend_from_slice(&(ZBLOCK_SIZE as i32).to_le_bytes());
        bomb1.extend_from_slice(&1i32.to_le_bytes());
        bomb1.extend_from_slice(&(zstart as i64).to_le_bytes());
        bomb1.extend_from_slice(&(comp_ofs as i64).to_le_bytes());
        bomb1.extend_from_slice(&((ZBLOCK_SIZE * 4 + 1) as i32).to_le_bytes());
        bomb1.extend_from_slice(&(fake_z.len() as i32).to_le_bytes());
        assert!(read_bytes(&bomb1).is_err());

        // 2) Aliasing bomb: 500 descriptors pointing to the same compressed chunk.
        let mut bomb2 = valid_zsav[..zstart].to_vec();
        let comp_ofs = zstart + 24;
        let trailer_ofs = comp_ofs + fake_z.len();
        let n_blocks = 500usize;
        let trailer_len = 24 + n_blocks * 24;
        bomb2.extend_from_slice(&(zstart as i64).to_le_bytes());
        bomb2.extend_from_slice(&(trailer_ofs as i64).to_le_bytes());
        bomb2.extend_from_slice(&(trailer_len as i64).to_le_bytes());
        bomb2.extend_from_slice(&fake_z);
        bomb2.extend_from_slice(&(-100i64).to_le_bytes());
        bomb2.extend_from_slice(&0i64.to_le_bytes());
        bomb2.extend_from_slice(&(ZBLOCK_SIZE as i32).to_le_bytes());
        bomb2.extend_from_slice(&(n_blocks as i32).to_le_bytes());
        for i in 0..n_blocks {
            bomb2.extend_from_slice(&((zstart + i * 1024) as i64).to_le_bytes());
            bomb2.extend_from_slice(&(comp_ofs as i64).to_le_bytes());
            bomb2.extend_from_slice(&1024i32.to_le_bytes());
            bomb2.extend_from_slice(&(fake_z.len() as i32).to_le_bytes());
        }
        assert!(read_bytes(&bomb2).is_err());
    }
}
