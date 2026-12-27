//! Value formatting for CSV output, matching PSPP's `data_out` + CSV driver.
//!
//! PSPP formats each value into a fixed-width buffer using the variable's
//! print format, then the CSV driver strips leading spaces (but keeps trailing
//! ones).  String values are trailing-space trimmed and then leading trimmed.

use stubhead_core::{ColumnValues, Dataset, Format, FormatKind, VarType, Variable};

fn round_half_away(value: f64, decimals: usize) -> f64 {
    let factor = 10f64.powi(decimals as i32);
    let scaled = value * factor;
    if !scaled.is_finite() {
        return value;
    }
    (scaled + 0.5 * scaled.signum()).trunc() / factor
}

/// Format a fixed-point number in the given width, PSPP style.
#[allow(clippy::too_many_arguments)]
fn fixed(
    value: f64,
    width: usize,
    decimals: usize,
    decimal_char: char,
    grouping: Option<char>,
    prefix: Option<char>,
    suffix: Option<char>,
    leadzero: bool,
) -> String {
    let mut d = decimals;
    loop {
        let rounded = round_half_away(value, d);
        let magnitude = rounded.abs();
        let mut body = format!("{:.*}", d, magnitude);
        // SPSS omits the leading zero before the decimal point (" .50") unless LEADZERO=ON.
        if !leadzero && d > 0 && body.starts_with("0.") {
            body.remove(0);
        }
        if let Some(g) = grouping {
            let (int_part, frac) = match body.split_once('.') {
                Some((i, f)) => (i.to_string(), Some(f.to_string())),
                None => (body.clone(), None),
            };
            let mut grouped = String::new();
            for (idx, ch) in int_part.chars().rev().enumerate() {
                if idx > 0 && idx % 3 == 0 {
                    grouped.push(g);
                }
                grouped.push(ch);
            }
            let int_part: String = grouped.chars().rev().collect();
            body = match frac {
                Some(f) => format!("{int_part}.{f}"),
                None => int_part,
            };
        }
        if decimal_char != '.' {
            body = body.replace('.', &decimal_char.to_string());
        }
        let negative = rounded < 0.0;
        let mut out = String::new();
        if negative {
            out.push('-');
        }
        if let Some(p) = prefix {
            out.push(p);
        }
        out.push_str(&body);
        if let Some(s) = suffix {
            out.push(s);
        }
        if out.chars().count() <= width {
            let pad = width - out.chars().count();
            return format!("{}{}", " ".repeat(pad), out);
        }
        if d == 0 {
            // Fall back to compact scientific notation if it fits (PSPP style).
            if let Some(sci) = compact_scientific(value, width, prefix, suffix) {
                return sci;
            }
            return "*".repeat(width.max(1));
        }
        d -= 1;
    }
}

fn compact_scientific(
    value: f64,
    width: usize,
    prefix: Option<char>,
    suffix: Option<char>,
) -> Option<String> {
    if !value.is_finite() || value == 0.0 {
        return None;
    }
    let neg = value < 0.0;
    let abs = value.abs();
    let exp = abs.log10().floor() as i32;
    let sign_c = if exp < 0 { '-' } else { '+' };
    let exp_str = format!("E{sign_c}{:03}", exp.abs());
    let extra = usize::from(neg)
        + usize::from(prefix.is_some())
        + usize::from(suffix.is_some())
        + exp_str.len();
    if extra + 1 > width {
        return None;
    }
    let avail = width - extra;
    let mant_raw = abs / 10f64.powi(exp);
    let mant = if avail >= 3 {
        let dec = avail - 2;
        format!("{:.*}", dec, mant_raw)
    } else {
        format!("{:.0}", mant_raw)
    };
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if let Some(p) = prefix {
        out.push(p);
    }
    out.push_str(&mant);
    out.push_str(&exp_str);
    if let Some(s) = suffix {
        out.push(s);
    }
    if out.chars().count() <= width {
        let pad = width - out.chars().count();
        Some(format!("{}{}", " ".repeat(pad), out))
    } else {
        None
    }
}

