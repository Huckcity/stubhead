//! SPSS `NPAR TESTS` nonparametric procedures:
//! Binomial, Chi-Square, Wilcoxon, Runs, Friedman, Mann-Whitney, McNemar,
//! One-Sample Kolmogorov-Smirnov, Median, and Jonckheere-Terpstra.

use std::collections::BTreeMap;

use stubhead_core::{
    Cell, Command, Dataset, Error, Format, OutputItem, Result, Table, Token, TokenKind, Value,
};

use crate::Runtime;
use crate::commands::Cur;
use crate::format::format_num;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MissingMode {
    Analysis,
    Listwise,
    Include,
}

#[derive(Clone, Copy)]
struct NparOpts {
    missing: MissingMode,
    include_user_missing: bool,
    exact: bool,
    descriptives: bool,
    default_dec: u8,
}

pub fn run(rt: &mut Runtime, cmd: &Command) -> Result<()> {
    rt.flush()?;
    let mut cur = Cur::new(&cmd.tokens);
    // Optional `TESTS` or `TEST` keyword.
    if let Some(w) = cur.peek_word()
        && matches!(w.to_ascii_uppercase().as_str(), "TESTS" | "TEST")
    {
        cur.next();
    }

    // Split into subcommands delimited by `/` (leading bare subcommand allowed).
    let mut subcmds: Vec<(String, Vec<Token>)> = Vec::new();
    let rest = cur.rest();
    let mut pos = 0usize;
    while pos < rest.len() {
        if matches!(rest[pos].kind, TokenKind::Punct('/')) {
            pos += 1;
            continue;
        }
        // Read subcommand name, merging hyphenated names like M-W, K-S, JONCKHEERE-TERPSTRA.
        let Some(first_w) = rest[pos].word() else {
            pos += 1;
            continue;
        };
        let mut name = first_w.to_ascii_uppercase();
        pos += 1;
        while pos + 1 < rest.len()
            && matches!(rest[pos].kind, TokenKind::Punct('-'))
            && let Some(next_w) = rest[pos + 1].word()
        {
            name.push('-');
            name.push_str(&next_w.to_ascii_uppercase());
            pos += 2;
        }
        let name = canonical_subcommand(&name);
        let mut args = Vec::new();
        while pos < rest.len() && !matches!(rest[pos].kind, TokenKind::Punct('/')) {
            args.push(rest[pos].clone());
            pos += 1;
        }
        subcmds.push((name, args));
    }

    let mut opts = NparOpts {
        missing: MissingMode::Analysis,
        include_user_missing: rt.session.settings.include_user_missing,
        exact: false,
        descriptives: false,
        default_dec: rt.default_format.decimals,
    };

    // First pass: extract global option subcommands (/MISSING, /METHOD, /STATISTICS, /EXPECTED).
    let mut expected_vals: Option<Vec<f64>> = None;
    for (name, args) in &subcmds {
        match name.as_str() {
            "MISSING" | "MIS" => {
                for t in args {
                    if let Some(w) = t.word() {
                        match w.to_ascii_uppercase().as_str() {
                            "LISTWISE" => opts.missing = MissingMode::Listwise,
                            "INCLUDE" => {
                                opts.missing = MissingMode::Include;
                                opts.include_user_missing = true;
                            }
                            "ANALYSIS" => opts.missing = MissingMode::Analysis,
                            _ => {}
                        }
                    }
                }
            }
            "METHOD" => {
                for t in args {
                    if let Some(w) = t.word()
                        && w.eq_ignore_ascii_case("EXACT")
                    {
                        opts.exact = true;
                    }
                }
            }
            "STATISTICS" | "STAT" => {
                for t in args {
                    if let Some(w) = t.word() {
                        let u = w.to_ascii_uppercase();
                        if u == "DESCRIPTIVES" || u == "ALL" {
                            opts.descriptives = true;
                        }
                    }
                }
            }
            "EXPECTED" => {
                let mut vals = Vec::new();
                let mut c = Cur::new(args);
                c.match_assign();
                while !c.at_end() {
                    if c.match_punct(',') {
                        continue;
                    }
                    if let Some(n) = read_signed_num(&mut c) {
                        vals.push(n);
                    } else {
                        c.next();
                    }
                }
                if !vals.is_empty() {
                    expected_vals = Some(vals);
                }
            }
            _ => {}
        }
    }

    // Collect all variables referenced across tests for LISTWISE / DESCRIPTIVES.
    let mut all_test_vars: Vec<usize> = Vec::new();
    let data = rt.data().clone();
    for (name, args) in &subcmds {
        if matches!(
            name.as_str(),
            "MISSING" | "MIS" | "METHOD" | "STATISTICS" | "STAT" | "EXPECTED"
        ) {
            continue;
        }
        for tok in args {
            if let Some(w) = tok.word()
                && let Some(idx) = data.dict.by_name(w)
                && !all_test_vars.contains(&idx)
            {
                all_test_vars.push(idx);
            }
        }
    }

    let listwise_mask: Option<Vec<bool>> = if opts.missing == MissingMode::Listwise {
        let n = data.n_cases();
        Some(
            (0..n)
                .map(|c| {
                    all_test_vars
                        .iter()
                        .all(|&idx| valid_num(&data, idx, c, opts.include_user_missing).is_some())
                })
                .collect(),
        )
    } else {
        None
    };

    // Second pass: execute each test subcommand in order.
    let mut tables: Vec<Table> = Vec::new();
    for (name, args) in &subcmds {
        match name.as_str() {
            "BINOMIAL" => {
                run_binomial(&data, args, opts, listwise_mask.as_deref(), &mut tables)?;
            }
            "CHISQUARE" | "CHI-SQUARE" => {
                run_chisquare(
                    &data,
                    args,
                    expected_vals.as_deref(),
                    opts,
                    listwise_mask.as_deref(),
                    &mut tables,
                )?;
            }
            "WILCOXON" => {
                run_wilcoxon(&data, args, opts, listwise_mask.as_deref(), &mut tables)?;
            }
            "RUNS" => {
                run_runs(&data, args, opts, listwise_mask.as_deref(), &mut tables)?;
            }
            "FRIEDMAN" => {
                run_friedman(&data, args, opts, listwise_mask.as_deref(), &mut tables)?;
            }
            "M-W" | "MANN-WHITNEY" => {
                run_mann_whitney(&data, args, opts, listwise_mask.as_deref(), &mut tables)?;
            }
            "MCNEMAR" => {
                run_mcnemar(&data, args, opts, listwise_mask.as_deref(), &mut tables)?;
            }
            "K-S" | "KOLMOGOROV-SMIRNOV" => {
                run_ks(&data, args, opts, listwise_mask.as_deref(), &mut tables)?;
            }
            "MEDIAN" => {
                run_median(&data, args, opts, listwise_mask.as_deref(), &mut tables)?;
            }
            "JONCKHEERE-TERPSTRA" | "J-T" => {
                run_jt(&data, args, opts, listwise_mask.as_deref(), &mut tables)?;
            }
            "MISSING" | "MIS" | "METHOD" | "STATISTICS" | "STAT" | "EXPECTED" => {}
            other => {
                return Err(Error::semantic(format!(
                    "NPAR TESTS: unsupported subcommand {other}"
                )));
            }
        }
    }

    if opts.descriptives && !all_test_vars.is_empty() {
        tables.push(build_descriptives_table(
            &data,
            &all_test_vars,
            opts,
            listwise_mask.as_deref(),
        ));
    }

    for table in tables {
        rt.session.emit(OutputItem::Table(table));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers

fn read_signed_num(cur: &mut Cur) -> Option<f64> {
    if cur.match_punct('-') {
        cur.number().map(|x| -x)
    } else {
        let _ = cur.match_punct('+');
        cur.number()
    }
}

fn valid_num(data: &Dataset, idx: usize, case: usize, include_user_missing: bool) -> Option<f64> {
    let v = match data.value(idx, case) {
        Some(Value::Num(x)) => x,
        _ => return None,
    };
    if v.is_nan() {
        return None;
    }
    if !include_user_missing && data.dict.vars[idx].missing.is_missing_num(v) {
        return None;
    }
    Some(v)
}

/// NPAR TESTS subcommands that abbreviate to three or more letters, as in
/// SPSS and PSPP (`/CHI`, `/WIL`, `/MED`). Hyphenated names are exact.
const SUBCOMMANDS: &[&str] = &[
    "BINOMIAL",
    "CHISQUARE",
    "COCHRAN",
    "FRIEDMAN",
    "KENDALL",
    "KOLMOGOROV-SMIRNOV",
    "KRUSKAL-WALLIS",
    "MANN-WHITNEY",
    "MCNEMAR",
    "MEDIAN",
    "MISSING",
    "METHOD",
    "RUNS",
    "SIGN",
    "STATISTICS",
    "WILCOXON",
    "JONCKHEERE-TERPSTRA",
    "EXPECTED",
];

fn canonical_subcommand(name: &str) -> String {
    if name.contains('-') || SUBCOMMANDS.contains(&name) {
        return name.to_string();
    }
    let hits: Vec<&&str> = SUBCOMMANDS
        .iter()
        .filter(|k| !k.contains('-') && crate::commands::keyword_matches(name, k))
        .collect();
    match hits.as_slice() {
        [one] => one.to_string(),
        _ => name.to_string(),
    }
}

fn case_weight(data: &Dataset, case: usize) -> Option<f64> {
    match data.dict.weight {
        Some(wi) => match data.value(wi, case) {
            Some(Value::Num(w)) if w > 0.0 && w.is_finite() => Some(w),
            _ => None,
        },
        None => Some(1.0),
    }
}

fn weight_decimals(data: &Dataset) -> u8 {
    match data.dict.weight {
        Some(wi) => data.dict.vars[wi].print_format.decimals,
        None => 0,
    }
}

fn var_display_name(data: &Dataset, idx: usize) -> String {
    let v = &data.dict.vars[idx];
    if !v.label.is_empty() {
        v.label.clone()
    } else {
        v.name.clone()
    }
}

fn val_display(data: &Dataset, idx: usize, val: f64) -> String {
    let v = &data.dict.vars[idx];
    if let Some(vl) = &v.value_labels
        && let Some(lbl) = vl.get_num(val)
    {
        return lbl.to_string();
    }
    format_num(v.print_format, val).trim().to_string()
}

fn fmt_val(fmt: Format, val: f64) -> String {
    format_num(fmt, val).trim().to_string()
}

fn num_cell(val: f64, dec: u8) -> Cell {
    if val.is_nan() {
        Cell::Text(".".to_string())
    } else {
        Cell::Num(val, dec)
    }
}

fn parse_var_names(data: &Dataset, cur: &mut Cur, stop_words: &[&str]) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    while !cur.at_end() && !cur.peek_punct('(') && !cur.peek_punct('/') {
        if cur.match_punct(',') {
            continue;
        }
        let Some(w) = cur.peek_word() else {
            break;
        };
        if stop_words.iter().any(|sw| w.eq_ignore_ascii_case(sw)) {
            break;
        }
        let w = cur.word().unwrap();
        if w.eq_ignore_ascii_case("ALL") {
            for (idx, v) in data.dict.vars.iter().enumerate() {
                if v.is_numeric() && !out.contains(&idx) {
                    out.push(idx);
                }
            }
            continue;
        }
        let start = data
            .dict
            .by_name(w)
            .ok_or_else(|| Error::semantic(format!("unknown variable {w}")))?;
        if cur.match_id("TO") {
            let end_w = cur
                .word()
                .ok_or_else(|| Error::semantic("variable name expected after TO".to_string()))?;
            let end = data
                .dict
                .by_name(end_w)
                .ok_or_else(|| Error::semantic(format!("unknown variable {end_w}")))?;
            let (lo, hi) = if start <= end {
                (start, end)
            } else {
                (end, start)
            };
            for idx in lo..=hi {
                out.push(idx);
            }
        } else {
            out.push(start);
        }
    }
    Ok(out)
}

fn parse_paired_vars(data: &Dataset, args: &[Token]) -> Result<Vec<(usize, usize)>> {
    let mut cur = Cur::new(args);
    cur.match_assign();
    let left = parse_var_names(data, &mut cur, &["WITH"])?;
    let mut pairs = Vec::new();
    if cur.match_id("WITH") {
        let right = parse_var_names(data, &mut cur, &[])?;
        let mut paired = false;
        if cur.match_punct('(') {
            if cur.match_id("PAIRED") {
                paired = true;
            }
            while !cur.at_end() && !cur.match_punct(')') {
                cur.next();
            }
        }
        if paired {
            for (&a, &b) in left.iter().zip(right.iter()) {
                pairs.push((a, b));
            }
        } else {
            for &a in &left {
                for &b in &right {
                    pairs.push((a, b));
                }
            }
        }
    } else {
        for i in 0..left.len() {
            for j in (i + 1)..left.len() {
                pairs.push((left[i], left[j]));
            }
        }
    }
    Ok(pairs)
}

fn parse_by_spec(data: &Dataset, args: &[Token]) -> Result<(Vec<usize>, usize, f64, f64)> {
    let mut cur = Cur::new(args);
    cur.match_assign();
    let vars = parse_var_names(data, &mut cur, &["BY"])?;
    cur.match_id("BY");
    let grp_w = cur
        .word()
        .ok_or_else(|| Error::semantic("grouping variable expected after BY".to_string()))?;
    let grp_idx = data
        .dict
        .by_name(grp_w)
        .ok_or_else(|| Error::semantic(format!("unknown variable {grp_w}")))?;
    cur.expect_punct('(')?;
    let g1 = read_signed_num(&mut cur)
        .ok_or_else(|| Error::semantic("first group value expected".to_string()))?;
    cur.match_punct(',');
    let g2 = read_signed_num(&mut cur)
        .ok_or_else(|| Error::semantic("second group value expected".to_string()))?;
    while !cur.at_end() && !cur.match_punct(')') {
        cur.next();
    }
    Ok((vars, grp_idx, g1, g2))
}

fn build_descriptives_table(
    data: &Dataset,
    vars: &[usize],
    opts: NparOpts,
    mask: Option<&[bool]>,
) -> Table {
    let wdec = weight_decimals(data);
    let mut table = Table::new(
        "Descriptive Statistics",
        vec![
            String::new(),
            "N".into(),
            "Mean".into(),
            "Std. Deviation".into(),
            "Minimum".into(),
            "Maximum".into(),
        ],
    );
    let n_cases = data.n_cases();
    for &idx in vars {
        let mut sw = 0.0f64;
        let mut sx = 0.0f64;
        let mut sx2 = 0.0f64;
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        for c in 0..n_cases {
            if mask.is_some_and(|m| !m[c]) {
                continue;
            }
            let Some(w) = case_weight(data, c) else {
                continue;
            };
            let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                continue;
            };
            sw += w;
            sx += w * x;
            sx2 += w * x * x;
            if x < min_v {
                min_v = x;
            }
            if x > max_v {
                max_v = x;
            }
        }
        let mean = if sw > 0.0 { sx / sw } else { f64::NAN };
        let sd = if sw > 1.0 {
            let var = (sx2 - sw * mean * mean) / (sw - 1.0);
            if var >= 0.0 { var.sqrt() } else { 0.0 }
        } else {
            f64::NAN
        };
        let d = data.dict.vars[idx].print_format.decimals;
        table.push_row(vec![
            Cell::Text(var_display_name(data, idx)),
            num_cell(sw, wdec),
            num_cell(mean, d),
            num_cell(sd, d),
            if min_v.is_finite() {
                num_cell(min_v, d)
            } else {
                Cell::Text(".".into())
            },
            if max_v.is_finite() {
                num_cell(max_v, d)
            } else {
                Cell::Text(".".into())
            },
        ]);
    }
    table
}

