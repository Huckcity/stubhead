//! Date and time formats, in and out.
//!
//! Both directions walk the format's template (`dd-mmm-yyyy HH:MM`) as PSPP's
//! `data-in.c` and `data-out.c` do. Judged by PSPP's own generated input cases
//! and output tables (`bench/judges/judge_dates.py`).
//!
//! Until 28 Dec 2026 `JDATE`, `QYR`, `MOYR`, `WKYR`, `DTIME` and `MTIME` read as
//! system-missing and printed as a count of seconds, `DATETIME` dropped
//! fractions of a second, and `65` meant 2065.

use std::cell::Cell;

use stubhead_core::{Format, FormatKind};

use crate::format::{SPSS_EPOCH_DAYS, civil_from_days, days_from_civil};

thread_local! {
    /// `SET EPOCH`: the first year two-digit years can mean, or `None` for
    /// `AUTOMATIC`. Formatting is called from everywhere, without a session.
    static EPOCH: Cell<Option<i64>> = const { Cell::new(None) };
}

pub(crate) fn set_epoch(first_year: Option<i64>) {
    EPOCH.set(first_year);
}

/// The first year of the 100 that two-digit years stand for. `AUTOMATIC` starts
/// 69 years before the current one.
fn epoch() -> i64 {
    EPOCH.get().unwrap_or_else(|| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() / 86_400);
        civil_from_days(now as i64).0 - 69
    })
}

/// The template for a field `width` columns wide.
fn template(kind: FormatKind, width: usize) -> Option<&'static str> {
    let (short, long) = match kind {
        FormatKind::Date => ("dd-mmm-yy", "dd-mmm-yyyy"),
        FormatKind::Adate => ("mm/dd/yy", "mm/dd/yyyy"),
        FormatKind::Edate => ("dd.mm.yy", "dd.mm.yyyy"),
        FormatKind::JDate => ("yyddd", "yyyyddd"),
        FormatKind::SDate => ("yy/mm/dd", "yyyy/mm/dd"),
        FormatKind::QYr => ("q Q yy", "q Q yyyy"),
        FormatKind::MoYr => ("mmm yy", "mmm yyyy"),
        FormatKind::WkYr => ("ww WK yy", "ww WK yyyy"),
        FormatKind::DateTime => ("dd-mmm-yyyy HH:MM", "dd-mmm-yyyy HH:MM:SS"),
        FormatKind::YmdHms => ("yyyy-mm-dd HH:MM", "yyyy-mm-dd HH:MM:SS"),
        FormatKind::MTime => ("MM", "MM:SS"),
        FormatKind::Time => ("HH:MM", "HH:MM:SS"),
        FormatKind::DTime => ("D HH:MM", "D HH:MM:SS"),
        _ => return None,
    };
    Some(if width >= long.len() { long } else { short })
}

pub(crate) fn is_date_or_time(kind: FormatKind) -> bool {
    template(kind, 0).is_some()
}

fn is_clock(kind: FormatKind) -> bool {
    matches!(
        kind,
        FormatKind::MTime | FormatKind::Time | FormatKind::DTime
    )
}

/// The template in runs of one letter: `dd`, `-`, `mmm`, …
fn runs(template: &str) -> impl Iterator<Item = (u8, usize)> {
    template
        .as_bytes()
        .chunk_by(|a, b| a == b)
        .map(|run| (run[0], run.len()))
}

struct Input<'a>(&'a str);

impl Input<'_> {
    fn first(&self) -> Option<char> {
        self.0.chars().next()
    }

    fn skip(&mut self, set: &[char]) -> bool {
        let rest = self.0.trim_start_matches(set);
        let moved = rest.len() < self.0.len();
        self.0 = rest;
        moved
    }

    fn digits(&mut self, max: usize) -> Option<i64> {
        let n = self
            .0
            .bytes()
            .take(max.min(18))
            .take_while(u8::is_ascii_digit)
            .count();
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        head.parse().ok()
    }

    fn one_of(&mut self, range: std::ops::RangeInclusive<i64>) -> Option<i64> {
        self.digits(18).filter(|n| range.contains(n))
    }

    fn year(&mut self, max: usize) -> Option<i64> {
        let mut y = self.digits(max)?;
        if y <= 99 {
            let first = epoch();
            y += first - first.rem_euclid(100);
            if y < first {
                y += 100;
            }
        }
        (1582..=19_999).contains(&y).then_some(y)
    }

    fn month(&mut self) -> Option<u32> {
        if self.first()?.is_ascii_digit() {
            return self.one_of(1..=12).map(|m| m as u32);
        }
        let rest = self.0.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        let (name, _) = self.0.split_at(self.0.len() - rest.len());
        self.0 = rest;
        month_name(name)
    }

    /// `:` or spaces, or both.
    fn time_delimiter(&mut self) -> bool {
        self.skip(&[':', ' ', '\t'])
    }

    /// Minutes, and seconds if there are any.
    fn minutes(&mut self, kind: FormatKind, decimal: char) -> Option<f64> {
        let minutes = self.one_of(
            0..=if kind == FormatKind::MTime {
                i64::MAX
            } else {
                59
            },
        )?;
        let mut time = minutes as f64 * 60.0;
        if self.time_delimiter() && self.first().is_some_and(|c| c.is_ascii_digit()) {
            let end = self
                .0
                .find(|c: char| !c.is_ascii_digit() && c != '.' && c != decimal)
                .unwrap_or(self.0.len());
            let (seconds, rest) = self.0.split_at(end);
            self.0 = rest;
            time += seconds.replace(decimal, ".").parse::<f64>().ok()?;
        }
        Some(time)
    }
}