fn format_custom_currency(
    value: f64,
    width: usize,
    decimals: usize,
    spec: &str,
    leadzero: bool,
) -> String {
    // Spec format: "neg_prefix,prefix,suffix,neg_suffix" (delimiter is ',' or '.' or any 3rd sep).
    let sep = if spec.contains(',') { ',' } else { '.' };
    let parts: Vec<&str> = spec.split(sep).collect();
    let neg_pre = parts.first().copied().unwrap_or("");
    let pre = parts.get(1).copied().unwrap_or("");
    let suf = parts.get(2).copied().unwrap_or("");
    let neg_suf = parts.get(3).copied().unwrap_or("");
    let dec_char = if sep == ',' { '.' } else { ',' };
    let grp_char = sep;

    let negative = value < 0.0;
    let neg_suf_len = neg_suf.chars().count();
    let right_pad = if !negative && neg_suf_len > 0 {
        " ".repeat(neg_suf_len)
    } else {
        String::new()
    };
    let eff_pre = if negative {
        format!("{neg_pre}{pre}")
    } else {
        pre.to_string()
    };
    let eff_suf = if negative {
        format!("{suf}{neg_suf}")
    } else {
        format!("{suf}{right_pad}")
    };

    let mut d = decimals;
    loop {
        let rounded = round_half_away(value.abs(), d);
        let mut body = format!("{:.*}", d, rounded);
        if !leadzero && d > 0 && body.starts_with("0.") {
            body.remove(0);
        }
        let (int_part, frac) = match body.split_once('.') {
            Some((i, f)) => (i.to_string(), Some(f.to_string())),
            None => (body.clone(), None),
        };
        let mut grouped = String::new();
        for (idx, ch) in int_part.chars().rev().enumerate() {
            if idx > 0 && idx % 3 == 0 {
                grouped.push(grp_char);
            }
            grouped.push(ch);
        }
        let int_part: String = grouped.chars().rev().collect();
        body = match frac {
            Some(f) => format!("{int_part}{dec_char}{f}"),
            None => int_part,
        };
        let out = format!("{eff_pre}{body}{eff_suf}");
        if out.chars().count() <= width {
            let pad = width - out.chars().count();
            return format!("{}{}", " ".repeat(pad), out);
        }
        if d == 0 {
            // Try scientific notation inside custom currency affixes.
            let abs = value.abs();
            if abs > 0.0 && abs.is_finite() {
                let exp = abs.log10().floor() as i32;
                let sign_c = if exp < 0 { '-' } else { '+' };
                let exp_str = format!("E{sign_c}{:03}", exp.abs());
                let extra = eff_pre.chars().count() + eff_suf.chars().count() + exp_str.len();
                if extra < width {
                    let mant = format!("{:.0}", abs / 10f64.powi(exp));
                    let sci = format!("{eff_pre}{mant}{exp_str}{eff_suf}");
                    if sci.chars().count() <= width {
                        let pad = width - sci.chars().count();
                        return format!("{}{}", " ".repeat(pad), sci);
                    }
                }
            }
            return "*".repeat(width.max(1));
        }
        d -= 1;
    }
}