// ---------------------------------------------------------------------------
// Statistical distribution functions

fn ln_gamma(z: f64) -> f64 {
    // Lanczos approximation (g = 7, n = 9), accurate to ~1e-15.
    const P: [f64; 9] = [
        0.9999999999998099,
        676.5203681218851,
        -1259.1392167224028,
        771.3234287776531,
        -176.6150291621406,
        12.507343278686905,
        -0.13857109526572012,
        9.984369578019572e-6,
        1.5056327351493116e-7,
    ];
    let z = z - 1.0;
    let mut x = P[0];
    for (i, &c) in P.iter().enumerate().skip(1) {
        x += c / (z + i as f64);
    }
    let t = z + 7.5;
    0.5 * (2.0 * std::f64::consts::PI).ln() + (z + 0.5) * t.ln() - t + x.ln()
}

fn binom_pmf(k: u64, n: u64, p: f64) -> f64 {
    if k > n {
        return 0.0;
    }
    if p <= 0.0 {
        return if k == 0 { 1.0 } else { 0.0 };
    }
    if p >= 1.0 {
        return if k == n { 1.0 } else { 0.0 };
    }
    let log_c =
        ln_gamma(n as f64 + 1.0) - ln_gamma(k as f64 + 1.0) - ln_gamma((n - k) as f64 + 1.0);
    (log_c + (k as f64) * p.ln() + ((n - k) as f64) * (1.0 - p).ln()).exp()
}

fn binom_cdf(k: u64, n: u64, p: f64) -> f64 {
    let mut sum = 0.0;
    for i in 0..=k.min(n) {
        sum += binom_pmf(i, n, p);
    }
    sum.min(1.0)
}

fn binom_sf(k: u64, n: u64, p: f64) -> f64 {
    let mut sum = 0.0;
    for i in k..=n {
        sum += binom_pmf(i, n, p);
    }
    sum.min(1.0)
}

fn erf_approx(x: f64) -> f64 {
    // Abramowitz & Stegun 7.1.26, max error 1.5e-7.
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let y = 1.0
        - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t
            + 0.254829592)
            * t
            * (-x * x).exp();
    sign * y
}

fn normal_cdf(x: f64) -> f64 {
    0.5 * (1.0 + erf_approx(x / std::f64::consts::SQRT_2))
}

fn normal_two_tailed(z: f64) -> f64 {
    (2.0 * normal_cdf(-z.abs())).clamp(0.0, 1.0)
}

/// Upper tail probability P(Chi^2_df >= x) via regularized upper incomplete gamma Q(df/2, x/2).
fn chi2_sf(x: f64, df: usize) -> f64 {
    if df == 0 || !x.is_finite() {
        return f64::NAN;
    }
    if x <= 0.0 {
        return 1.0;
    }
    let a = df as f64 / 2.0;
    let z = x / 2.0;
    if z < a + 1.0 {
        // Series representation for P(a, z), return 1 - P.
        let mut ap = a;
        let mut sum = 1.0 / a;
        let mut del = sum;
        for _ in 0..200 {
            ap += 1.0;
            del *= z / ap;
            sum += del;
            if del.abs() < sum.abs() * 1e-14 {
                break;
            }
        }
        let p = sum * (-z + a * z.ln() - ln_gamma(a)).exp();
        (1.0 - p).clamp(0.0, 1.0)
    } else {
        // Continued fraction (Lentz's method) for Q(a, z).
        let mut b = z + 1.0 - a;
        let mut c = 1.0 / 1e-30;
        let mut d = 1.0 / b;
        let mut h = d;
        for i in 1..=200 {
            let an = -(i as f64) * (i as f64 - a);
            b += 2.0;
            d = an * d + b;
            if d.abs() < 1e-30 {
                d = 1e-30;
            }
            c = b + an / c;
            if c.abs() < 1e-30 {
                c = 1e-30;
            }
            d = 1.0 / d;
            let del = d * c;
            h *= del;
            if (del - 1.0).abs() < 1e-14 {
                break;
            }
        }
        (h * (-z + a * z.ln() - ln_gamma(a)).exp()).clamp(0.0, 1.0)
    }
}