/// A month's English name, cut to three letters or more, or a Roman numeral.
pub(crate) fn month_name(name: &str) -> Option<u32> {
    const ENGLISH: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    const ROMAN: [&str; 12] = [
        "i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x", "xi", "xii",
    ];
    let name = name.to_ascii_lowercase();
    let at = ENGLISH
        .iter()
        .position(|m| name.get(..3) == Some(m))
        .or_else(|| ROMAN.iter().position(|m| name == *m))?;
    Some(at as u32 + 1)
}

/// The value of `raw` in a date or time format, or `None` if it isn't one.
///
/// Kinder than PSPP in two ways: `DATETIME` and `YMDHMS` take a date without a
/// time as midnight, and `YMDHMS` takes ISO 8601's `T` between the two.
pub(crate) fn parse(raw: &str, kind: FormatKind, decimal: char) -> Option<f64> {
    let template = template(kind, 0)?;
    let mut input = Input(raw.trim());
    let length = input.0.len();
    let (mut year, mut month, mut day, mut yday) = (None, 1, 1, 1);
    let (mut negative, mut signed) = (false, false);
    let mut time = 0.0;
    let mut parts = runs(template).peekable();
    while let Some((letter, count)) = parts.next() {
        if matches!(letter, b'D' | b'H' | b'M') && !signed {
            signed = true;
            negative = input.0.starts_with('-');
            if negative || input.0.starts_with('+') {
                input.0 = &input.0[1..];
            }
        }
        match letter {
            b'd' if count < 3 => day = input.one_of(1..=31)? as u32,
            b'd' => {
                let before = input.0.len();
                yday = input.digits(3).filter(|n| (1..=366).contains(n))?;
                if before - input.0.len() != 3 {
                    return None;
                }
            }
            b'm' => month = input.month()?,
            b'y' => {
                let max = match parts.peek() {
                    Some((next, _)) if next.is_ascii_alphabetic() => {
                        if length >= template.len() + 2 { 4 } else { 2 }
                    }
                    _ => 18,
                };
                year = Some(input.year(max)?);
            }
            b'q' => month = (input.one_of(1..=4)? as u32 - 1) * 3 + 1,
            b'w' => yday = (input.one_of(1..=53)? - 1) * 7 + 1,
            b'D' => time += input.digits(18)? as f64 * 86_400.0,
            b'H' => time += input.digits(18)? as f64 * 3600.0,
            b'M' => time += input.minutes(kind, decimal)?,
            b'-' | b'/' | b'.' => {
                if !input.skip(&['-', '/', '.', ',', ' ', '\t']) {
                    return None;
                }
            }
            b':' => {
                if !input.time_delimiter() {
                    return None;
                }
            }
            b' ' if kind == FormatKind::MoYr => {
                if !input.skip(&['-', '/', '.', ',', ' ', '\t']) {
                    return None;
                }
            }
            b' ' => {
                input.skip(&[' ', '\t']);
                if year.is_some() && input.0.is_empty() {
                    break;
                }
                if kind == FormatKind::YmdHms && input.0.starts_with(['T', 't']) {
                    input.0 = &input.0[1..];
                }
            }
            _ => {
                let wanted = letter as char;
                if !input.first()?.eq_ignore_ascii_case(&wanted) {
                    return None;
                }
                input.0 = &input.0[1..];
            }
        }
    }
    if !input.0.is_empty() {
        return None;
    }
    let date = match year {
        None => 0.0,
        Some(y) => {
            let days = days_from_civil(y, month, day) - SPSS_EPOCH_DAYS;
            if days < 1 {
                return None;
            }
            (days + yday - 1) as f64 * 86_400.0
        }
    };
    Some(if negative { date - time } else { date + time })
}