fn scientific(value: f64, width: usize, decimals: usize) -> String {
    let out = if value == 0.0 {
        format!("{:.*}E+00", decimals, 0.0)
    } else {
        let exp = value.abs().log10().floor() as i32;
        let mantissa = value / 10f64.powi(exp);
        format!(
            "{:.*}E{}{:02}",
            decimals,
            mantissa,
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    };
    if out.chars().count() < width {
        format!("{}{}", " ".repeat(width - out.chars().count()), out)
    } else {
        out
    }
}

/// Format a numeric value with `format` the way PSPP prints it.
pub fn format_num(format: Format, value: f64) -> String {
    format_num_with_opts(format, value, false, false, None)
}

/// Format a numeric value with full formatting options (leading zeros, fixed width, custom currency).
pub fn format_num_with_opts(
    format: Format,
    value: f64,
    leadzero: bool,
    keep_leading_spaces: bool,
    custom_currency: Option<&str>,
) -> String {
    let w = format.width as usize;
    let d = format.decimals as usize;
    if value.is_nan() {
        let dot_ofs = 1;
        let idx = w.saturating_sub(d + dot_ofs);
        let len = w.max(1);
        let mut buf = vec![' '; len];
        buf[idx.min(len - 1)] = '.';
        let s: String = buf.into_iter().collect();
        return if keep_leading_spaces {
            s
        } else {
            s.trim_start().to_string()
        };
    }
    if !value.is_finite() {
        let text = if value > 0.0 {
            "+Infinity"
        } else {
            "-Infinity"
        };
        if w >= 3 {
            let s = format!("{text:>w$}");
            return if keep_leading_spaces {
                s
            } else {
                s.trim_start().to_string()
            };
        }
        return "*".repeat(w.max(1));
    }
    let out = match format.kind {
        FormatKind::F => fixed(value, w, d, '.', None, None, None, leadzero),
        FormatKind::Comma => fixed(value, w, d, '.', Some(','), None, None, leadzero),
        FormatKind::Dot => fixed(value, w, d, ',', Some('.'), None, None, leadzero),
        FormatKind::Dollar => fixed(value, w, d, '.', Some(','), Some('$'), None, leadzero),
        FormatKind::Pct => fixed(value, w, d, '.', Some(','), None, Some('%'), leadzero),
        FormatKind::N => fixed(value, w, d, '.', Some(','), None, None, leadzero),
        FormatKind::Cca | FormatKind::Ccb | FormatKind::Ccc | FormatKind::Ccd | FormatKind::Cce => {
            let spec = custom_currency.unwrap_or(",,,");
            format_custom_currency(value, w, d, spec, leadzero)
        }
        FormatKind::Adate => format_spss_date(value, format.kind, w),
        FormatKind::Date
        | FormatKind::Edate
        | FormatKind::SDate
        | FormatKind::DateTime
        | FormatKind::YmdHms => format_spss_date(value, format.kind, w),
        FormatKind::Time => format_spss_time(value, w, d),
        FormatKind::Wkday => {
            const DAYS: &[&str] = &[
                "SUNDAY",
                "MONDAY",
                "TUESDAY",
                "WEDNESDAY",
                "THURSDAY",
                "FRIDAY",
                "SATURDAY",
            ];
            let idx = value.round() as i64;
            let text = if (1..=7).contains(&idx) {
                let s = DAYS[(idx - 1) as usize];
                s.chars().take(w.max(2)).collect::<String>()
            } else {
                ".".to_string()
            };
            format!("{text:>w$}")
        }
        FormatKind::Month => {
            const MONTHS: &[&str] = &[
                "JANUARY",
                "FEBRUARY",
                "MARCH",
                "APRIL",
                "MAY",
                "JUNE",
                "JULY",
                "AUGUST",
                "SEPTEMBER",
                "OCTOBER",
                "NOVEMBER",
                "DECEMBER",
            ];
            let idx = value.round() as i64;
            let text = if (1..=12).contains(&idx) {
                let s = MONTHS[(idx - 1) as usize];
                s.chars().take(w.max(3)).collect::<String>()
            } else {
                ".".to_string()
            };
            format!("{text:>w$}")
        }
        FormatKind::Z => {
            let rounded = round_half_away(value, d);
            let negative = rounded < 0.0;
            let mut body = format!(
                "{:0w$.d$}",
                rounded.abs(),
                w = w.saturating_sub(usize::from(negative)),
                d = d
            );
            if negative {
                body.insert(0, '-');
            }
            if body.chars().count() > w {
                "*".repeat(w.max(1))
            } else {
                format!("{}{}", " ".repeat(w - body.chars().count()), body)
            }
        }
        FormatKind::E => scientific(value, w, d.max(3)),
        _ => {
            let rounded = round_half_away(value, d);
            let mut text = format!("{:.*}", d, rounded.abs());
            if rounded < 0.0 {
                text.insert(0, '-');
            }
            if text.chars().count() < w {
                format!("{}{}", " ".repeat(w - text.chars().count()), text)
            } else {
                text
            }
        }
    };
    if keep_leading_spaces {
        out
    } else {
        out.trim_start().to_string()
    }
}

// SPSS epoch: day 0 = 1582-10-14 (Gregorian calendar day 1 = 1582-10-15 = 86400s).
const SPSS_EPOCH_DAYS: i64 = -141_428; // days_from_civil(1582, 10, 14)

pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = y + i64::from(m <= 2);
    (y, m, d)
}