fn ks_asymp_sig(z: f64) -> f64 {
    if z < 0.27 {
        1.0
    } else if z < 1.0 {
        let q = (-1.233701 / (z * z)).exp();
        (1.0 - (2.506628 / z) * (q + q.powi(9) + q.powi(25))).clamp(0.0, 1.0)
    } else if z < 3.1 {
        let q = (-2.0 * z * z).exp();
        (2.0 * (q - q.powi(4) + q.powi(9) - q.powi(16))).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

// ---------------------------------------------------------------------------
// 1. BINOMIAL

fn run_binomial(
    data: &Dataset,
    args: &[Token],
    opts: NparOpts,
    mask: Option<&[bool]>,
    tables: &mut Vec<Table>,
) -> Result<()> {
    let mut cur = Cur::new(args);
    let mut prop = 0.5f64;
    if cur.match_punct('(') {
        if let Some(p) = read_signed_num(&mut cur) {
            prop = p;
        }
        while !cur.at_end() && !cur.match_punct(')') {
            cur.next();
        }
    }
    cur.match_assign();
    let vars = parse_var_names(data, &mut cur, &[])?;

    enum SplitSpec {
        Auto,
        Cutpoint(f64),
        Pair(f64, f64),
    }
    let mut split = SplitSpec::Auto;
    if cur.match_punct('(') {
        if let Some(v1) = read_signed_num(&mut cur) {
            cur.match_punct(',');
            if let Some(v2) = read_signed_num(&mut cur) {
                split = SplitSpec::Pair(v1, v2);
            } else {
                split = SplitSpec::Cutpoint(v1);
            }
        }
        while !cur.at_end() && !cur.match_punct(')') {
            cur.next();
        }
    }

    let sig_header = if (prop - 0.5).abs() < 1e-12 {
        "Exact Sig. (2-tailed)"
    } else {
        "Exact Sig. (1-tailed)"
    };
    let mut table = Table::new(
        "Binomial Test",
        vec![
            String::new(),
            String::new(),
            "Category".into(),
            "N".into(),
            "Observed Prop.".into(),
            "Test Prop.".into(),
            sig_header.into(),
        ],
    );
    let wdec = weight_decimals(data);
    let n_cases = data.n_cases();

    for &idx in &vars {
        let mut n1 = 0.0f64;
        let mut n2 = 0.0f64;
        let (cat1, cat2) = match split {
            SplitSpec::Cutpoint(cut) => {
                for c in 0..n_cases {
                    if mask.is_some_and(|m| !m[c]) {
                        continue;
                    }
                    let Some(w) = case_weight(data, c) else {
                        continue;
                    };
                    let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                        continue;
                    };
                    if x <= cut {
                        n1 += w;
                    } else {
                        n2 += w;
                    }
                }
                let cut_s = if (cut - cut.round()).abs() < 1e-12 {
                    format!("{}", cut.round() as i64)
                } else {
                    format!("{cut}")
                };
                (format!("<= {cut_s}"), String::new())
            }
            SplitSpec::Pair(v1, v2) => {
                for c in 0..n_cases {
                    if mask.is_some_and(|m| !m[c]) {
                        continue;
                    }
                    let Some(w) = case_weight(data, c) else {
                        continue;
                    };
                    let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                        continue;
                    };
                    if (x - v1).abs() < 1e-12 {
                        n1 += w;
                    } else if (x - v2).abs() < 1e-12 {
                        n2 += w;
                    }
                }
                (val_display(data, idx, v1), val_display(data, idx, v2))
            }
            SplitSpec::Auto => {
                let mut distinct: Vec<f64> = Vec::new();
                let mut counts: Vec<f64> = Vec::new();
                for c in 0..n_cases {
                    if mask.is_some_and(|m| !m[c]) {
                        continue;
                    }
                    let Some(w) = case_weight(data, c) else {
                        continue;
                    };
                    let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                        continue;
                    };
                    if let Some(pos) = distinct.iter().position(|&d| (d - x).abs() < 1e-12) {
                        counts[pos] += w;
                    } else {
                        distinct.push(x);
                        counts.push(w);
                    }
                }
                n1 = counts.first().copied().unwrap_or(0.0);
                n2 = counts.get(1).copied().unwrap_or(0.0);
                let c1 = distinct
                    .first()
                    .map(|&v| val_display(data, idx, v))
                    .unwrap_or_default();
                let c2 = distinct
                    .get(1)
                    .map(|&v| val_display(data, idx, v))
                    .unwrap_or_default();
                (c1, c2)
            }
        };

        let total = n1 + n2;
        let obs1 = if total > 0.0 { n1 / total } else { f64::NAN };
        let obs2 = if total > 0.0 { n2 / total } else { f64::NAN };
        let k1 = n1.round() as u64;
        let k2 = n2.round() as u64;
        let n_tot = k1 + k2;
        let sig = if n_tot == 0 {
            f64::NAN
        } else if (prop - 0.5).abs() < 1e-12 {
            (2.0 * binom_cdf(k1.min(k2), n_tot, 0.5)).min(1.0)
        } else if obs1 <= prop {
            binom_cdf(k1, n_tot, prop)
        } else {
            binom_sf(k1, n_tot, prop)
        };

        let pdec = opts.default_dec.max(3);
        table.push_row(vec![
            Cell::Text(var_display_name(data, idx)),
            Cell::Text("Group 1".into()),
            Cell::Text(cat1),
            num_cell(n1, wdec),
            num_cell(obs1, pdec),
            num_cell(prop, pdec),
            num_cell(sig, 3),
        ]);
        table.push_row(vec![
            Cell::Empty,
            Cell::Text("Group 2".into()),
            if cat2.is_empty() {
                Cell::Empty
            } else {
                Cell::Text(cat2)
            },
            num_cell(n2, wdec),
            num_cell(obs2, pdec),
            Cell::Empty,
            Cell::Empty,
        ]);
        table.push_row(vec![
            Cell::Empty,
            Cell::Text("Total".into()),
            Cell::Empty,
            num_cell(total, wdec),
            num_cell(1.0, pdec),
            Cell::Empty,
            Cell::Empty,
        ]);
    }
    tables.push(table);
    Ok(())
}

// ---------------------------------------------------------------------------
// 2. CHISQUARE

