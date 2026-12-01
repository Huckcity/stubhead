//! SPSS-compatible variable formats.
//!
//! Format codes follow the SPSS system-file encoding (`FMT_F = 5`, `FMT_A = 1`,
//! ...). Formatting is done here so every surface prints values identically.

use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormatKind {
    A,
    AHex,
    Comma,
    Dollar,
    F,
    Ib,
    PibHex,
    Pib,
    P,
    Pk,
    Rb,
    RbHex,
    N,
    Z,
    Date,
    Time,
    DTime,
    Adate,
    Edate,
    SDate,
    JDate,
    QYr,
    MoYr,
    WkYr,
    DateTime,
    YmdHms,
    MTime,
    Wkday,
    Month,
    E,
    Cca,
    Ccb,
    Ccc,
    Ccd,
    Cce,
    Pct,
    Dot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub kind: FormatKind,
    pub width: u8,
    pub decimals: u8,
}

impl Format {
    pub const fn new(kind: FormatKind, width: u8, decimals: u8) -> Self {
        Format {
            kind,
            width,
            decimals,
        }
    }

    pub const fn f8_2() -> Self {
        Format::new(FormatKind::F, 8, 2)
    }

    pub const fn a(width: u8) -> Self {
        Format::new(FormatKind::A, width, 0)
    }

    /// SPSS system-file `io` format code (the value stored in print/write
    /// formats).
    pub fn to_io(self) -> u8 {
        match self.kind {
            FormatKind::A => 1,
            FormatKind::AHex => 2,
            FormatKind::Comma => 3,
            FormatKind::Dollar => 4,
            FormatKind::F => 5,
            FormatKind::Ib => 6,
            FormatKind::PibHex => 7,
            FormatKind::Pib => 8,
            FormatKind::P => 9,
            FormatKind::Pk => 10,
            FormatKind::Rb => 11,
            FormatKind::RbHex => 12,
            FormatKind::N => 16,
            FormatKind::Z => 15,
            FormatKind::Date => 20,
            FormatKind::Time => 21,
            FormatKind::DateTime => 22,
            FormatKind::Adate => 23,
            FormatKind::JDate => 24,
            FormatKind::DTime => 25,
            FormatKind::Wkday => 26,
            FormatKind::Month => 27,
            FormatKind::MoYr => 28,
            FormatKind::QYr => 29,
            FormatKind::WkYr => 30,
            FormatKind::Pct => 31,
            FormatKind::Dot => 32,
            FormatKind::Cca => 33,
            FormatKind::Ccb => 34,
            FormatKind::Ccc => 35,
            FormatKind::Ccd => 36,
            FormatKind::Cce => 37,
            FormatKind::Edate => 38,
            FormatKind::SDate => 39,
            FormatKind::MTime => 40,
            FormatKind::YmdHms => 41,
            FormatKind::E => 17,
        }
    }

    pub fn from_io(code: u8, width: u8, decimals: u8) -> Result<Self> {
        let kind = match code {
            1 => FormatKind::A,
            2 => FormatKind::AHex,
            3 => FormatKind::Comma,
            4 => FormatKind::Dollar,
            5 => FormatKind::F,
            6 => FormatKind::Ib,
            7 => FormatKind::PibHex,
            8 => FormatKind::Pib,
            9 => FormatKind::P,
            10 => FormatKind::Pk,
            11 => FormatKind::Rb,
            12 => FormatKind::RbHex,
            15 => FormatKind::Z,
            16 => FormatKind::N,
            17 => FormatKind::E,
            20 => FormatKind::Date,
            21 => FormatKind::Time,
            22 => FormatKind::DateTime,
            23 => FormatKind::Adate,
            24 => FormatKind::JDate,
            25 => FormatKind::DTime,
            26 => FormatKind::Wkday,
            27 => FormatKind::Month,
            28 => FormatKind::MoYr,
            29 => FormatKind::QYr,
            30 => FormatKind::WkYr,
            31 => FormatKind::Pct,
            32 => FormatKind::Dot,
            33 => FormatKind::Cca,
            34 => FormatKind::Ccb,
            35 => FormatKind::Ccc,
            36 => FormatKind::Ccd,
            37 => FormatKind::Cce,
            38 => FormatKind::Edate,
            39 => FormatKind::SDate,
            40 => FormatKind::MTime,
            41 => FormatKind::YmdHms,
            other => return Err(Error::format(0, format!("unknown format code {other}"))),
        };
        Ok(Format {
            kind,
            width,
            decimals,
        })
    }