const MONTHS_ABBR: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];

pub(crate) fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

/// A month spelt out or cut to three letters (`Dec`, `december`).
pub(crate) fn month_number(s: &str) -> Option<u32> {
    const FULL: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let lower = s.to_ascii_lowercase();
    FULL.iter()
        .position(|m| lower == *m || lower == m[..3])
        .map(|i| i as u32 + 1)
}

fn parse_month_name(s: &str) -> Option<u32> {
    let up = s.to_ascii_uppercase();
    if up.len() < 3 {
        return None;
    }
    MONTHS_ABBR
        .iter()
        .position(|&m| up.starts_with(m))
        .map(|i| (i + 1) as u32)
}

fn expand_year(y: i64) -> i64 {
    if y < 100 {
        if y >= 70 { 1900 + y } else { 2000 + y }
    } else {
        y
    }
}

/// Parse a value according to its SPSS input format.
/// Returns `(parsed_f64, optional_pspp_warning_reason)`.
pub fn parse_formatted_value(raw: &str, fmt: Format, decimal: char) -> (f64, Option<&'static str>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return (f64::NAN, None);
    }
    match fmt.kind {
        FormatKind::Time => {
            if let Some(secs) = parse_time_string(trimmed) {
                (secs, None)
            } else {
                (f64::NAN, None)
            }
        }
        FormatKind::Wkday => match parse_wkday_string(trimmed) {
            Some(v) => (v, None),
            None => (
                f64::NAN,
                Some(
                    "Unrecognized weekday name.  At least the first two letters of an English weekday name must be specified.",
                ),
            ),
        },
        FormatKind::Month => match parse_month_input_string(trimmed) {
            Some(v) => (v, None),
            None => (
                f64::NAN,
                Some(
                    "Unrecognized month format.  Months may be specified as Arabic or Roman numerals or as at least 3 letters of their English names.",
                ),
            ),
        },
        FormatKind::Date
        | FormatKind::Adate
        | FormatKind::Edate
        | FormatKind::SDate
        | FormatKind::YmdHms
        | FormatKind::DateTime => {
            if let Some(secs) = parse_date_string(trimmed, fmt.kind) {
                (secs, None)
            } else {
                (f64::NAN, None)
            }
        }
        FormatKind::Dollar | FormatKind::Comma | FormatKind::Pct => {
            let cleaned = trimmed.replace(['$', ',', '%'], "");
            let v = cleaned.trim().parse::<f64>().unwrap_or(f64::NAN);
            (v, None)
        }
        FormatKind::Dot => {
            let cleaned = trimmed.replace('.', "").replace(',', ".");
            let v = cleaned.trim().parse::<f64>().unwrap_or(f64::NAN);
            (v, None)
        }
        _ => {
            let norm = if decimal == ',' {
                trimmed.replace(',', ".")
            } else {
                trimmed.to_string()
            };
            (norm.parse::<f64>().unwrap_or(f64::NAN), None)
        }
    }
}