fn run_chisquare(
    data: &Dataset,
    args: &[Token],
    expected_spec: Option<&[f64]>,
    opts: NparOpts,
    mask: Option<&[bool]>,
    tables: &mut Vec<Table>,
) -> Result<()> {
    let mut cur = Cur::new(args);
    cur.match_assign();
    let vars = parse_var_names(data, &mut cur, &[])?;
    let mut range: Option<(i64, i64)> = None;
    if cur.match_punct('(') {
        if let Some(lo) = read_signed_num(&mut cur) {
            cur.match_punct(',');
            if let Some(hi) = read_signed_num(&mut cur) {
                range = Some((lo.trunc() as i64, hi.trunc() as i64));
            }
        }
        while !cur.at_end() && !cur.match_punct(')') {
            cur.next();
        }
    }

    let wdec = weight_decimals(data);
    let n_cases = data.n_cases();
    let mut stats_rows: Vec<(String, f64, usize, f64)> = Vec::new();

    if let Some((lo, hi)) = range {
        // Combined Frequencies table across all vars.
        let k = (hi - lo + 1).max(0) as usize;
        let mut per_var: Vec<(usize, Vec<f64>, Vec<f64>, f64)> = Vec::new();
        for &idx in &vars {
            let mut obs = vec![0.0f64; k];
            for c in 0..n_cases {
                if mask.is_some_and(|m| !m[c]) {
                    continue;
                }
                let Some(w) = case_weight(data, c) else {
                    continue;
                };
                let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                    continue;
                };
                let iv = x.trunc() as i64;
                if iv >= lo && iv <= hi {
                    obs[(iv - lo) as usize] += w;
                }
            }
            let total: f64 = obs.iter().sum();
            let exp = compute_expected(k, total, expected_spec);
            let chi2: f64 = obs
                .iter()
                .zip(exp.iter())
                .map(|(&o, &e)| if e > 0.0 { (o - e).powi(2) / e } else { 0.0 })
                .sum();
            let df = k.saturating_sub(1);
            let sig = chi2_sf(chi2, df);
            stats_rows.push((var_display_name(data, idx), chi2, df, sig));
            per_var.push((idx, obs, exp, total));
        }

        let mut col_titles = vec![String::new()];
        for &(idx, _, _, _) in &per_var {
            col_titles.push(var_display_name(data, idx));
            col_titles.push(String::new());
            col_titles.push(String::new());
            col_titles.push(String::new());
        }
        let mut freq_table = Table::new("Frequencies", col_titles);
        let mut subhdr = vec![Cell::Empty];
        for _ in &per_var {
            subhdr.push(Cell::Text("Category".into()));
            subhdr.push(Cell::Text("Observed N".into()));
            subhdr.push(Cell::Text("Expected N".into()));
            subhdr.push(Cell::Text("Residual".into()));
        }
        freq_table.push_row(subhdr);

        for ci in 0..k {
            let cat_val = (lo + ci as i64) as f64;
            let mut row = vec![Cell::Num((ci + 1) as f64, 0)];
            for &(idx, ref obs, ref exp, _) in &per_var {
                row.push(Cell::Text(val_display(data, idx, cat_val)));
                row.push(num_cell(obs[ci], wdec));
                row.push(num_cell(exp[ci], opts.default_dec));
                row.push(num_cell(obs[ci] - exp[ci], opts.default_dec));
            }
            freq_table.push_row(row);
        }
        let mut total_row = vec![Cell::Text("Total".into())];
        for &(_, _, _, total) in &per_var {
            total_row.push(Cell::Empty);
            total_row.push(num_cell(total, wdec));
            total_row.push(Cell::Empty);
            total_row.push(Cell::Empty);
        }
        freq_table.push_row(total_row);
        tables.push(freq_table);
    } else {
        // Separate per-variable frequency tables.
        for &idx in &vars {
            let mut map: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
            for c in 0..n_cases {
                if mask.is_some_and(|m| !m[c]) {
                    continue;
                }
                let Some(w) = case_weight(data, c) else {
                    continue;
                };
                let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                    continue;
                };
                let key = (x * 1e9).round() as i64;
                map.entry(key).and_modify(|e| e.1 += w).or_insert((x, w));
            }
            let entries: Vec<(f64, f64)> = map.into_values().collect();
            let k = entries.len();
            let total: f64 = entries.iter().map(|e| e.1).sum();
            let exp = compute_expected(k, total, expected_spec);
            let mut chi2 = 0.0;
            let mut t = Table::new(
                var_display_name(data, idx),
                vec![
                    "Value".into(),
                    "Observed N".into(),
                    "Expected N".into(),
                    "Residual".into(),
                ],
            );
            for (i, &(val, obs)) in entries.iter().enumerate() {
                let e = exp[i];
                if e > 0.0 {
                    chi2 += (obs - e).powi(2) / e;
                }
                t.push_row(vec![
                    Cell::Text(val_display(data, idx, val)),
                    num_cell(obs, wdec),
                    num_cell(e, opts.default_dec),
                    num_cell(obs - e, opts.default_dec),
                ]);
            }
            t.push_row(vec![
                Cell::Text("Total".into()),
                num_cell(total, wdec),
                Cell::Empty,
                Cell::Empty,
            ]);
            tables.push(t);
            let df = k.saturating_sub(1);
            let sig = chi2_sf(chi2, df);
            stats_rows.push((var_display_name(data, idx), chi2, df, sig));
        }
    }

    let mut stat_table = Table::new(
        "Test Statistics",
        vec![
            String::new(),
            "Chi-square".into(),
            "df".into(),
            "Asymp. Sig.".into(),
        ],
    );
    for (name, chi2, df, sig) in stats_rows {
        stat_table.push_row(vec![
            Cell::Text(name),
            num_cell(chi2, opts.default_dec),
            Cell::Num(df as f64, 0),
            num_cell(sig, 3),
        ]);
    }
    tables.push(stat_table);
    Ok(())
}

fn compute_expected(k: usize, total: f64, spec: Option<&[f64]>) -> Vec<f64> {
    if k == 0 {
        return Vec::new();
    }
    if let Some(s) = spec
        && s.len() >= k
    {
        let sum_s: f64 = s[..k].iter().sum();
        if sum_s > 0.0 {
            return s[..k].iter().map(|&x| total * x / sum_s).collect();
        }
    }
    vec![total / (k as f64); k]
}

// ---------------------------------------------------------------------------
// 3. WILCOXON

fn run_wilcoxon(
    data: &Dataset,
    args: &[Token],
    opts: NparOpts,
    mask: Option<&[bool]>,
    tables: &mut Vec<Table>,
) -> Result<()> {
    let pairs = parse_paired_vars(data, args)?;
    let wdec = weight_decimals(data);
    let dec = opts.default_dec;
    let n_cases = data.n_cases();

    let mut ranks_table = Table::new(
        "Ranks",
        vec![
            String::new(),
            String::new(),
            "N".into(),
            "Mean Rank".into(),
            "Sum of Ranks".into(),
        ],
    );
    let mut pair_labels = Vec::new();
    let mut z_vals = Vec::new();
    let mut asymp_vals = Vec::new();
    let mut exact2_vals = Vec::new();
    let mut exact1_vals = Vec::new();

    for &(v1, v2) in &pairs {
        let label = format!(
            "{} - {}",
            var_display_name(data, v1),
            var_display_name(data, v2)
        );
        let mut diffs: Vec<(f64, i8, f64)> = Vec::new(); // (|diff|, sign of v1-v2, weight)
        let mut ties_w = 0.0f64;
        for c in 0..n_cases {
            if mask.is_some_and(|m| !m[c]) {
                continue;
            }
            let Some(w) = case_weight(data, c) else {
                continue;
            };
            let Some(x1) = valid_num(data, v1, c, opts.include_user_missing) else {
                continue;
            };
            let Some(x2) = valid_num(data, v2, c, opts.include_user_missing) else {
                continue;
            };
            let d = x1 - x2;
            if d.abs() < 1e-12 {
                ties_w += w;
            } else {
                diffs.push((d.abs(), if d < 0.0 { -1 } else { 1 }, w));
            }
        }
        diffs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        let mut neg_n = 0.0f64;
        let mut pos_n = 0.0f64;
        let mut neg_sum = 0.0f64;
        let mut pos_sum = 0.0f64;
        let mut tie_adj = 0.0f64;
        let mut unit_ranks: Vec<f64> = Vec::new();

        let mut pos = 0usize;
        let mut cum_w = 0.0f64;
        while pos < diffs.len() {
            let val = diffs[pos].0;
            let mut end = pos + 1;
            let mut grp_w = diffs[pos].2;
            while end < diffs.len() && (diffs[end].0 - val).abs() < 1e-12 {
                grp_w += diffs[end].2;
                end += 1;
            }
            let mean_rank = cum_w + (grp_w + 1.0) / 2.0;
            tie_adj += grp_w * grp_w * grp_w - grp_w;
            for item in &diffs[pos..end] {
                if item.1 < 0 {
                    neg_n += item.2;
                    neg_sum += item.2 * mean_rank;
                } else {
                    pos_n += item.2;
                    pos_sum += item.2 * mean_rank;
                }
                let reps = item.2.round() as usize;
                for _ in 0..reps {
                    unit_ranks.push(mean_rank);
                }
            }
            cum_w += grp_w;
            pos = end;
        }

        let total_n = neg_n + pos_n + ties_w;
        let neg_mean = if neg_n > 0.0 {
            neg_sum / neg_n
        } else {
            f64::NAN
        };
        let pos_mean = if pos_n > 0.0 {
            pos_sum / pos_n
        } else {
            f64::NAN
        };

        ranks_table.push_row(vec![
            Cell::Text(label.clone()),
            Cell::Text("Negative Ranks".into()),
            num_cell(neg_n, wdec),
            num_cell(neg_mean, dec),
            num_cell(neg_sum, dec),
        ]);
        ranks_table.push_row(vec![
            Cell::Empty,
            Cell::Text("Positive Ranks".into()),
            num_cell(pos_n, wdec),
            num_cell(pos_mean, dec),
            num_cell(pos_sum, dec),
        ]);
        ranks_table.push_row(vec![
            Cell::Empty,
            Cell::Text("Ties".into()),
            num_cell(ties_w, wdec),
            Cell::Empty,
            Cell::Empty,
        ]);
        ranks_table.push_row(vec![
            Cell::Empty,
            Cell::Text("Total".into()),
            num_cell(total_n, wdec),
            Cell::Empty,
            Cell::Empty,
        ]);

        let n_nz = neg_n + pos_n;
        let w_stat = neg_sum.min(pos_sum);
        let mu = n_nz * (n_nz + 1.0) / 4.0;
        let var = n_nz * (n_nz + 1.0) * (2.0 * n_nz + 1.0) / 24.0 - tie_adj / 48.0;
        let z = if var > 0.0 {
            (w_stat - mu) / var.sqrt()
        } else {
            0.0
        };
        let asymp = normal_two_tailed(z);
        pair_labels.push(label);
        z_vals.push(z);
        asymp_vals.push(asymp);

        if opts.exact {
            let p1 = wilcoxon_exact_one_tailed(n_nz.round() as usize, w_stat);
            let p2 = (2.0 * p1).min(1.0);
            exact1_vals.push(p1);
            exact2_vals.push(p2);
        }
    }

    tables.push(ranks_table);

    let mut cols = vec![String::new()];
    cols.extend(pair_labels);
    let mut stat_table = Table::new("Test Statistics", cols);
    let mut z_row = vec![Cell::Text("Z".into())];
    for &z in &z_vals {
        z_row.push(num_cell(z, dec));
    }
    stat_table.push_row(z_row);

    let mut asymp_row = vec![Cell::Text("Asymp. Sig. (2-tailed)".into())];
    for &p in &asymp_vals {
        asymp_row.push(num_cell(p, 3));
    }
    stat_table.push_row(asymp_row);

    if opts.exact {
        let mut e2_row = vec![Cell::Text("Exact Sig. (2-tailed)".into())];
        for &p in &exact2_vals {
            e2_row.push(num_cell(p, 3));
        }
        stat_table.push_row(e2_row);
        let mut e1_row = vec![Cell::Text("Exact Sig. (1-tailed)".into())];
        for &p in &exact1_vals {
            e1_row.push(num_cell(p, 3));
        }
        stat_table.push_row(e1_row);
    }
    tables.push(stat_table);
    Ok(())
}