    pub fn is_string(self) -> bool {
        matches!(self.kind, FormatKind::A | FormatKind::AHex)
    }

    pub fn is_numeric(self) -> bool {
        !self.is_string()
    }

    pub fn name(self) -> &'static str {
        match self.kind {
            FormatKind::A => "A",
            FormatKind::AHex => "AHEX",
            FormatKind::Comma => "COMMA",
            FormatKind::Dollar => "DOLLAR",
            FormatKind::F => "F",
            FormatKind::Ib => "IB",
            FormatKind::PibHex => "PIBHEX",
            FormatKind::Pib => "PIB",
            FormatKind::P => "P",
            FormatKind::Pk => "PK",
            FormatKind::Rb => "RB",
            FormatKind::RbHex => "RBHEX",
            FormatKind::N => "N",
            FormatKind::Z => "Z",
            FormatKind::Date => "DATE",
            FormatKind::Time => "TIME",
            FormatKind::DTime => "DTIME",
            FormatKind::Adate => "ADATE",
            FormatKind::Edate => "EDATE",
            FormatKind::SDate => "SDATE",
            FormatKind::JDate => "JDATE",
            FormatKind::QYr => "QYR",
            FormatKind::MoYr => "MOYR",
            FormatKind::WkYr => "WKYR",
            FormatKind::DateTime => "DATETIME",
            FormatKind::YmdHms => "YMDHMS",
            FormatKind::MTime => "MTIME",
            FormatKind::Wkday => "WKDAY",
            FormatKind::Month => "MONTH",
            FormatKind::E => "E",
            FormatKind::Cca => "CCA",
            FormatKind::Ccb => "CCB",
            FormatKind::Ccc => "CCC",
            FormatKind::Ccd => "CCD",
            FormatKind::Cce => "CCE",
            FormatKind::Pct => "PCT",
            FormatKind::Dot => "DOT",
        }
    }

    /// SPSS text form, e.g. `F8.2`, `A20`, `DATE11`.
    pub fn to_spec_string(self) -> String {
        if self.is_string() || (self.decimals == 0 && !matches!(self.kind, FormatKind::F)) {
            format!("{}{}", self.name(), self.width)
        } else {
            format!("{}{}.{}", self.name(), self.width, self.decimals)
        }
    }

    /// Format a numeric value the way SPSS prints it with this format.
    pub fn format_num(self, value: f64) -> Result<String> {
        if !self.is_numeric() {
            return Err(Error::semantic("numeric format expected"));
        }
        if value.is_nan() {
            return Ok(".".to_string());
        }
        match self.kind {
            FormatKind::F => Ok(format_fixed(
                value,
                self.width as usize,
                self.decimals as usize,
                '.',
                None,
                None,
                None,
            )),
            FormatKind::Comma => Ok(format_fixed(
                value,
                self.width as usize,
                self.decimals as usize,
                '.',
                Some(','),
                None,
                None,
            )),
            FormatKind::Dot => Ok(format_fixed(
                value,
                self.width as usize,
                self.decimals as usize,
                ',',
                Some('.'),
                None,
                None,
            )),
            FormatKind::Dollar => Ok(format_fixed(
                value,
                self.width as usize,
                self.decimals as usize,
                '.',
                Some(','),
                Some('$'),
                None,
            )),
            FormatKind::Pct => Ok(format_fixed(
                value * 100.0,
                self.width as usize,
                self.decimals as usize,
                '.',
                Some(','),
                None,
                Some('%'),
            )),
            FormatKind::N => Ok(format_fixed(
                value,
                self.width as usize,
                self.decimals as usize,
                '.',
                Some(','),
                None,
                None,
            )),
            FormatKind::Z => Ok(format_zero_padded(
                value,
                self.width as usize,
                self.decimals as usize,
            )),
            FormatKind::E => Ok(format_scientific(
                value,
                self.width as usize,
                self.decimals as usize,
            )),
            _ => Err(Error::semantic(format!(
                "format {} not implemented for numeric output",
                self.name()
            ))),
        }
    }

    /// Format a string value with an `A` format (truncate to width).
    pub fn format_str(self, value: &str) -> String {
        let width = self.width as usize;
        let mut s: String = value.chars().take(width).collect();
        while s.chars().count() < width {
            s.push(' ');
        }
        s
    }
}