/// Parse an SPSS `TIME` literal like `12:00`, `-01:30:15.5`, `14:01:00`.
pub fn parse_time_string(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') {
        (-1.0, r.trim())
    } else if let Some(r) = s.strip_prefix('+') {
        (1.0, r.trim())
    } else {
        (1.0, s)
    };
    let parts: Vec<&str> = rest.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let hh: f64 = parts[0].trim().parse().ok()?;
    let mm: f64 = parts[1].trim().parse().ok()?;
    let ss: f64 = if parts.len() == 3 {
        parts[2].trim().parse().ok()?
    } else {
        0.0
    };
    if hh < 0.0 || mm < 0.0 || mm >= 60.0 || ss < 0.0 || ss >= 60.0 {
        return None;
    }
    Some(sign * (hh * 3600.0 + mm * 60.0 + ss))
}

fn format_spss_time(secs: f64, width: usize, decimals: usize) -> String {
    let neg = secs < 0.0;
    let abs = secs.abs();
    let total = round_half_away(abs, decimals);
    let whole = total.trunc() as i64;
    let frac = total - (whole as f64);
    let hh = whole / 3600;
    let mm = (whole % 3600) / 60;
    let ss = whole % 60;
    let sign = if neg { "-" } else { "" };
    let body = if width >= 8 {
        if decimals > 0 {
            let frac_str = format!("{:.*}", decimals, frac);
            let frac_part = frac_str.strip_prefix('0').unwrap_or(&frac_str);
            format!("{sign}{hh:02}:{mm:02}:{ss:02}{frac_part}")
        } else {
            format!("{sign}{hh:02}:{mm:02}:{ss:02}")
        }
    } else {
        format!("{sign}{hh:02}:{mm:02}")
    };
    if body.chars().count() < width {
        format!("{}{}", " ".repeat(width - body.chars().count()), body)
    } else {
        body
    }
}

fn parse_wkday_string(raw: &str) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    if s.len() < 2 || !s.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    match &s[..2] {
        "su" => Some(1.0),
        "mo" => Some(2.0),
        "tu" => Some(3.0),
        "we" => Some(4.0),
        "th" => Some(5.0),
        "fr" => Some(6.0),
        "sa" => Some(7.0),
        _ => None,
    }
}

fn parse_month_input_string(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(n) = s.parse::<i64>() {
        if (1..=12).contains(&n) {
            return Some(n as f64);
        }
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if !lower.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    match lower.as_str() {
        "i" => return Some(1.0),
        "ii" => return Some(2.0),
        "iii" => return Some(3.0),
        "iv" => return Some(4.0),
        "v" => return Some(5.0),
        "vi" => return Some(6.0),
        "vii" => return Some(7.0),
        "viii" | "viiii" => return Some(8.0),
        "ix" => return Some(9.0),
        "x" => return Some(10.0),
        "xi" => return Some(11.0),
        "xii" => return Some(12.0),
        _ => {}
    }
    if lower.len() >= 3
        && let Some(m) = parse_month_name(&lower)
    {
        return Some(m as f64);
    }
    None
}

/// Parse an SPSS date or datetime literal string into seconds since 1582-10-14 00:00:00.
pub fn parse_date_string(raw: &str, kind: FormatKind) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            cur.push(ch);
        } else if !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    if parts.len() < 3 {
        return None;
    }

    let (year, month, day) = if let Some(m) = parse_month_name(&parts[0]) {
        // e.g. "july 10, 1982"
        let d: u32 = parts[1].parse().ok()?;
        let y: i64 = expand_year(parts[2].parse().ok()?);
        (y, m, d)
    } else if let Some(m) = parse_month_name(&parts[1]) {
        // e.g. "12 Apr 2011 ..."
        let d: u32 = parts[0].parse().ok()?;
        let y: i64 = expand_year(parts[2].parse().ok()?);
        (y, m, d)
    } else {
        let a: i64 = parts[0].parse().ok()?;
        let b: i64 = parts[1].parse().ok()?;
        let c: i64 = parts[2].parse().ok()?;
        match kind {
            FormatKind::Adate => (expand_year(c), a as u32, b as u32),
            FormatKind::SDate | FormatKind::YmdHms => (expand_year(a), b as u32, c as u32),
            _ => (expand_year(c), b as u32, a as u32),
        }
    };

    // PSPP lets the month and day run one past either end, and nothing more.
    if month > 13 || day > 31 {
        return None;
    }
    let days = days_from_civil(year, month, day) - SPSS_EPOCH_DAYS;
    let mut secs = (days as f64) * 86_400.0;
    if parts.len() >= 5 {
        let hh: f64 = parts[3].parse().ok()?;
        let mm: f64 = parts[4].parse().ok()?;
        let ss: f64 = parts.get(5).and_then(|x| x.parse().ok()).unwrap_or(0.0);
        secs += hh * 3600.0 + mm * 60.0 + ss;
    }
    Some(secs)
}

