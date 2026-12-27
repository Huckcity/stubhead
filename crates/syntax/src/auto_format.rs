//! `AUTO` formats in `GET DATA /TYPE=TXT`.
//!
//! SPSS 24 and later paste `AUTO` for every column of a text file. A column
//! takes the format that at least `/DATATYPEMIN` percent (95 by default) of
//! its non-blank values are written in, and is a string if there is none.

use stubhead_core::{Format, FormatKind};

use crate::format::days_in_month;

/// The formats tried, in order: on a tie the earlier one wins.
const TRIED: [FormatKind; 10] = [
    FormatKind::F,
    FormatKind::Comma,
    FormatKind::Dollar,
    FormatKind::Time,
    FormatKind::DateTime,
    FormatKind::YmdHms,
    FormatKind::Date,
    FormatKind::SDate,
    FormatKind::Adate,
    FormatKind::Edate,
];

/// The format chosen for a column, and what the user should know about it.
pub(crate) struct Chosen {
    pub format: Format,
    /// For a string, its width in bytes, which can pass a format's 255.
    pub width: u32,
    pub note: Option<String>,
}

fn is_blank(s: &str) -> bool {
    let s = s.trim();
    s.is_empty() || s == "."
}

/// Digits with at most one decimal mark, and an exponent.
fn is_plain_number(s: &str, decimal: char) -> bool {
    let body = s.strip_prefix(['-', '+']).unwrap_or(s);
    body.starts_with(|c: char| c.is_ascii_digit() || c == decimal)
        && body
            .chars()
            .all(|c| c.is_ascii_digit() || c == decimal || matches!(c, 'e' | 'E' | '+' | '-'))
        && s.replace(decimal, ".").parse::<f64>().is_ok()
}

/// `1,234,567.89`: a comma before every third digit.
fn is_grouped(s: &str) -> bool {
    let body = s.strip_prefix(['-', '+']).unwrap_or(s);
    let (whole, frac) = body.split_once('.').unwrap_or((body, ""));
    let mut groups = whole.split(',');
    let first = groups.next().unwrap_or("");
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    (1..=3).contains(&first.len())
        && digits(first)
        && digits(frac)
        && groups.all(|g| g.len() == 3 && digits(g))
}

fn is_time(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_digit())
        && s.split(':').next().is_some_and(|h| h.len() <= 2)
        && crate::format::parse_time_string(s).is_some()
}

/// Year, month and day from three numbers joined by `seps`, in this order.
fn date_parts(s: &str, seps: &[char], order: [usize; 3]) -> bool {
    let Some(sep) = s.chars().find(|c| !c.is_ascii_alphanumeric()) else {
        return false;
    };
    let parts: Vec<&str> = s.split(sep).collect();
    if !seps.contains(&sep) || parts.len() != 3 {
        return false;
    }
    let part = |i: usize| parts[order[i]];
    let year = part(0);
    if !matches!(year.len(), 2 | 4) || (order[0] == 0 && year.len() != 4) {
        return false;
    }
    let month = crate::format::month_number(part(1))
        .or_else(|| part(1).parse().ok().filter(|_| part(1).len() <= 2));
    let (Ok(y), Some(m), Ok(d)) = (year.parse::<i64>(), month, part(2).parse::<u32>()) else {
        return false;
    };
    (1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m)
}

fn named_month(s: &str) -> bool {
    s.contains(|c: char| c.is_ascii_alphabetic()) && date_parts(s, &['-', '/', ' ', '.'], [2, 1, 0])
}

fn conforms(s: &str, kind: FormatKind, decimal: char) -> bool {
    let stamped = |day: fn(&str) -> bool| {
        s.rsplit_once([' ', 'T'])
            .is_some_and(|(d, t)| day(d.trim_end()) && is_time(t))
    };
    match kind {
        FormatKind::F => is_plain_number(s, decimal),
        FormatKind::Comma => is_grouped(s) || is_plain_number(s, '.'),
        FormatKind::Dollar => {
            let body = s.strip_prefix('-').unwrap_or(s);
            is_grouped(body.strip_prefix('$').unwrap_or(body).trim_start())
        }
        FormatKind::Time => is_time(s),
        FormatKind::DateTime => stamped(named_month),
        FormatKind::YmdHms => stamped(|d| date_parts(d, &['-', '/'], [0, 1, 2])),
        FormatKind::Date => named_month(s),
        FormatKind::SDate => date_parts(s, &['-', '/', '.'], [0, 1, 2]),
        FormatKind::Adate => date_parts(s, &['/', '-'], [2, 0, 1]),
        FormatKind::Edate => date_parts(s, &['.', '/', '-'], [2, 1, 0]),
        _ => false,
    }
}