fn round_half_away(value: f64, decimals: usize) -> f64 {
    let factor = 10f64.powi(decimals as i32);
    let scaled = value * factor;
    if !scaled.is_finite() {
        return value;
    }
    (scaled + 0.5 * scaled.signum()).trunc() / factor
}

fn format_fixed(
    value: f64,
    width: usize,
    decimals: usize,
    decimal_point: char,
    grouping: Option<char>,
    prefix: Option<char>,
    suffix: Option<char>,
) -> String {
    let rounded = round_half_away(value, decimals);
    // Too wide for the field: SPSS fills the field with asterisks.
    let digits = if rounded == 0.0 {
        1
    } else {
        rounded.abs().log10().floor() as i32 + 1
    };
    if digits + decimals as i32 + 2 > width as i32 {
        return "*".repeat(width.max(1));
    }
    let negative = rounded.is_sign_negative() && rounded != 0.0;
    let raw = format!("{:.*}", decimals, rounded.abs());
    let (int_part, frac_part) = match raw.split_once('.') {
        Some((i, f)) => (i.to_string(), Some(f.to_string())),
        None => (raw.clone(), None),
    };
    let int_grouped = match grouping {
        Some(g) => {
            let mut grouped = String::new();
            for (idx, ch) in int_part.chars().rev().enumerate() {
                if idx > 0 && idx % 3 == 0 {
                    grouped.push(g);
                }
                grouped.push(ch);
            }
            grouped.chars().rev().collect()
        }
        None => int_part,
    };
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if let Some(p) = prefix {
        out.push(p);
    }
    out.push_str(&int_grouped);
    if let Some(frac) = frac_part {
        out.push(decimal_point);
        out.push_str(&frac);
    }
    if let Some(s) = suffix {
        out.push(s);
    }
    if out.chars().count() < width {
        format!("{}{out}", " ".repeat(width - out.chars().count()))
    } else {
        out
    }
}

fn format_zero_padded(value: f64, width: usize, decimals: usize) -> String {
    let rounded = round_half_away(value, decimals);
    let negative = rounded.is_sign_negative() && rounded != 0.0;
    let mut body = format!("{:.*}", decimals, rounded.abs());
    if decimals == 0 {
        // integer zero padding
        let digits = body.len();
        let zeros = width.saturating_sub(digits + usize::from(negative));
        body = format!("{}{}", "0".repeat(zeros), body);
    }
    if negative { format!("-{body}") } else { body }
}

fn format_scientific(value: f64, width: usize, decimals: usize) -> String {
    if value == 0.0 {
        let s = format!("{:.*}E+00", decimals, 0.0);
        return pad_left(&s, width);
    }
    let exp = value.abs().log10().floor() as i32;
    let mantissa = value / 10f64.powi(exp);
    let s = format!(
        "{:.*}E{}{:02}",
        decimals,
        mantissa,
        if exp < 0 { '-' } else { '+' },
        exp.abs()
    );
    pad_left(&s, width)
}

fn pad_left(s: &str, width: usize) -> String {
    if s.chars().count() < width {
        format!("{}{}", " ".repeat(width - s.chars().count()), s)
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f8_2_rounds_and_pads() {
        assert_eq!(
            Format::new(FormatKind::F, 8, 2).format_num(1.125).unwrap(),
            "    1.13"
        );
        assert_eq!(
            Format::new(FormatKind::F, 8, 2).format_num(-2.5).unwrap(),
            "   -2.50"
        );
        assert_eq!(
            Format::new(FormatKind::F, 8, 2)
                .format_num(f64::NAN)
                .unwrap(),
            "."
        );
    }

    #[test]
    fn comma_groups() {
        assert_eq!(
            Format::new(FormatKind::Comma, 10, 0)
                .format_num(1234567.0)
                .unwrap(),
            " 1,234,567"
        );
    }

    #[test]
    fn dot_swaps_separators() {
        assert_eq!(
            Format::new(FormatKind::Dot, 10, 2)
                .format_num(12345.5)
                .unwrap(),
            " 12.345,50"
        );
    }

    #[test]
    fn io_roundtrip() {
        for code in [1u8, 3, 4, 5, 15, 16, 20, 21, 22, 31, 32, 41] {
            let f = Format::from_io(code, 8, 2).unwrap();
            assert_eq!(f.to_io(), code);
        }
    }
}
