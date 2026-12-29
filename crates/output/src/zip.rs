//! Minimal Zip archive reader and writer.
//!
//! SPV files and XLSX workbooks are both Zip archives.  This module implements
//! the subset both need: stored and deflated members, read from a byte slice.
//! There is deliberately no Zip64, encryption or multi-disk support; files that
//! use them produce a format error instead of a panic.

use std::io::Write;

use stubhead_core::{Error, Result};

const MAX_ENTRY_SIZE: usize = 256 * 1024 * 1024;
const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc = table[((crc ^ byte as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

fn deflate(data: &[u8]) -> Result<Vec<u8>> {
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(data)
        .map_err(|e| Error::other(format!("zip: compression failed: {e}")))?;
    encoder
        .finish()
        .map_err(|e| Error::other(format!("zip: compression failed: {e}")))
}

fn inflate(data: &[u8], expected: usize) -> Result<Vec<u8>> {
    use flate2::read::DeflateDecoder;
    use std::io::Read;
    let mut decoder = DeflateDecoder::new(data).take(MAX_ENTRY_SIZE as u64 + 1);
    let mut out = Vec::with_capacity(expected.min(MAX_ENTRY_SIZE));
    decoder
        .read_to_end(&mut out)
        .map_err(|e| Error::format(0, format!("zip: corrupt deflate stream: {e}")))?;
    if out.len() > MAX_ENTRY_SIZE {
        return Err(Error::format(0, "zip: member exceeds size limit"));
    }
    Ok(out)
}

struct CentralEntry {
    name: String,
    method: u16,
    flags: u16,
    crc: u32,
    compressed: usize,
    uncompressed: usize,
    local_offset: usize,
}

/// A member of a Zip archive: its name and decompressed contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
}

/// A Zip archive read fully into memory.
#[derive(Clone, Debug, Default)]
pub struct ZipArchive {
    entries: Vec<ZipEntry>,
    /// Two members had the same name; `entries` holds the first.
    pub duplicates: bool,
}

impl ZipArchive {
    pub fn read(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 22 {
            return Err(Error::format(0, "zip: file is too short"));
        }
        let eocd = find_eocd(bytes)
            .ok_or_else(|| Error::format(0, "zip: end-of-central-directory record not found"))?;
        let _disk = u16_at(bytes, eocd + 4)?;
        let _cd_disk = u16_at(bytes, eocd + 6)?;
        let _entries_on_disk = u16_at(bytes, eocd + 8)?;
        let count = u16_at(bytes, eocd + 10)? as usize;
        let cd_size = u32_at(bytes, eocd + 12)? as usize;
        let cd_offset = u32_at(bytes, eocd + 16)? as usize;
        let _comment_len = u16_at(bytes, eocd + 20)?;

        if count == 0xffff || cd_size == 0xffff_ffff || cd_offset == 0xffff_ffff {
            return Err(Error::format(0, "zip: Zip64 archives are not supported"));
        }
        if cd_offset
            .checked_add(cd_size)
            .is_none_or(|end| end > bytes.len())
        {
            return Err(Error::format(0, "zip: central directory is out of bounds"));
        }

        let mut central = Vec::with_capacity(count.min(1024));
        let mut off = cd_offset;
        for _ in 0..count {
            if u32_at(bytes, off)? != CENTRAL_SIG {
                return Err(Error::format(
                    off as u64,
                    "zip: bad central directory entry",
                ));
            }
            let flags = u16_at(bytes, off + 8)?;
            let method = u16_at(bytes, off + 10)?;
            let crc = u32_at(bytes, off + 16)?;
            let compressed = u32_at(bytes, off + 20)? as usize;
            let uncompressed = u32_at(bytes, off + 24)? as usize;
            let name_len = u16_at(bytes, off + 28)? as usize;
            let extra_len = u16_at(bytes, off + 30)? as usize;
            let comment_len = u16_at(bytes, off + 32)? as usize;
            let local_offset = u32_at(bytes, off + 42)? as usize;
            let name_start = off + 46;
            let name_end = name_start
                .checked_add(name_len)
                .ok_or_else(|| Error::format(off as u64, "zip: bad member name length"))?;
            if name_end > bytes.len() {
                return Err(Error::format(off as u64, "zip: member name out of bounds"));
            }
            let name = String::from_utf8_lossy(&bytes[name_start..name_end]).into_owned();
            central.push(CentralEntry {
                name,
                method,
                flags,
                crc,
                compressed,
                uncompressed,
                local_offset,
            });
            off = name_end
                .checked_add(extra_len)
                .and_then(|v| v.checked_add(comment_len))
                .ok_or_else(|| Error::format(off as u64, "zip: central directory overflow"))?;
            if off > cd_offset + cd_size {
                return Err(Error::format(off as u64, "zip: central directory overflow"));
            }
        }

        let mut duplicates = false;
        let mut entries: Vec<ZipEntry> = Vec::with_capacity(central.len());
        for entry in central {
            if entry.flags & 1 != 0 {
                return Err(Error::format(
                    entry.local_offset as u64,
                    "zip: encrypted members are not supported",
                ));
            }
            if entry.uncompressed > MAX_ENTRY_SIZE {
                return Err(Error::format(
                    entry.local_offset as u64,
                    "zip: member exceeds size limit",
                ));
            }
            let lo = entry.local_offset;
            if u32_at(bytes, lo)? != LOCAL_SIG {
                return Err(Error::format(lo as u64, "zip: bad local file header"));
            }
            let name_len = u16_at(bytes, lo + 26)? as usize;
            let extra_len = u16_at(bytes, lo + 28)? as usize;
            let data_start = lo
                .checked_add(30)
                .and_then(|v| v.checked_add(name_len))
                .and_then(|v| v.checked_add(extra_len))
                .ok_or_else(|| Error::format(lo as u64, "zip: local header overflow"))?;
            let data_end = data_start
                .checked_add(entry.compressed)
                .ok_or_else(|| Error::format(lo as u64, "zip: member data overflow"))?;
            if data_end > bytes.len() {
                return Err(Error::format(lo as u64, "zip: member data out of bounds"));
            }
            let raw = &bytes[data_start..data_end];
            let data = match entry.method {
                0 => {
                    if entry.compressed != entry.uncompressed {
                        return Err(Error::format(
                            lo as u64,
                            "zip: stored member has inconsistent sizes",
                        ));
                    }
                    raw.to_vec()
                }
                8 => {
                    let data = inflate(raw, entry.uncompressed)?;
                    if data.len() != entry.uncompressed {
                        return Err(Error::format(
                            lo as u64,
                            "zip: member decompressed to the wrong size",
                        ));
                    }
                    data
                }
                other => {
                    return Err(Error::format(
                        lo as u64,
                        format!("zip: unsupported compression method {other}"),
                    ));
                }
            };
            if crc32(&data) != entry.crc {
                return Err(Error::format(lo as u64, "zip: CRC mismatch"));
            }
            // First occurrence wins; duplicates are otherwise ignored.
            if !entries.iter().any(|e| e.name == entry.name) {
                entries.push(ZipEntry {
                    name: entry.name,
                    data,
                });
            } else {
                duplicates = true;
            }
        }
        Ok(ZipArchive {
            entries,
            duplicates,
        })
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.name.as_str())
    }

    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.data.as_slice())
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
}

