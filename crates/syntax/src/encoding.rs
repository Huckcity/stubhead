//! `ENCODING` on the commands that read and write text files.
//!
//! The names are IBM's: `UTF8`, `UTF16`, `UTF16LE`, `UTF16BE`, `LOCALE`, a
//! Windows code page number or an IANA name. A byte-order mark in the file wins
//! over the subcommand, as IBM documents. Until 28 Dec 2026 the subcommand was
//! read and ignored, so a windows-1252 file lost its accented letters.

use encoding_rs::{Encoding, REPLACEMENT, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};
use stubhead_core::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextEncoding {
    /// The code page of the machine in SPSS. Stubhead has none: the file is
    /// UTF-8 if it can be, and windows-1252 otherwise.
    Locale,
    Known(&'static Encoding),
}

impl TextEncoding {
    pub(crate) fn parse(name: &str) -> Result<Self> {
        let label = name.trim().to_ascii_lowercase();
        let squeezed = label.replace(['-', '_', ' '], "");
        let known = match squeezed.as_str() {
            "locale" | "system" => return Ok(TextEncoding::Locale),
            "utf16" | "utf16le" => Some(UTF_16LE),
            "utf16be" => Some(UTF_16BE),
            digits if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => digits
                .parse()
                .ok()
                .and_then(stubhead_sav::codepage_encoding),
            _ => Encoding::for_label(label.as_bytes())
                .or_else(|| Encoding::for_label(squeezed.as_bytes())),
        };
        match known {
            Some(e) if e != REPLACEMENT => Ok(TextEncoding::Known(e)),
            _ => Err(Error::semantic(format!(
                "ENCODING='{name}' is not supported. Use UTF8, UTF16, LOCALE, a Windows code page such as '1252' or a name such as 'iso-8859-2'."
            ))),
        }
    }
}

/// The text of a file, without its byte-order mark, and what the user should
/// know about how it was read.
pub(crate) fn decode(
    bytes: &[u8],
    wanted: Option<TextEncoding>,
    file: &str,
) -> Result<(String, Option<String>)> {
    if bytes.starts_with(&[0xff, 0xfe, 0, 0]) || bytes.starts_with(&[0, 0, 0xfe, 0xff]) {
        return Err(Error::semantic(format!(
            "{file} is UTF-32 text, which can't be read. Save it as UTF-8."
        )));
    }
    let marked = Encoding::for_bom(bytes);
    let (encoding, skip) = match (marked, wanted) {
        (Some((e, skip)), _) => (e, skip),
        (None, Some(TextEncoding::Known(e))) => (e, 0),
        (None, None | Some(TextEncoding::Locale)) => {
            return Ok(match std::str::from_utf8(bytes) {
                Ok(text) => (text.to_string(), None),
                Err(_) => (
                    WINDOWS_1252
                        .decode_without_bom_handling(bytes)
                        .0
                        .into_owned(),
                    Some(format!(
                        "{file} isn't UTF-8, so it was read as windows-1252 (Western European). If letters look wrong, name its code page with ENCODING, such as ENCODING='1250'."
                    )),
                ),
            });
        }
    };
    let (text, bad) = encoding.decode_without_bom_handling(&bytes[skip..]);
    let note = bad.then(|| {
        let hint = if encoding == UTF_8 {
            " If it was saved by Excel or another Windows program, try ENCODING='1252'."
        } else {
            ""
        };
        format!(
            "{file} holds characters that aren't valid {}. They were read as \u{fffd}.{hint}",
            encoding.name()
        )
    });
    Ok((text.into_owned(), note))
}

/// `text` as the bytes of a file, and how many characters became `?` because
/// the encoding has no place for them. `bom` is `None` to leave it to us: a
/// mark is written when the text has a letter outside ASCII, where Excel needs
/// one, and always for UTF-16.
pub(crate) fn encode(text: &str, wanted: TextEncoding, bom: Option<bool>) -> (Vec<u8>, usize) {
    let encoding = match wanted {
        TextEncoding::Locale => WINDOWS_1252,
        TextEncoding::Known(e) => e,
    };
    if encoding == UTF_16LE || encoding == UTF_16BE {
        let mark = bom.unwrap_or(true).then_some(0xfeff);
        let bytes = mark
            .into_iter()
            .chain(text.encode_utf16())
            .flat_map(|unit| {
                if encoding == UTF_16LE {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                }
            })
            .collect();
        return (bytes, 0);
    }
    if encoding == UTF_8 {
        let mut bytes = Vec::with_capacity(text.len() + 3);
        if bom.unwrap_or(!text.is_ascii()) {
            bytes.extend_from_slice("\u{feff}".as_bytes());
        }
        bytes.extend_from_slice(text.as_bytes());
        return (bytes, 0);
    }
    let (bytes, _, lossy) = encoding.encode(text);
    if !lossy {
        return (bytes.into_owned(), 0);
    }
    let mut lost = 0;
    let kept: String = text
        .chars()
        .map(|c| {
            if !c.is_ascii() && encoding.encode(c.encode_utf8(&mut [0; 4])).2 {
                lost += 1;
                '?'
            } else {
                c
            }
        })
        .collect();
    (encoding.encode(&kept).0.into_owned(), lost)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(name: &str) -> Option<TextEncoding> {
        Some(TextEncoding::parse(name).unwrap())
    }

    #[test]
    fn names_ibm_documents() {
        for (name, want) in [
            ("UTF8", UTF_8),
            ("utf-16", UTF_16LE),
            ("UTF16BE", UTF_16BE),
            ("1252", WINDOWS_1252),
            ("cp1252", WINDOWS_1252),
            ("iso8859-1", WINDOWS_1252),
            ("Windows-1250", encoding_rs::WINDOWS_1250),
            ("CP-866", encoding_rs::IBM866),
            ("Shift-JIS", encoding_rs::SHIFT_JIS),
            ("EUC-KR", encoding_rs::EUC_KR),
        ] {
            assert_eq!(enc(name), Some(TextEncoding::Known(want)), "{name}");
        }
        assert_eq!(enc("Locale"), Some(TextEncoding::Locale));
        for bad in ["", "xyzzy", "IBM850", "99999", "ISO-2022-CN"] {
            assert!(TextEncoding::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_byte_order_mark_wins() {
        let utf16 = encode("café", TextEncoding::Known(UTF_16BE), None).0;
        assert_eq!(&utf16[..2], [0xfe, 0xff]);
        let (text, note) = decode(&utf16, enc("1252"), "f").unwrap();
        assert_eq!((text.as_str(), note), ("café", None));
        assert!(decode(&[0xff, 0xfe, 0, 0, 65, 0, 0, 0], None, "f").is_err());
    }

    #[test]
    fn without_a_name_nothing_is_lost_quietly() {
        let latin = b"caf\xe9";
        let (text, note) = decode(latin, None, "f").unwrap();
        assert_eq!(text, "café");
        assert!(note.unwrap().contains("windows-1252"));
        let (text, note) = decode(latin, enc("UTF8"), "f").unwrap();
        assert_eq!(text, "caf\u{fffd}");
        assert!(note.unwrap().contains("1252"));
        assert_eq!(
            decode("café".as_bytes(), enc("LOCALE"), "f").unwrap(),
            ("café".into(), None)
        );
        assert_eq!(
            decode(b"\xb3", enc("1250"), "f").unwrap(),
            ("ł".into(), None)
        );
    }

    #[test]
    fn letters_a_code_page_lacks_are_counted() {
        let e = TextEncoding::parse("1252").unwrap();
        assert_eq!(encode("é日本!", e, None), (b"\xe9??!".to_vec(), 2));
    }
}