fn wilcoxon_exact_one_tailed(n: usize, w_stat: f64) -> f64 {
    if n == 0 {
        return 1.0;
    }
    let max_sum = n * (n + 1) / 2;
    let target = (w_stat.floor() as usize).min(max_sum);
    let mut dp = vec![0.0f64; max_sum + 1];
    dp[0] = 1.0;
    for r in 1..=n {
        for s in (r..=max_sum).rev() {
            dp[s] += dp[s - r];
        }
    }
    let total: f64 = dp.iter().sum();
    let le: f64 = dp.iter().take(target + 1).sum();
    (le / total).clamp(0.0, 1.0)
}

// ---------------------------------------------------------------------------
// 4. RUNS

fn run_runs(
    data: &Dataset,
    args: &[Token],
    opts: NparOpts,
    mask: Option<&[bool]>,
    tables: &mut Vec<Table>,
) -> Result<()> {
    let mut cur = Cur::new(args);
    enum CutMode {
        Mean,
        Median,
        Mode,
        Custom(f64),
    }
    let mut mode = CutMode::Median;
    if cur.match_punct('(') {
        if let Some(w) = cur.word() {
            match w.to_ascii_uppercase().as_str() {
                "MEAN" => mode = CutMode::Mean,
                "MEDIAN" => mode = CutMode::Median,
                "MODE" => mode = CutMode::Mode,
                _ => {}
            }
        } else if let Some(v) = read_signed_num(&mut cur) {
            mode = CutMode::Custom(v);
        }
        while !cur.at_end() && !cur.match_punct(')') {
            cur.next();
        }
    }
    cur.match_assign();
    let vars = parse_var_names(data, &mut cur, &[])?;

    let wdec = weight_decimals(data);
    let dec = opts.default_dec;
    let n_cases = data.n_cases();

    let mut cols = vec![String::new()];
    for &idx in &vars {
        cols.push(var_display_name(data, idx));
    }
    let mut table = Table::new("Runs Test", cols);
    let label_cut = match mode {
        CutMode::Median => "Test Value (median)",
        CutMode::Mean => "Test Value (mean)",
        CutMode::Mode => "Test Value (mode)",
        CutMode::Custom(_) => "Test Value",
    };

    let mut cut_row = vec![Cell::Text(label_cut.into())];
    let mut lt_row = vec![Cell::Text("Cases < Test Value".into())];
    let mut ge_row = vec![Cell::Text("Cases ≥ Test Value".into())];
    let mut tot_row = vec![Cell::Text("Total Cases".into())];
    let mut runs_row = vec![Cell::Text("Number of Runs".into())];
    let mut z_row = vec![Cell::Text("Z".into())];
    let mut sig_row = vec![Cell::Text("Asymp. Sig. (2-tailed)".into())];

    for &idx in &vars {
        let mut seq: Vec<(f64, f64)> = Vec::new();
        for c in 0..n_cases {
            if mask.is_some_and(|m| !m[c]) {
                continue;
            }
            let Some(w) = case_weight(data, c) else {
                continue;
            };
            let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                continue;
            };
            seq.push((x, w));
        }
        let cut = match mode {
            CutMode::Custom(v) => v,
            CutMode::Mean => {
                let sw: f64 = seq.iter().map(|p| p.1).sum();
                let sx: f64 = seq.iter().map(|p| p.0 * p.1).sum();
                if sw > 0.0 { sx / sw } else { f64::NAN }
            }
            CutMode::Median => weighted_median(&seq),
            CutMode::Mode => weighted_mode(&seq),
        };

        let mut n1 = 0.0f64;
        let mut n2 = 0.0f64;
        let mut n_runs = 0usize;
        let mut prev_ge: Option<bool> = None;
        for &(x, w) in &seq {
            let ge = x >= cut;
            if ge {
                n2 += w;
            } else {
                n1 += w;
            }
            if prev_ge != Some(ge) {
                n_runs += 1;
                prev_ge = Some(ge);
            }
        }
        let n_tot = n1 + n2;
        let mu = 1.0 + 2.0 * n1 * n2 / n_tot;
        let var = 2.0 * n1 * n2 * (2.0 * n1 * n2 - n_tot) / (n_tot * n_tot * (n_tot - 1.0));
        let z = if var > 0.0 {
            let diff = n_runs as f64 - mu;
            let adj = if n_tot < 50.0 {
                if diff > 0.5 {
                    diff - 0.5
                } else if diff < -0.5 {
                    diff + 0.5
                } else {
                    0.0
                }
            } else {
                diff
            };
            adj / var.sqrt()
        } else {
            f64::NAN
        };
        let sig = if z.is_finite() {
            normal_two_tailed(z)
        } else {
            f64::NAN
        };

        let vdec = data.dict.vars[idx].print_format.decimals;
        cut_row.push(num_cell(cut, vdec));
        lt_row.push(num_cell(n1, wdec));
        ge_row.push(num_cell(n2, wdec));
        tot_row.push(num_cell(n_tot, wdec));
        runs_row.push(Cell::Num(n_runs as f64, 0));
        z_row.push(num_cell(z, dec));
        sig_row.push(num_cell(sig, 3));
    }

    table.push_row(cut_row);
    table.push_row(lt_row);
    table.push_row(ge_row);
    table.push_row(tot_row);
    table.push_row(runs_row);
    table.push_row(z_row);
    table.push_row(sig_row);
    tables.push(table);
    Ok(())
}

fn weighted_median(seq: &[(f64, f64)]) -> f64 {
    let mut sorted = seq.to_vec();
    sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let total: f64 = sorted.iter().map(|p| p.1).sum();
    if total <= 0.0 {
        return f64::NAN;
    }
    let half = total / 2.0;
    let mut cum = 0.0;
    for (i, &(x, w)) in sorted.iter().enumerate() {
        let prev = cum;
        cum += w;
        if cum > half {
            if (prev - half).abs() < 1e-12 && i > 0 {
                return (sorted[i - 1].0 + x) / 2.0;
            }
            return x;
        }
        if (cum - half).abs() < 1e-12 {
            if let Some(&(next_x, _)) = sorted.get(i + 1) {
                return (x + next_x) / 2.0;
            }
            return x;
        }
    }
    sorted.last().map(|p| p.0).unwrap_or(f64::NAN)
}

fn weighted_mode(seq: &[(f64, f64)]) -> f64 {
    let mut counts: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
    for &(x, w) in seq {
        let k = (x * 1e9).round() as i64;
        counts.entry(k).and_modify(|e| e.1 += w).or_insert((x, w));
    }
    let mut best_x = f64::NAN;
    let mut best_w = -1.0f64;
    for (_, (x, w)) in counts {
        if w >= best_w {
            best_w = w;
            best_x = x;
        }
    }
    best_x
}

// ---------------------------------------------------------------------------
// 5. FRIEDMAN