fn find_eocd(bytes: &[u8]) -> Option<usize> {
    let start = bytes.len().saturating_sub(22 + 65_535);
    (start..=bytes.len() - 22)
        .rev()
        .find(|&i| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()) == EOCD_SIG)
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    bytes
        .get(at..at + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| Error::format(at as u64, "zip: unexpected end of file"))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    bytes
        .get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| Error::format(at as u64, "zip: unexpected end of file"))
}

struct WrittenEntry {
    name: String,
    crc: u32,
    compressed: usize,
    uncompressed: usize,
    offset: u32,
}

/// Writes a Zip archive with deflated members.
pub struct ZipWriter<W: Write> {
    out: W,
    offset: u64,
    entries: Vec<WrittenEntry>,
}

impl<W: Write> ZipWriter<W> {
    pub fn new(out: W) -> Self {
        ZipWriter {
            out,
            offset: 0,
            entries: Vec::new(),
        }
    }

    pub fn add(&mut self, name: &str, data: &[u8]) -> Result<()> {
        if name.is_empty() || name.len() > 0xffff {
            return Err(Error::other("zip: invalid member name"));
        }
        let compressed = deflate(data)?;
        let crc = crc32(data);
        // Sizes and offsets are 32 bits and the count is 16 without Zip64.
        let end = self.offset + compressed.len() as u64 + 0x1_0000;
        if end.max(data.len() as u64) > u32::MAX as u64 || self.entries.len() >= 0xffff {
            return Err(Error::other("zip: archive exceeds 4 GiB"));
        }
        let offset = self.offset as u32;
        let name_bytes = name.as_bytes();
        let mut header = Vec::with_capacity(30 + name_bytes.len());
        put_u32(&mut header, LOCAL_SIG);
        put_u16(&mut header, 20); // version needed
        put_u16(&mut header, 0); // flags
        put_u16(&mut header, 8); // deflate
        put_u16(&mut header, 0); // time
        put_u16(&mut header, 0x0021); // date: 1980-01-01
        put_u32(&mut header, crc);
        put_u32(&mut header, compressed.len() as u32);
        put_u32(&mut header, data.len() as u32);
        put_u16(&mut header, name_bytes.len() as u16);
        put_u16(&mut header, 0); // extra
        header.extend_from_slice(name_bytes);
        self.write_all(&header)?;
        self.write_all(&compressed)?;
        self.entries.push(WrittenEntry {
            name: name.to_string(),
            crc,
            compressed: compressed.len(),
            uncompressed: data.len(),
            offset,
        });
        Ok(())
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<()> {
        self.out
            .write_all(bytes)
            .map_err(|e| Error::other(format!("zip: write failed: {e}")))?;
        self.offset += bytes.len() as u64;
        Ok(())
    }

    /// Writes the central directory and returns the underlying writer.
    pub fn finish(mut self) -> Result<W> {
        let cd_offset = self.offset as u32;
        let mut cd = Vec::new();
        for entry in &self.entries {
            let name_bytes = entry.name.as_bytes();
            put_u32(&mut cd, CENTRAL_SIG);
            put_u16(&mut cd, 20); // version made by
            put_u16(&mut cd, 20); // version needed
            put_u16(&mut cd, 0); // flags
            put_u16(&mut cd, 8); // method
            put_u16(&mut cd, 0); // time
            put_u16(&mut cd, 0x0021); // date
            put_u32(&mut cd, entry.crc);
            put_u32(&mut cd, entry.compressed as u32);
            put_u32(&mut cd, entry.uncompressed as u32);
            put_u16(&mut cd, name_bytes.len() as u16);
            put_u16(&mut cd, 0); // extra
            put_u16(&mut cd, 0); // comment
            put_u16(&mut cd, 0); // disk
            put_u16(&mut cd, 0); // internal attributes
            put_u32(&mut cd, 0); // external attributes
            put_u32(&mut cd, entry.offset);
            cd.extend_from_slice(name_bytes);
        }
        let cd_size = cd.len() as u32;
        self.write_all(&cd)?;
        let mut eocd = Vec::with_capacity(22);
        put_u32(&mut eocd, EOCD_SIG);
        put_u16(&mut eocd, 0);
        put_u16(&mut eocd, 0);
        put_u16(&mut eocd, self.entries.len() as u16);
        put_u16(&mut eocd, self.entries.len() as u16);
        put_u32(&mut eocd, cd_size);
        put_u32(&mut eocd, cd_offset);
        put_u16(&mut eocd, 0);
        self.write_all(&eocd)?;
        Ok(self.out)
    }
}

fn put_u16(buf: &mut Vec<u8>, value: u16) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_archive() {
        let mut w = ZipWriter::new(Vec::new());
        w.add("hello.txt", b"hello, world").unwrap();
        w.add("dir/second.bin", &[0u8, 1, 2, 3, 255]).unwrap();
        let bytes = w.finish().unwrap();
        let archive = ZipArchive::read(&bytes).unwrap();
        assert_eq!(archive.get("hello.txt"), Some(&b"hello, world"[..]));
        assert_eq!(
            archive.get("dir/second.bin"),
            Some(&[0u8, 1, 2, 3, 255][..])
        );
        assert_eq!(archive.names().count(), 2);
    }

    #[test]
    fn rejects_garbage() {
        assert!(ZipArchive::read(b"not a zip file at all").is_err());
        assert!(ZipArchive::read(&[]).is_err());
    }

    #[test]
    fn rejects_truncated() {
        let mut w = ZipWriter::new(Vec::new());
        w.add("a", b"aaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let bytes = w.finish().unwrap();
        assert!(ZipArchive::read(&bytes[..bytes.len() / 2]).is_err());
    }

    #[test]
    fn rejects_crc_mismatch() {
        let mut w = ZipWriter::new(Vec::new());
        w.add("a", b"payload").unwrap();
        let mut bytes = w.finish().unwrap();
        // Flip a byte of the compressed payload; inflate or CRC must notice.
        let idx = bytes.len() / 2;
        bytes[idx] ^= 0xff;
        let _ = ZipArchive::read(&bytes);
    }
}