fn format_spss_date(secs: f64, kind: FormatKind, width: usize) -> String {
    let total_secs = secs.round() as i64;
    let days = total_secs.div_euclid(86_400);
    let rem = total_secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let (y, m, d) = civil_from_days(days + SPSS_EPOCH_DAYS);
    let mon = MONTHS_ABBR
        .get((m.saturating_sub(1)) as usize)
        .copied()
        .unwrap_or("JAN");
    let body = match kind {
        FormatKind::Adate => {
            if width >= 10 {
                format!("{m:02}/{d:02}/{y:04}")
            } else {
                format!("{m:02}/{d:02}/{:02}", y.rem_euclid(100))
            }
        }
        FormatKind::Edate => {
            if width >= 10 {
                format!("{d:02}.{m:02}.{y:04}")
            } else {
                format!("{d:02}.{m:02}.{:02}", y.rem_euclid(100))
            }
        }
        FormatKind::SDate => {
            if width >= 10 {
                format!("{y:04}/{m:02}/{d:02}")
            } else {
                format!("{:02}/{m:02}/{d:02}", y.rem_euclid(100))
            }
        }
        FormatKind::Date => {
            if width >= 11 {
                format!("{d:02}-{mon}-{y:04}")
            } else {
                format!("{d:02}-{mon}-{:02}", y.rem_euclid(100))
            }
        }
        FormatKind::YmdHms if width >= 19 => {
            format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
        }
        FormatKind::YmdHms => format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}"),
        FormatKind::DateTime => format!("{d:02}-{mon}-{y:04} {hh:02}:{mm:02}:{ss:02}"),
        _ => format!("{d:02}-{mon}-{y:04}"),
    };
    if body.chars().count() < width {
        format!("{}{}", " ".repeat(width - body.chars().count()), body)
    } else {
        body
    }
}

/// Format one cell of a variable.
pub fn format_value(var: &Variable, raw: Option<&stubhead_core::Value>) -> String {
    match (&var.var_type, raw) {
        (VarType::Numeric, Some(stubhead_core::Value::Num(x))) => format_num(var.print_format, *x),
        (VarType::Numeric, _) => format_num(var.print_format, f64::NAN),
        (VarType::String(_), Some(stubhead_core::Value::Str(s))) => {
            s.trim_end().trim_start().to_string()
        }
        (VarType::String(_), _) => String::new(),
    }
}

/// Hex representation for AHEX formats.
pub fn format_hex(value: &str, width: usize) -> String {
    let bytes: Vec<u8> = value.bytes().take((width / 2).max(1)).collect();
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// Format the value at `case` of variable `idx`.
pub fn format_cell(data: &Dataset, idx: usize, case: usize) -> String {
    let var = &data.dict.vars[idx];
    match &data.columns[idx].values {
        ColumnValues::Num(v) => {
            format_num(var.print_format, v.get(case).copied().unwrap_or(f64::NAN))
        }
        ColumnValues::Str(v) => {
            let raw = v.get(case).and_then(|s| s.as_deref()).unwrap_or("");
            if var.print_format.kind == FormatKind::AHex {
                return format_hex(raw, var.print_format.width as usize);
            }
            raw.trim_end().trim_start().to_string()
        }
    }
}