fn run_friedman(
    data: &Dataset,
    args: &[Token],
    opts: NparOpts,
    mask: Option<&[bool]>,
    tables: &mut Vec<Table>,
) -> Result<()> {
    let mut cur = Cur::new(args);
    cur.match_assign();
    let vars = parse_var_names(data, &mut cur, &[])?;
    let k = vars.len();
    if k < 2 {
        return Err(Error::semantic(
            "FRIEDMAN requires at least 2 variables".to_string(),
        ));
    }
    let wdec = weight_decimals(data);
    let dec = opts.default_dec;
    let n_cases = data.n_cases();

    let mut sum_ranks = vec![0.0f64; k];
    let mut total_w = 0.0f64;
    let mut tie_term = 0.0f64;

    for c in 0..n_cases {
        if mask.is_some_and(|m| !m[c]) {
            continue;
        }
        let Some(w) = case_weight(data, c) else {
            continue;
        };
        let mut vals = Vec::with_capacity(k);
        let mut ok = true;
        for (j, &idx) in vars.iter().enumerate() {
            if let Some(x) = valid_num(data, idx, c, opts.include_user_missing) {
                vals.push((x, j));
            } else {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }
        vals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut pos = 0usize;
        while pos < k {
            let v = vals[pos].0;
            let mut end = pos + 1;
            while end < k && (vals[end].0 - v).abs() < 1e-12 {
                end += 1;
            }
            let t = (end - pos) as f64;
            let r = (pos + 1 + end) as f64 / 2.0;
            tie_term += w * (t * t * t - t);
            for item in &vals[pos..end] {
                sum_ranks[item.1] += w * r;
            }
            pos = end;
        }
        total_w += w;
    }

    let mut ranks_table = Table::new("Ranks", vec![String::new(), "Mean Rank".into()]);
    let kf = k as f64;
    let expected_mean = (kf + 1.0) / 2.0;
    let mut ss = 0.0f64;
    for (j, &idx) in vars.iter().enumerate() {
        let mr = if total_w > 0.0 {
            sum_ranks[j] / total_w
        } else {
            f64::NAN
        };
        if mr.is_finite() {
            ss += (mr - expected_mean).powi(2);
        }
        ranks_table.push_row(vec![
            Cell::Text(var_display_name(data, idx)),
            num_cell(mr, dec),
        ]);
    }
    tables.push(ranks_table);

    let denom = kf * (kf + 1.0) - tie_term / (total_w * (kf - 1.0));
    let chi2 = if total_w > 0.0 && denom > 0.0 {
        12.0 * total_w * ss / denom
    } else {
        f64::NAN
    };
    let df = k - 1;
    let sig = chi2_sf(chi2, df);

    let mut stat_table = Table::new(
        "Test Statistics",
        vec!["N".into(), format_num_plain(total_w, wdec)],
    );
    stat_table.push_row(vec![Cell::Text("Chi-Square".into()), num_cell(chi2, dec)]);
    stat_table.push_row(vec![Cell::Text("df".into()), Cell::Num(df as f64, 0)]);
    stat_table.push_row(vec![Cell::Text("Asymp. Sig.".into()), num_cell(sig, 3)]);
    tables.push(stat_table);
    Ok(())
}

fn format_num_plain(v: f64, dec: u8) -> String {
    if dec == 0 {
        format!("{}", v.round() as i64)
    } else {
        format!("{:.*}", dec as usize, v)
    }
}

// ---------------------------------------------------------------------------
// 6. MANN-WHITNEY

fn run_mann_whitney(
    data: &Dataset,
    args: &[Token],
    opts: NparOpts,
    mask: Option<&[bool]>,
    tables: &mut Vec<Table>,
) -> Result<()> {
    let (vars, grp_idx, g1, g2) = parse_by_spec(data, args)?;
    let wdec = weight_decimals(data);
    let dec = opts.default_dec;
    let n_cases = data.n_cases();
    let g1_lbl = val_display(data, grp_idx, g1);
    let g2_lbl = val_display(data, grp_idx, g2);

    let mut ranks_table = Table::new(
        "Ranks",
        vec![
            String::new(),
            String::new(),
            "N".into(),
            "Mean Rank".into(),
            "Sum of Ranks".into(),
        ],
    );
    let mut stat_table = Table::new(
        "Test Statistics",
        vec![
            String::new(),
            "Mann-Whitney U".into(),
            "Wilcoxon W".into(),
            "Z".into(),
            "Asymp. Sig. (2-tailed)".into(),
        ],
    );

    for &idx in &vars {
        let mut items: Vec<(f64, u8, f64)> = Vec::new();
        for c in 0..n_cases {
            if mask.is_some_and(|m| !m[c]) {
                continue;
            }
            let Some(w) = case_weight(data, c) else {
                continue;
            };
            let Some(gv) = valid_num(data, grp_idx, c, opts.include_user_missing) else {
                continue;
            };
            let grp = if (gv - g1).abs() < 1e-12 {
                1u8
            } else if (gv - g2).abs() < 1e-12 {
                2u8
            } else {
                continue;
            };
            let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                continue;
            };
            items.push((x, grp, w));
        }
        items.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        let mut n1 = 0.0f64;
        let mut n2 = 0.0f64;
        let mut r1 = 0.0f64;
        let mut r2 = 0.0f64;
        let mut tie_adj = 0.0f64;
        let mut pos = 0usize;
        let mut cum_w = 0.0f64;
        while pos < items.len() {
            let v = items[pos].0;
            let mut end = pos + 1;
            let mut grp_w = items[pos].2;
            while end < items.len() && (items[end].0 - v).abs() < 1e-12 {
                grp_w += items[end].2;
                end += 1;
            }
            let mr = cum_w + (grp_w + 1.0) / 2.0;
            tie_adj += grp_w * grp_w * grp_w - grp_w;
            for item in &items[pos..end] {
                if item.1 == 1 {
                    n1 += item.2;
                    r1 += item.2 * mr;
                } else {
                    n2 += item.2;
                    r2 += item.2 * mr;
                }
            }
            cum_w += grp_w;
            pos = end;
        }
        let n_tot = n1 + n2;
        let mr1 = if n1 > 0.0 { r1 / n1 } else { f64::NAN };
        let mr2 = if n2 > 0.0 { r2 / n2 } else { f64::NAN };
        let vname = var_display_name(data, idx);

        ranks_table.push_row(vec![
            Cell::Text(vname.clone()),
            Cell::Text(g1_lbl.clone()),
            num_cell(n1, wdec),
            num_cell(mr1, dec),
            num_cell(r1, dec),
        ]);
        ranks_table.push_row(vec![
            Cell::Empty,
            Cell::Text(g2_lbl.clone()),
            num_cell(n2, wdec),
            num_cell(mr2, dec),
            num_cell(r2, dec),
        ]);
        ranks_table.push_row(vec![
            Cell::Empty,
            Cell::Text("Total".into()),
            num_cell(n_tot, wdec),
            Cell::Empty,
            Cell::Empty,
        ]);

        let u1 = r1 - n1 * (n1 + 1.0) / 2.0;
        let u2 = r2 - n2 * (n2 + 1.0) / 2.0;
        let (u_stat, w_stat) = if u1 <= u2 { (u1, r1) } else { (u2, r2) };
        let var = if n_tot > 1.0 {
            (n1 * n2 / (n_tot * (n_tot - 1.0))) * ((n_tot.powi(3) - n_tot) / 12.0 - tie_adj / 12.0)
        } else {
            0.0
        };
        let z = if var > 0.0 {
            (u_stat - n1 * n2 / 2.0) / var.sqrt()
        } else {
            f64::NAN
        };
        let sig = if z.is_finite() {
            normal_two_tailed(z)
        } else {
            f64::NAN
        };
        stat_table.push_row(vec![
            Cell::Text(vname),
            num_cell(u_stat, dec),
            num_cell(w_stat, dec),
            num_cell(z, dec),
            num_cell(sig, 3),
        ]);
    }

    tables.push(ranks_table);
    tables.push(stat_table);
    Ok(())
}

// ---------------------------------------------------------------------------
// 7. MCNEMAR

fn run_mcnemar(
    data: &Dataset,
    args: &[Token],
    opts: NparOpts,
    mask: Option<&[bool]>,
    tables: &mut Vec<Table>,
) -> Result<()> {
    let pairs = parse_paired_vars(data, args)?;
    let wdec = weight_decimals(data);
    let dec = opts.default_dec;
    let n_cases = data.n_cases();

    let mut stat_rows: Vec<(String, f64, f64, f64, f64)> = Vec::new();
    for &(v1, v2) in &pairs {
        let name1 = var_display_name(data, v1);
        let name2 = var_display_name(data, v2);
        let pair_title = format!("{name1} & {name2}");

        // Find the first 2 distinct values across valid pairs.
        let mut vals_seen: Vec<f64> = Vec::new();
        let mut valid_pairs: Vec<(f64, f64, f64)> = Vec::new();
        for c in 0..n_cases {
            if mask.is_some_and(|m| !m[c]) {
                continue;
            }
            let Some(w) = case_weight(data, c) else {
                continue;
            };
            let Some(x1) = valid_num(data, v1, c, opts.include_user_missing) else {
                continue;
            };
            let Some(x2) = valid_num(data, v2, c, opts.include_user_missing) else {
                continue;
            };
            valid_pairs.push((x1, x2, w));
            for x in [x1, x2] {
                if !vals_seen.iter().any(|&v| (v - x).abs() < 1e-12) && vals_seen.len() < 2 {
                    vals_seen.push(x);
                }
            }
        }
        vals_seen.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let lo = vals_seen.first().copied().unwrap_or(0.0);
        let hi = vals_seen.get(1).copied().unwrap_or(1.0);

        let mut a = 0.0f64;
        let mut b = 0.0f64;
        let mut c_cnt = 0.0f64;
        let mut d = 0.0f64;
        let mut extra_v1 = 0usize;
        let mut extra_v2 = 0usize;
        for &(x1, x2, w) in &valid_pairs {
            let b1 = if (x1 - lo).abs() < 1e-12 {
                Some(0)
            } else if (x1 - hi).abs() < 1e-12 {
                Some(1)
            } else {
                extra_v1 += 1;
                None
            };
            let b2 = if (x2 - lo).abs() < 1e-12 {
                Some(0)
            } else if (x2 - hi).abs() < 1e-12 {
                Some(1)
            } else {
                extra_v2 += 1;
                None
            };
            match (b1, b2) {
                (Some(0), Some(0)) => a += w,
                (Some(0), Some(1)) => b += w,
                (Some(1), Some(0)) => c_cnt += w,
                (Some(1), Some(1)) => d += w,
                _ => {}
            }
        }
        // Also count cases with invalid value on one variable even if the other was missing?
        // In PSPP McNemar: count total cases per variable with value not in {lo, hi}.
        let mut ignored1 = 0usize;
        let mut ignored2 = 0usize;
        for c in 0..n_cases {
            if mask.is_some_and(|m| !m[c]) {
                continue;
            }
            if case_weight(data, c).is_none() {
                continue;
            }
            if let Some(x1) = valid_num(data, v1, c, opts.include_user_missing)
                && (x1 - lo).abs() >= 1e-12
                && (x1 - hi).abs() >= 1e-12
            {
                ignored1 += 1;
            }
            if let Some(x2) = valid_num(data, v2, c, opts.include_user_missing)
                && (x2 - lo).abs() >= 1e-12
                && (x2 - hi).abs() >= 1e-12
            {
                ignored2 += 1;
            }
        }
        let _ = (extra_v1, extra_v2);
        // Wait: PSPP ignores cases where value is outside {lo, hi} considering only cases
        // where BOTH variables are non-missing, OR all non-missing cases? Check test 22:
        // Row 21: 2 2 2 (both non-missing, != 0,1)
        // Row 22: . 3 3 (v1 missing, v2=3)
        // Row 23: 4 . 4 (v1=4, v2 missing)
        // Row 24: 5 5 . (v1=5, v2=5, junk missing)
        // For v1 & v2: v1 has values 2 (row 21) and 5 (row 24) when both v1,v2 non-missing -> 2 cases!
        // For v1 & junk: v1 has values 2 (row 21) and 4 (row 23) when both v1,junk non-missing -> 2 cases!
        // That's `extra_v1` and `extra_v2` (both non-missing)!
        let _ = (ignored1, ignored2);

        let h1 = if extra_v1 > 0 {
            format!("{name1}[[a]]")
        } else {
            name1.clone()
        };
        let h2 = if extra_v2 > 0 {
            let tag = if extra_v1 > 0 { "b" } else { "a" };
            format!("{name2}[[{tag}]]")
        } else {
            name2.clone()
        };
        let mut cross = Table::new(pair_title.clone(), vec![h1, h2, String::new()]);
        cross.push_row(vec![
            Cell::Empty,
            Cell::Text(val_display(data, v2, lo)),
            Cell::Text(val_display(data, v2, hi)),
        ]);
        cross.push_row(vec![
            Cell::Text(val_display(data, v1, lo)),
            num_cell(a, wdec),
            num_cell(b, wdec),
        ]);
        cross.push_row(vec![
            Cell::Text(val_display(data, v1, hi)),
            num_cell(c_cnt, wdec),
            num_cell(d, wdec),
        ]);
        if extra_v1 > 0 {
            cross.push_row(vec![Cell::Text(format!(
                "Footnote: a. This variable is not dichotomous, but the McNemar test is only appropriate for dichotomous variables.  {extra_v1} cases with other than the two stated values were ignored."
            ))]);
        }
        if extra_v2 > 0 {
            let tag = if extra_v1 > 0 { "b" } else { "a" };
            cross.push_row(vec![Cell::Text(format!(
                "Footnote: {tag}. This variable is not dichotomous, but the McNemar test is only appropriate for dichotomous variables.  {extra_v2} cases with other than the two stated values were ignored."
            ))]);
        }
        tables.push(cross);

        let n_tot = a + b + c_cnt + d;
        let kb = b.round() as u64;
        let kc = c_cnt.round() as u64;
        let m = kb + kc;
        let k = kb.min(kc);
        let p1 = if m > 0 { binom_cdf(k, m, 0.5) } else { 1.0 };
        let p2 = (2.0 * p1).min(1.0);
        let pt = if m > 0 { binom_pmf(k, m, 0.5) } else { 1.0 };
        stat_rows.push((pair_title, n_tot, p2, p1, pt));
    }

    let mut stat_table = Table::new(
        "Test Statistics",
        vec![
            String::new(),
            "N".into(),
            "Exact Sig. (2-tailed)".into(),
            "Exact Sig. (1-tailed)".into(),
            "Point Probability".into(),
        ],
    );
    for (title, n_tot, p2, p1, pt) in stat_rows {
        stat_table.push_row(vec![
            Cell::Text(title),
            num_cell(n_tot, wdec),
            num_cell(p2, 3),
            num_cell(p1, 3),
            num_cell(pt, dec),
        ]);
    }
    tables.push(stat_table);
    Ok(())
}