/// Pick a format for a column from all its values.
pub(crate) fn choose(name: &str, values: &[&str], percent: f64, decimal: char) -> Chosen {
    let filled: Vec<&str> = values
        .iter()
        .map(|s| s.trim())
        .filter(|s| !is_blank(s))
        .collect();
    let string = |note| {
        let width = values
            .iter()
            .map(|s| s.trim_end().len())
            .max()
            .unwrap_or(0)
            .clamp(1, 32_767) as u32;
        Chosen {
            format: Format::new(FormatKind::A, width.min(255) as u8, 0),
            width,
            note,
        }
    };
    if filled.is_empty() {
        return string(None);
    }
    let count = |kind| filled.iter().filter(|s| conforms(s, kind, decimal)).count();
    let mut best = (FormatKind::A, 0);
    for kind in TRIED {
        let n = count(kind);
        if n > best.1 {
            best = (kind, n);
        }
    }
    let (kind, n) = best;
    if n == 0 || (n as f64) * 100.0 < percent * filled.len() as f64 {
        return string(None);
    }
    let fits = |s: &&&str| conforms(s, kind, decimal);
    let decimals = match kind {
        FormatKind::F | FormatKind::Comma | FormatKind::Dollar => {
            let mark = if kind == FormatKind::F { decimal } else { '.' };
            filled
                .iter()
                .filter(fits)
                .filter_map(|s| s.split_once(mark))
                .map(|(_, f)| f.bytes().take_while(u8::is_ascii_digit).count())
                .max()
                .unwrap_or(0)
                .min(15)
        }
        _ => 0,
    };
    let longest = filled
        .iter()
        .filter(fits)
        .map(|s| s.len())
        .max()
        .unwrap_or(0);
    let width = match kind {
        FormatKind::Date => 11,
        FormatKind::Adate | FormatKind::Edate | FormatKind::SDate => 10,
        FormatKind::Time => 8,
        FormatKind::DateTime | FormatKind::YmdHms => 20,
        // Room for the decimals every value will show.
        _ => (longest + decimals + 1).clamp(8, 40),
    };
    let mut notes = Vec::new();
    if n < filled.len() {
        let odd: Vec<&str> = filled
            .iter()
            .filter(|s| !conforms(s, kind, decimal))
            .take(3)
            .copied()
            .collect();
        notes.push(format!(
            "{} value(s) of {name} don't fit its format and were set to system-missing, for example {}.",
            filled.len() - n,
            odd.join(", ")
        ));
    }
    // 03/04/2026 fits both. IBM documents mm/dd/yyyy for slashes.
    if kind == FormatKind::Adate && count(FormatKind::Edate) == n {
        notes.push(format!(
            "{name} was read as month/day/year, but every date also fits day/month/year. If the day comes first, give it the format EDATE10 instead of AUTO."
        ));
    }
    Chosen {
        format: Format::new(kind, width as u8, decimals as u8),
        width: width as u32,
        note: (!notes.is_empty()).then(|| notes.join(" ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_column_takes_the_format_its_values_are_written_in() {
        for (values, want) in [
            (&["1", "2", ""][..], "F8.0"),
            (&["1.5", "-2.25", "3"], "F8.2"),
            (&["1e3", "2"], "F8.0"),
            (&["1,234", "2,000.50", "7"], "COMMA11.2"),
            (&["$5", "$1,000.00"], "DOLLAR12.2"),
            (&["2026-12-27", "2026-01-02"], "SDATE10"),
            (&["2026-12-27 10:30", "2026-01-02 09:00:05"], "YMDHMS20"),
            (&["27-Dec-2026", "1-JAN-2027"], "DATE11"),
            (&["12/27/2026", "1/2/2026"], "ADATE10"),
            (&["27/12/2026", "1/2/2026"], "EDATE10"),
            (&["27.12.2026"], "EDATE10"),
            (&["09:30", "17:45:10"], "TIME8"),
            (&["nan", "inf"], "A3"),
            (&["1-2", "3-4"], "A3"),
            (&["31/02/2026"], "A10"),
            (&["1", "2", "x"], "A1"),
            (&["", ""], "A1"),
        ] {
            let got = choose("x", values, 95.0, '.').format;
            let shown = match got.kind {
                FormatKind::F | FormatKind::Comma | FormatKind::Dollar => {
                    format!("{}{}.{}", got.name(), got.width, got.decimals)
                }
                _ => format!("{}{}", got.name(), got.width),
            };
            assert_eq!(shown, want, "{values:?}");
        }
    }

    #[test]
    fn stray_values_are_reported() {
        let mut values = vec!["1"; 19];
        values.push("n/a");
        let c = choose("q1", &values, 95.0, '.');
        assert_eq!(c.format.kind, FormatKind::F);
        assert!(c.note.unwrap().contains("n/a"));
        assert_eq!(choose("q1", &values, 96.0, '.').format.kind, FormatKind::A);
        let c = choose("d", &["1/2/2026"], 95.0, '.');
        assert!(c.note.unwrap().contains("EDATE10"));
    }
}