/// `value` in a date or time format, right-aligned; `None` if it isn't a date.
pub(crate) fn print(value: f64, format: Format) -> Option<String> {
    let width = format.width as usize;
    let overflow = || Some("*".repeat(width.max(1)));
    let mut rest = value;
    let (mut year, mut month, mut day, mut yday) = (0, 0, 0, 0);
    if !is_clock(format.kind) {
        if value <= 0.0 {
            return None;
        }
        let days = (value / 86_400.0) as i64 + SPSS_EPOCH_DAYS;
        (year, month, day) = civil_from_days(days);
        yday = days - days_from_civil(year, 1, 1) + 1;
        rest = value % 86_400.0;
    }
    let mut out = String::new();
    for (letter, count) in runs(template(format.kind, width)?) {
        if matches!(letter, b'D' | b'H' | b'M') && rest < 0.0 {
            out.push('-');
            rest = -rest;
        }
        match letter {
            b'd' if count < 3 => out += &format!("{day:02}"),
            b'd' => out += &format!("{yday:03}"),
            b'm' if count < 3 => out += &format!("{month:02}"),
            b'm' => out += crate::format::MONTHS_ABBR[month as usize - 1],
            b'y' if count >= 4 && year <= 9999 => out += &format!("{year:04}"),
            b'y' if count >= 4 => {
                if !matches!(format.kind, FormatKind::DateTime | FormatKind::YmdHms) {
                    return overflow();
                }
                out += "****";
            }
            b'y' => {
                if !(0..100).contains(&(year - epoch())) {
                    return overflow();
                }
                out += &format!("{:02}", year % 100);
            }
            b'q' => out += &((month - 1) / 3 + 1).to_string(),
            b'w' => out += &format!("{:2}", (yday - 1) / 7 + 1),
            b'D' => {
                out += &(rest / 86_400.0).floor().to_string();
                rest %= 86_400.0;
            }
            b'H' => {
                out += &format!("{:02}", (rest / 3600.0).floor());
                rest %= 3600.0;
            }
            b'M' => {
                out += &format!("{:02}", (rest / 60.0).floor());
                rest %= 60.0;
                // What is left of the width decides whether seconds show.
                let Some(room) = width.checked_sub(out.len()) else {
                    return overflow();
                };
                if format.kind == FormatKind::MTime && room < 3 {
                    return overflow();
                }
                if room >= 5 && format.decimals > 0 {
                    let d = (format.decimals as usize).min(room - 4);
                    out += &format!(":{rest:0w$.d$}", w = d + 3);
                } else if room >= 3 {
                    out += &format!(":{:02}", rest.floor());
                }
                break;
            }
            other => out.push(other as char),
        }
    }
    Some(format!("{out:>width$}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn civil(y: i64, m: u32, d: u32) -> Option<f64> {
        Some((days_from_civil(y, m, d) - SPSS_EPOCH_DAYS) as f64 * 86_400.0)
    }

    #[test]
    fn two_digit_years_follow_the_epoch() {
        set_epoch(None);
        let first = epoch();
        assert!((1957..2000).contains(&first), "{first}");
        assert_eq!(
            parse("12/05/65", FormatKind::Edate, '.'),
            civil(1965, 5, 12)
        );
        assert_eq!(
            parse("12/05/26", FormatKind::Edate, '.'),
            civil(2026, 5, 12)
        );
        set_epoch(Some(1900));
        assert_eq!(
            parse("12/05/26", FormatKind::Edate, '.'),
            civil(1926, 5, 12)
        );
        set_epoch(Some(1980));
        assert_eq!(
            parse("12/05/79", FormatKind::Edate, '.'),
            civil(2079, 5, 12)
        );
        // Outside the epoch, two digits would mean another year.
        let old = civil(1950, 1, 1).unwrap();
        assert_eq!(
            print(old, Format::new(FormatKind::Date, 9, 0)).unwrap(),
            "*********"
        );
        set_epoch(None);
    }

    #[test]
    fn kinder_than_pspp() {
        let noon = civil(2026, 12, 28).map(|d| d + 43_200.0);
        assert_eq!(parse("2026-12-28T12:00:00", FormatKind::YmdHms, '.'), noon);
        assert_eq!(
            parse("2026-12-28", FormatKind::YmdHms, '.'),
            civil(2026, 12, 28)
        );
        assert_eq!(
            parse("28-DEC-2026", FormatKind::DateTime, '.'),
            civil(2026, 12, 28)
        );
    }

    #[test]
    fn what_is_not_a_date() {
        for (raw, kind) in [
            ("25/12/2026", FormatKind::Adate),
            ("12/25/2026 10:00", FormatKind::Adate),
            ("0/1/2026", FormatKind::Edate),
            ("5 Q 2026", FormatKind::QYr),
            ("2026400", FormatKind::JDate),
            ("10:75", FormatKind::Time),
            ("10", FormatKind::Time),
            ("é/1/2026", FormatKind::Edate),
            ("", FormatKind::Date),
        ] {
            assert_eq!(parse(raw, kind, '.'), None, "{raw}");
        }
    }
}