// ---------------------------------------------------------------------------
// 8. KOLMOGOROV-SMIRNOV

fn run_ks(
    data: &Dataset,
    args: &[Token],
    opts: NparOpts,
    mask: Option<&[bool]>,
    tables: &mut Vec<Table>,
) -> Result<()> {
    let mut cur = Cur::new(args);
    enum Dist {
        Normal(Option<(f64, f64)>),
        Uniform(Option<(f64, f64)>),
        Exponential(Option<f64>),
        Poisson(Option<f64>),
    }
    let mut dist = Dist::Normal(None);
    if cur.match_punct('(') {
        if let Some(w) = cur.word() {
            match w.to_ascii_uppercase().as_str() {
                "NORMAL" => {
                    let p1 = read_signed_num(&mut cur);
                    cur.match_punct(',');
                    let p2 = read_signed_num(&mut cur);
                    dist = Dist::Normal(p1.zip(p2));
                }
                "UNIFORM" => {
                    let p1 = read_signed_num(&mut cur);
                    cur.match_punct(',');
                    let p2 = read_signed_num(&mut cur);
                    dist = Dist::Uniform(p1.zip(p2));
                }
                "EXPONENTIAL" => {
                    dist = Dist::Exponential(read_signed_num(&mut cur));
                }
                "POISSON" => {
                    dist = Dist::Poisson(read_signed_num(&mut cur));
                }
                _ => {}
            }
        }
        while !cur.at_end() && !cur.match_punct(')') {
            cur.next();
        }
    }
    cur.match_assign();
    let vars = parse_var_names(data, &mut cur, &[])?;
    let wdec = weight_decimals(data);
    let dec = opts.default_dec;
    let n_cases = data.n_cases();

    let mut cols = vec![String::new(), String::new()];
    for &idx in &vars {
        cols.push(var_display_name(data, idx));
    }
    let mut table = Table::new("One-Sample Kolmogorov-Smirnov Test", cols);
    let mut n_row = vec![Cell::Text("N".into()), Cell::Empty];
    let (p_group, p1_lbl, p2_lbl) = match dist {
        Dist::Normal(_) => ("Normal Parameters", "Mean", Some("Std. Deviation")),
        Dist::Uniform(_) => ("Uniform Parameters", "Minimum", Some("Maximum")),
        Dist::Exponential(_) => ("Exponential Parameters", "Mean", None),
        Dist::Poisson(_) => ("Poisson Parameters", "Mean", None),
    };
    let mut p1_row = vec![Cell::Text(p_group.into()), Cell::Text(p1_lbl.into())];
    let mut p2_row = p2_lbl.map(|l| vec![Cell::Empty, Cell::Text(l.into())]);
    let mut abs_row = vec![
        Cell::Text("Most Extreme Differences".into()),
        Cell::Text("Absolute".into()),
    ];
    let mut pos_row = vec![Cell::Empty, Cell::Text("Positive".into())];
    let mut neg_row = vec![Cell::Empty, Cell::Text("Negative".into())];
    let mut z_row = vec![Cell::Text("Kolmogorov-Smirnov Z".into()), Cell::Empty];
    let mut sig_row = vec![Cell::Text("Asymp. Sig. (2-tailed)".into()), Cell::Empty];

    for &idx in &vars {
        let mut items: Vec<(f64, f64)> = Vec::new();
        for c in 0..n_cases {
            if mask.is_some_and(|m| !m[c]) {
                continue;
            }
            let Some(w) = case_weight(data, c) else {
                continue;
            };
            let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                continue;
            };
            items.push((x, w));
        }
        items.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let total_w: f64 = items.iter().map(|p| p.1).sum();

        let (param1, param2) = match dist {
            Dist::Normal(Some((m, s))) => (m, s),
            Dist::Normal(None) => {
                let m = items.iter().map(|p| p.0 * p.1).sum::<f64>() / total_w;
                let s = if total_w > 1.0 {
                    (items.iter().map(|p| p.1 * (p.0 - m).powi(2)).sum::<f64>() / (total_w - 1.0))
                        .sqrt()
                } else {
                    f64::NAN
                };
                (m, s)
            }
            Dist::Uniform(Some((lo, hi))) => (lo, hi),
            Dist::Uniform(None) => (
                items.first().map(|p| p.0).unwrap_or(f64::NAN),
                items.last().map(|p| p.0).unwrap_or(f64::NAN),
            ),
            Dist::Exponential(Some(m)) | Dist::Poisson(Some(m)) => (m, f64::NAN),
            Dist::Exponential(None) | Dist::Poisson(None) => {
                let m = items.iter().map(|p| p.0 * p.1).sum::<f64>() / total_w;
                (m, f64::NAN)
            }
        };

        let mut d_pos = 0.0f64;
        let mut d_neg = 0.0f64;
        let mut cum = 0.0f64;
        let mut pos = 0usize;
        while pos < items.len() {
            let x = items[pos].0;
            let mut end = pos + 1;
            let mut gw = items[pos].1;
            while end < items.len() && (items[end].0 - x).abs() < 1e-12 {
                gw += items[end].1;
                end += 1;
            }
            let f_prev = cum / total_w;
            cum += gw;
            let f_cur = cum / total_w;
            let theo = match dist {
                Dist::Normal(_) => normal_cdf((x - param1) / param2),
                Dist::Uniform(_) => ((x - param1) / (param2 - param1)).clamp(0.0, 1.0),
                Dist::Exponential(_) => {
                    if x <= 0.0 {
                        0.0
                    } else {
                        1.0 - (-x / param1).exp()
                    }
                }
                Dist::Poisson(_) => {
                    let k = x.floor() as u64;
                    let mut s = 0.0;
                    for j in 0..=k {
                        s += (-param1 + (j as f64) * param1.ln() - ln_gamma(j as f64 + 1.0)).exp();
                    }
                    s.min(1.0)
                }
            };
            let dp = f_cur - theo;
            let dn = f_prev - theo;
            if dp > d_pos {
                d_pos = dp;
            }
            if dn < d_neg {
                d_neg = dn;
            }
            pos = end;
        }
        let d_abs = d_pos.max(-d_neg);
        let z = d_abs * total_w.sqrt();
        let sig = ks_asymp_sig(z);

        n_row.push(num_cell(total_w, wdec));
        p1_row.push(num_cell(param1, dec));
        if let Some(ref mut r2) = p2_row {
            r2.push(num_cell(param2, dec));
        }
        abs_row.push(num_cell(d_abs, dec));
        pos_row.push(num_cell(d_pos, dec));
        neg_row.push(num_cell(d_neg, dec));
        z_row.push(num_cell(z, dec));
        sig_row.push(num_cell(sig, 3));
    }

    table.push_row(n_row);
    table.push_row(p1_row);
    if let Some(r2) = p2_row {
        table.push_row(r2);
    }
    table.push_row(abs_row);
    table.push_row(pos_row);
    table.push_row(neg_row);
    table.push_row(z_row);
    table.push_row(sig_row);
    tables.push(table);
    Ok(())
}

// ---------------------------------------------------------------------------
// 9. MEDIAN TEST

