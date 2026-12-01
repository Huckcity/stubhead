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
fn fixed(
    value: f64,
    width: usize,
    decimals: usize,
    decimal_char: char,
    grouping: Option<char>,
    prefix: Option<char>,
    suffix: Option<char>,
) -> String {
    let mut d = decimals;
    loop {
        let rounded = round_half_away(value, d);
        let magnitude = rounded.abs();
        let mut body = format!("{:.*}", d, magnitude);
        // SPSS omits the leading zero before the decimal point (" .50").
        if d > 0 && body.starts_with("0.") {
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
    let w = format.width as usize;
    let d = format.decimals as usize;
    if value.is_nan() {
        let dot_ofs = 1;
        let idx = w.saturating_sub(d + dot_ofs);
        let len = w.max(1);
        let mut buf = vec![' '; len];
        buf[idx.min(len - 1)] = '.';
        return buf.into_iter().collect::<String>().trim_start().to_string();
    }
    if !value.is_finite() {
        let text = if value > 0.0 {
            "+Infinity"
        } else {
            "-Infinity"
        };
        if w >= 3 {
            return format!("{text:>w$}").trim_start().to_string();
        }
        return "*".repeat(w.max(1));
    }
    let out = match format.kind {
        FormatKind::F => fixed(value, w, d, '.', None, None, None),
        FormatKind::Comma => fixed(value, w, d, '.', Some(','), None, None),
        FormatKind::Dot => fixed(value, w, d, ',', Some('.'), None, None),
        FormatKind::Dollar => fixed(value, w, d, '.', Some(','), Some('$'), None),
        FormatKind::Pct => fixed(value * 100.0, w, d, '.', Some(','), None, Some('%')),
        FormatKind::N => fixed(value, w, d, '.', Some(','), None, None),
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
    out.trim_start().to_string()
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