fn run_median(
    data: &Dataset,
    args: &[Token],
    opts: NparOpts,
    mask: Option<&[bool]>,
    tables: &mut Vec<Table>,
) -> Result<()> {
    let mut cur = Cur::new(args);
    let mut given_med: Option<f64> = None;
    if cur.match_punct('(') {
        given_med = read_signed_num(&mut cur);
        while !cur.at_end() && !cur.match_punct(')') {
            cur.next();
        }
    }
    let rest = cur.rest();
    let (vars, grp_idx, g1, g2) = parse_by_spec(data, rest)?;

    // If g1 <= g2: all integer groups g1..=g2; if g1 > g2: two-sample {g2, g1} sorted ascending.
    let grp_vals: Vec<f64> = if g1 <= g2 {
        ((g1.round() as i64)..=(g2.round() as i64))
            .map(|i| i as f64)
            .collect()
    } else {
        vec![g2, g1]
    };

    let wdec = weight_decimals(data);
    let dec = opts.default_dec;
    let n_cases = data.n_cases();
    let ng = grp_vals.len();

    let mut freq_cols = vec![
        String::new(),
        String::new(),
        var_display_name(data, grp_idx),
    ];
    for _ in 1..ng {
        freq_cols.push(String::new());
    }
    let mut freq_table = Table::new("Frequencies", freq_cols);
    let mut grp_hdr = vec![Cell::Empty, Cell::Empty];
    for &gv in &grp_vals {
        grp_hdr.push(Cell::Text(val_display(data, grp_idx, gv)));
    }
    freq_table.push_row(grp_hdr);

    let mut stat_table = Table::new(
        "Test Statistics",
        vec![
            String::new(),
            "N".into(),
            "Median".into(),
            "Chi-Square".into(),
            "df".into(),
            "Asymp. Sig.".into(),
        ],
    );

    for &idx in &vars {
        let mut all_vals: Vec<(f64, usize, f64)> = Vec::new();
        for c in 0..n_cases {
            if mask.is_some_and(|m| !m[c]) {
                continue;
            }
            let Some(w) = case_weight(data, c) else {
                continue;
            };
            let Some(gv) = valid_num(data, grp_idx, c, opts.include_user_missing) else {
                continue;
            };
            let Some(gpos) = grp_vals.iter().position(|&v| (v - gv).abs() < 1e-12) else {
                continue;
            };
            let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                continue;
            };
            all_vals.push((x, gpos, w));
        }
        let med = match given_med {
            Some(m) => m,
            None => {
                let seq: Vec<(f64, f64)> = all_vals.iter().map(|&(x, _, w)| (x, w)).collect();
                weighted_median(&seq)
            }
        };
        let mut gt = vec![0.0f64; ng];
        let mut le = vec![0.0f64; ng];
        for &(x, gpos, w) in &all_vals {
            if x > med {
                gt[gpos] += w;
            } else {
                le[gpos] += w;
            }
        }
        let vname = var_display_name(data, idx);
        let mut gt_row = vec![Cell::Text(vname.clone()), Cell::Text("> Median".into())];
        let mut le_row = vec![Cell::Empty, Cell::Text("≤ Median".into())];
        for g in 0..ng {
            gt_row.push(num_cell(gt[g], wdec));
            le_row.push(num_cell(le[g], wdec));
        }
        freq_table.push_row(gt_row);
        freq_table.push_row(le_row);

        let r_gt: f64 = gt.iter().sum();
        let r_le: f64 = le.iter().sum();
        let n_tot = r_gt + r_le;
        let df = ng.saturating_sub(1);
        let (chi2_cell, sig_cell) = if r_gt == 0.0 || r_le == 0.0 || n_tot == 0.0 {
            (Cell::Text("NaN".into()), Cell::Text("NaN".into()))
        } else {
            let mut chi2 = 0.0f64;
            for g in 0..ng {
                let col_tot = gt[g] + le[g];
                if col_tot > 0.0 {
                    let e_gt = r_gt * col_tot / n_tot;
                    let e_le = r_le * col_tot / n_tot;
                    chi2 += (gt[g] - e_gt).powi(2) / e_gt + (le[g] - e_le).powi(2) / e_le;
                }
            }
            let sig = chi2_sf(chi2, df);
            (num_cell(chi2, dec), num_cell(sig, 3))
        };
        stat_table.push_row(vec![
            Cell::Text(vname),
            num_cell(n_tot, wdec),
            num_cell(med, dec),
            chi2_cell,
            Cell::Num(df as f64, 0),
            sig_cell,
        ]);
    }

    tables.push(freq_table);
    tables.push(stat_table);
    Ok(())
}

// ---------------------------------------------------------------------------
// 10. JONCKHEERE-TERPSTRA

fn run_jt(
    data: &Dataset,
    args: &[Token],
    opts: NparOpts,
    mask: Option<&[bool]>,
    tables: &mut Vec<Table>,
) -> Result<()> {
    let (vars, grp_idx, g1, g2) = parse_by_spec(data, args)?;
    let wdec = weight_decimals(data);
    let dec = opts.default_dec;
    let n_cases = data.n_cases();
    let grp_name = data.dict.vars[grp_idx].name.clone();
    let (lo, hi) = if g1 <= g2 { (g1, g2) } else { (g2, g1) };

    let mut table = Table::new(
        "Jonckheere-Terpstra Test",
        vec![
            String::new(),
            format!("Number of levels in {grp_name}"),
            "N".into(),
            "Observed J-T Statistic".into(),
            "Mean J-T Statistic".into(),
            "Std. Deviation of J-T Statistic".into(),
            "Std. J-T Statistic".into(),
            "Asymp. Sig. (2-tailed)".into(),
        ],
    );

    for &idx in &vars {
        // Collect observations grouped by distinct group value within [lo, hi].
        let mut by_grp: BTreeMap<i64, Vec<(f64, f64)>> = BTreeMap::new();
        for c in 0..n_cases {
            if mask.is_some_and(|m| !m[c]) {
                continue;
            }
            let Some(w) = case_weight(data, c) else {
                continue;
            };
            let Some(gv) = valid_num(data, grp_idx, c, opts.include_user_missing) else {
                continue;
            };
            if gv < lo - 1e-12 || gv > hi + 1e-12 {
                continue;
            }
            let Some(x) = valid_num(data, idx, c, opts.include_user_missing) else {
                continue;
            };
            let gk = (gv * 1e9).round() as i64;
            by_grp.entry(gk).or_default().push((x, w));
        }

        let groups: Vec<Vec<(f64, f64)>> = by_grp.into_values().collect();
        let n_levels = groups.len();
        let ns: Vec<f64> = groups.iter().map(|g| g.iter().map(|p| p.1).sum()).collect();
        let n_tot: f64 = ns.iter().sum();

        // Observed J-T statistic.
        let mut jt = 0.0f64;
        for i in 0..n_levels {
            for j in (i + 1)..n_levels {
                for &(xi, wi) in &groups[i] {
                    for &(xj, wj) in &groups[j] {
                        if xi < xj - 1e-12 {
                            jt += wi * wj;
                        } else if (xi - xj).abs() <= 1e-12 {
                            jt += 0.5 * wi * wj;
                        }
                    }
                }
            }
        }

        // Tie counts across pooled observations.
        let mut val_counts: BTreeMap<i64, f64> = BTreeMap::new();
        for g in &groups {
            for &(x, w) in g {
                let k = (x * 1e9).round() as i64;
                *val_counts.entry(k).or_insert(0.0) += w;
            }
        }
        let ts: Vec<f64> = val_counts.into_values().collect();

        let sum_n2: f64 = ns.iter().map(|&n| n * n).sum();
        let mean_jt = (n_tot * n_tot - sum_n2) / 4.0;

        let u1 = n_tot * (n_tot - 1.0) * (2.0 * n_tot + 5.0)
            - ns.iter()
                .map(|&n| n * (n - 1.0) * (2.0 * n + 5.0))
                .sum::<f64>()
            - ts.iter()
                .map(|&t| t * (t - 1.0) * (2.0 * t + 5.0))
                .sum::<f64>();
        let u2 = ns.iter().map(|&n| n * (n - 1.0) * (n - 2.0)).sum::<f64>()
            * ts.iter().map(|&t| t * (t - 1.0) * (t - 2.0)).sum::<f64>();
        let u3 = ns.iter().map(|&n| n * (n - 1.0)).sum::<f64>()
            * ts.iter().map(|&t| t * (t - 1.0)).sum::<f64>();

        let var_jt = u1 / 72.0
            + if n_tot > 2.0 {
                u2 / (36.0 * n_tot * (n_tot - 1.0) * (n_tot - 2.0))
            } else {
                0.0
            }
            + if n_tot > 1.0 {
                u3 / (8.0 * n_tot * (n_tot - 1.0))
            } else {
                0.0
            };
        let sd_jt = if var_jt > 0.0 {
            var_jt.sqrt()
        } else {
            f64::NAN
        };
        let std_jt = if sd_jt.is_finite() && sd_jt > 0.0 {
            (jt - mean_jt) / sd_jt
        } else {
            f64::NAN
        };
        let sig = if std_jt.is_finite() {
            normal_two_tailed(std_jt)
        } else {
            f64::NAN
        };

        table.push_row(vec![
            Cell::Text(var_display_name(data, idx)),
            Cell::Num(n_levels as f64, 0),
            num_cell(n_tot, wdec),
            num_cell(jt, dec),
            num_cell(mean_jt, dec),
            num_cell(sd_jt, dec),
            num_cell(std_jt, dec),
            num_cell(sig, 3),
        ]);
    }

    tables.push(table);
    Ok(())
}

#[allow(dead_code)]
fn _unused_fmt(_: Format) -> String {
    fmt_val(Format::f8_2(), 0.0)
}
