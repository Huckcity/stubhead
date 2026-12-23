//! CROSSTABS: contingency tables, chi-square family, measures of association,
//! kappa and McNemar.

use std::collections::HashMap;
use stubhead_core::{
    Cell, ColumnValues, Command, Error, OutputItem, Result, Session, Table, Token, TokenKind,
};

use crate::data::{
    self, case_usable, case_weight, count_cell, include_user_missing, is_sysmiss, num_cell,
    numeric_label, parse_subcommands, spss_pct_cell as pct_cell, string_label, var_decimals, words,
    words_as_vars,
};
use crate::dist;

/// How CROSSTABS treats non-integer case weights (`/COUNT`).
///
/// Without `/COUNT`, weights are used as they are (ASIS), as in PSPP; the
/// IBM reference names no default for an omitted subcommand. SPSS's Crosstabs
/// dialog pastes `/COUNT ROUND CELL`, so syntax pasted from SPSS rounds. A bare
/// `/COUNT` (or `/COUNT ROUND`/`TRUNCATE`) means CELL, as in PSPP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CountRule {
    /// Round or truncate each case weight before it is counted (`CASE`).
    pub round_case: bool,
    /// Round or truncate accumulated cell counts before any statistic (`CELL`).
    pub round_cell: bool,
    /// `TRUNCATE` (toward zero) rather than `ROUND` (to the nearest integer).
    pub truncate: bool,
}

impl CountRule {
    /// Reads `/COUNT [ASIS|CASE|CELL] [ROUND|TRUNCATE]` from a command's tokens.
    pub fn from_tokens(tokens: &[Token]) -> Self {
        let mut rule = CountRule::default();
        let mut i = 0;
        while i < tokens.len() {
            let is_count = matches!(tokens[i].kind, TokenKind::Punct('/'))
                && tokens.get(i + 1).is_some_and(|t| t.is_word("COUNT"));
            if !is_count {
                i += 1;
                continue;
            }
            rule = CountRule {
                round_case: false,
                round_cell: true,
                truncate: false,
            };
            i += 2;
            while i < tokens.len() && !matches!(tokens[i].kind, TokenKind::Punct('/')) {
                match tokens[i].word().map(|w| w.to_ascii_uppercase()).as_deref() {
                    Some("ASIS") => {
                        rule.round_case = false;
                        rule.round_cell = false;
                    }
                    Some("CASE") => {
                        rule.round_case = true;
                        rule.round_cell = false;
                    }
                    Some("CELL") => {
                        rule.round_case = false;
                        rule.round_cell = true;
                    }
                    Some("ROUND") => rule.truncate = false,
                    Some("TRUNCATE") => rule.truncate = true,
                    _ => {}
                }
                i += 1;
            }
        }
        rule
    }

    fn adjust(&self, w: f64) -> f64 {
        if self.truncate {
            w.floor()
        } else {
            (w + 0.5).floor()
        }
    }

    /// The weight a case contributes (rounded under `CASE`).
    pub fn case_weight(&self, w: f64) -> f64 {
        if self.round_case { self.adjust(w) } else { w }
    }

    /// An accumulated cell count as the statistics see it (rounded under `CELL`).
    pub fn cell(&self, count: f64) -> f64 {
        if self.round_cell {
            self.adjust(count)
        } else {
            count
        }
    }
}

fn xtab_count_cell(ds: &stubhead_core::Dataset, value: f64) -> Cell {
    if let Some(w_idx) = ds.dict.weight {
        let dec = var_decimals(ds, w_idx);
        if dec > 0 {
            return num_cell(value, dec);
        }
    }
    count_cell(value)
}

fn parse_integer_bounds(
    ds: &stubhead_core::Dataset,
    tokens: &[Token],
) -> HashMap<usize, (i64, i64)> {
    let mut bounds = HashMap::new();
    let mut i = 0;
    let mut pending: Vec<usize> = Vec::new();
    while i < tokens.len() {
        if let TokenKind::Word(w) = &tokens[i].kind {
            if let Some(idx) = ds.dict.by_name(w) {
                pending.push(idx);
            }
            i += 1;
        } else if matches!(tokens[i].kind, TokenKind::Punct('(')) {
            let mut nums = Vec::new();
            i += 1;
            let mut neg = false;
            while i < tokens.len() && !matches!(tokens[i].kind, TokenKind::Punct(')')) {
                match tokens[i].kind {
                    TokenKind::Punct('-') => neg = true,
                    TokenKind::Number(v) => {
                        let val = if neg { -v } else { v };
                        nums.push(val.round() as i64);
                        neg = false;
                    }
                    _ => neg = false,
                }
                i += 1;
            }
            if i < tokens.len() && matches!(tokens[i].kind, TokenKind::Punct(')')) {
                i += 1;
            }
            if nums.len() >= 2 {
                let lo = nums[0].min(nums[1]);
                let hi = nums[0].max(nums[1]);
                for idx in pending.drain(..) {
                    bounds.insert(idx, (lo, hi));
                }
            } else {
                pending.clear();
            }
        } else {
            i += 1;
        }
    }
    bounds
}

fn case_in_bounds(
    ds: &stubhead_core::Dataset,
    idx: usize,
    case: usize,
    bounds: &HashMap<usize, (i64, i64)>,
) -> bool {
    let Some(&(lo, hi)) = bounds.get(&idx) else {
        return true;
    };
    match &ds.columns[idx].values {
        ColumnValues::Num(vals) => {
            let v = vals[case];
            if !v.is_finite() {
                return false;
            }
            let iv = v.trunc() as i64;
            iv >= lo && iv <= hi
        }
        ColumnValues::Str(_) => true,
    }
}

#[derive(Clone, Debug, PartialEq)]
enum CatKey {
    Num(f64),
    Str(String),
}

struct Axis {
    var: usize,
    cats: Vec<CatKey>,
    labels: Vec<String>,
}

fn build_axis(
    ds: &stubhead_core::Dataset,
    idx: usize,
    cases: &[usize],
    include_missing: bool,
    bounds: &HashMap<usize, (i64, i64)>,
) -> Axis {
    if let Some(&(lo, hi)) = bounds.get(&idx) {
        let mut cats = Vec::new();
        let mut labels = Vec::new();
        for v in lo..=hi {
            let fv = v as f64;
            cats.push(CatKey::Num(fv));
            labels.push(numeric_label(ds, idx, fv));
        }
        return Axis {
            var: idx,
            cats,
            labels,
        };
    }
    let mut cats: Vec<CatKey> = Vec::new();
    let mut labels: Vec<String> = Vec::new();
    match &ds.columns[idx].values {
        ColumnValues::Num(values) => {
            for &case in cases {
                if !case_usable(ds, idx, case, include_missing) {
                    continue;
                }
                let value = values[case];
                if is_sysmiss(value) || cats.contains(&CatKey::Num(value)) {
                    continue;
                }
                cats.push(CatKey::Num(value));
                labels.push(numeric_label(ds, idx, value));
            }
            let mut order: Vec<usize> = (0..cats.len()).collect();
            order.sort_by(|&a, &b| match (&cats[a], &cats[b]) {
                (CatKey::Num(x), CatKey::Num(y)) => x.total_cmp(y),
                _ => std::cmp::Ordering::Equal,
            });
            cats = order.iter().map(|&i| cats[i].clone()).collect();
            labels = order.iter().map(|&i| labels[i].clone()).collect();
        }
        ColumnValues::Str(values) => {
            for &case in cases {
                if !case_usable(ds, idx, case, include_missing) {
                    continue;
                }
                let Some(value) = values[case].as_deref() else {
                    continue;
                };
                let key = CatKey::Str(value.to_string());
                if cats.contains(&key) {
                    continue;
                }
                cats.push(key);
                labels.push(string_label(ds, idx, value));
            }
            let mut order: Vec<usize> = (0..cats.len()).collect();
            order.sort_by(|&a, &b| match (&cats[a], &cats[b]) {
                (CatKey::Str(x), CatKey::Str(y)) => x.cmp(y),
                _ => std::cmp::Ordering::Equal,
            });
            cats = order.iter().map(|&i| cats[i].clone()).collect();
            labels = order.iter().map(|&i| labels[i].clone()).collect();
        }
    }
    Axis {
        var: idx,
        cats,
        labels,
    }
}

fn cat_index(axis: &Axis, ds: &stubhead_core::Dataset, case: usize) -> Option<usize> {
    match &ds.columns[axis.var].values {
        ColumnValues::Num(values) => {
            let value = values[case];
            axis.cats
                .iter()
                .position(|k| matches!(k, CatKey::Num(v) if *v == value))
        }
        ColumnValues::Str(values) => {
            let value = values[case].as_deref()?;
            axis.cats
                .iter()
                .position(|k| matches!(k, CatKey::Str(s) if s == value))
        }
    }
}

#[derive(Default)]
struct Options {
    chisq: bool,
    phi: bool,
    cc: bool,
    btau: bool,
    ctau: bool,
    gamma: bool,
    corr: bool,
    lambda: bool,
    uc: bool,
    d: bool,
    eta: bool,
    kappa: bool,
    mcnemar: bool,
    /// `/CELLS=NONE`: no crosstabulation table, statistics only.
    cells_none: bool,
    expected: bool,
    row_pct: bool,
    col_pct: bool,
    total_pct: bool,
    resid: bool,
    sresid: bool,
    asresid: bool,
    count: CountRule,
    /// `SET FORMAT` decimals, for measures of association.
    decimals: u8,
    /// Requested statistics that could not be computed for a table.
    warnings: std::cell::RefCell<Vec<String>>,
}

fn parse_options(subs: &data::Subcommands) -> Options {
    let mut o = Options::default();
    if let Some(tokens) = subs.get("STATISTICS") {
        for word in words(tokens) {
            match word.as_str() {
                "ALL" => {
                    o.chisq = true;
                    o.phi = true;
                    o.cc = true;
                    o.btau = true;
                    o.ctau = true;
                    o.gamma = true;
                    o.corr = true;
                    o.lambda = true;
                    o.uc = true;
                    o.d = true;
                    o.eta = true;
                    o.kappa = true;
                    o.mcnemar = true;
                }
                "CHISQ" => o.chisq = true,
                // PHI is Phi and Cramer's V; CC is the contingency coefficient.
                "PHI" => o.phi = true,
                "CC" => o.cc = true,
                "BTAU" => o.btau = true,
                "CTAU" => o.ctau = true,
                "GAMMA" => o.gamma = true,
                "CORR" => o.corr = true,
                "LAMBDA" => o.lambda = true,
                "UC" => o.uc = true,
                "D" => o.d = true,
                "ETA" => o.eta = true,
                "KAPPA" => o.kappa = true,
                "MCNEMAR" => o.mcnemar = true,
                _ => {}
            }
        }
    }
    if let Some(tokens) = subs.get("CELLS") {
        let cell_words = words(tokens);
        o.cells_none = !cell_words.is_empty() && cell_words.iter().all(|w| w == "NONE");
        for word in cell_words {
            match word.as_str() {
                "COUNT" => {}
                "EXPECTED" => o.expected = true,
                "ROW" => o.row_pct = true,
                "COLUMN" | "COL" => o.col_pct = true,
                "TOTAL" => o.total_pct = true,
                "RESID" => o.resid = true,
                "SRESID" => o.sresid = true,
                "ASRESID" => o.asresid = true,
                "ALL" => {
                    o.expected = true;
                    o.row_pct = true;
                    o.col_pct = true;
                    o.total_pct = true;
                    o.resid = true;
                    o.sresid = true;
                    o.asresid = true;
                }
                _ => {}
            }
        }
    }
    o
}

fn ln_factorial(n: u64) -> f64 {
    // ln Gamma(n+1)
    let x = n as f64 + 1.0;
    // Inline Lanczos (matches dist's private implementation).
    const COF: [f64; 6] = [
        76.18009172947146,
        -86.50532032941677,
        24.01409824083091,
        -1.231739572450155,
        0.1208650973866179e-2,
        -0.5395239384953e-5,
    ];
    let mut y = x;
    let tmp = x + 5.5;
    let tmp = tmp - (x + 0.5) * tmp.ln();
    let mut ser = 1.000000000190015;
    for c in COF {
        y += 1.0;
        ser += c / y;
    }
    -tmp + (2.5066282746310005 * ser / x).ln()
}

fn fisher_two_tailed(a: f64, b: f64, c: f64, d: f64) -> f64 {
    let a = a.round() as i64;
    let b = b.round() as i64;
    let c = c.round() as i64;
    let d = d.round() as i64;
    if a < 0 || b < 0 || c < 0 || d < 0 {
        return f64::NAN;
    }
    let r1 = a + b;
    let r2 = c + d;
    let c1 = a + c;
    let n = r1 + r2;
    let ln_den = ln_factorial(n as u64) - ln_factorial(r1 as u64) - ln_factorial(r2 as u64);
    let prob = |k: i64| {
        if k < 0 || k > r1.min(c1) || (c1 - k) < 0 || (r1 - k) < 0 {
            return 0.0;
        }
        (ln_factorial(r1 as u64)
            + ln_factorial(r2 as u64)
            + ln_factorial(c1 as u64)
            + ln_factorial((n - c1) as u64)
            - ln_factorial(n as u64)
            - ln_factorial(k as u64)
            - ln_factorial((r1 - k) as u64)
            - ln_factorial((c1 - k) as u64)
            - ln_factorial((n - c1 - r1 + k) as u64))
        .exp()
    };
    let _ = ln_den;
    let p_obs = prob(a);
    let lo = 0.max(c1 - r2);
    let hi = r1.min(c1);
    let mut total = 0.0;
    for k in lo..=hi {
        let p = prob(k);
        if p <= p_obs * (1.0 + 1e-9) {
            total += p;
        }
    }
    total.min(1.0)
}

/// One-tailed Fisher exact significance, as in _SPSS Statistical Algorithms_
/// Appendix 5 (PSPP's `calc_fisher`): the table is first oriented so that the
/// tail summed is the one on the observed side. Summing the lower tail of the
/// first cell regardless gave .881 for [[3,3],[1,2]], where SPSS and SciPy's
/// observed-direction test give .595.
fn fisher_one_tailed(a: f64, b: f64, c: f64, d: f64) -> f64 {
    let (mut a, mut b, mut c, mut d) = (
        (a + 0.5).floor() as i64,
        (b + 0.5).floor() as i64,
        (c + 0.5).floor() as i64,
        (d + 0.5).floor() as i64,
    );
    if a < 0 || b < 0 || c < 0 || d < 0 {
        return f64::NAN;
    }
    if c.min(d) < a.min(b) {
        std::mem::swap(&mut a, &mut c);
        std::mem::swap(&mut b, &mut d);
    }
    if b.min(d) < a.min(c) {
        std::mem::swap(&mut a, &mut b);
        std::mem::swap(&mut c, &mut d);
    }
    if b * c < a * d {
        if b < c {
            std::mem::swap(&mut a, &mut b);
            std::mem::swap(&mut c, &mut d);
        } else {
            std::mem::swap(&mut a, &mut c);
            std::mem::swap(&mut b, &mut d);
        }
    }
    let pr = |a: i64, b: i64, c: i64, d: i64| -> f64 {
        let n = (a + b + c + d) as u64;
        (ln_factorial((a + b) as u64)
            + ln_factorial((c + d) as u64)
            + ln_factorial((a + c) as u64)
            + ln_factorial((b + d) as u64)
            - ln_factorial(n)
            - ln_factorial(a as u64)
            - ln_factorial(b as u64)
            - ln_factorial(c as u64)
            - ln_factorial(d as u64))
        .exp()
    };
    let mut p = pr(a, b, c, d);
    for x in 1..=a {
        p += pr(a - x, b + x, c + x, d - x);
    }
    p.min(1.0)
}

fn mcnemar_exact(b: f64, c: f64) -> (f64, f64, f64, f64) {
    let b = b.round().max(0.0);
    let c = c.round().max(0.0);
    let n = b + c;
    if n == 0.0 {
        return (0.0, 1.0, 1.0, 1.0);
    }
    let n_int = n as u64;
    let ln_half_n = n * 0.5f64.ln();
    let prob = |k: f64| {
        let ln =
            ln_factorial(n_int) - ln_factorial(k as u64) - ln_factorial((n - k) as u64) + ln_half_n;
        ln.exp()
    };
    let p_obs = prob(b.min(c));
    let mut two = 0.0;
    for k in 0..=n_int {
        let p = prob(k as f64);
        if p <= p_obs * (1.0 + 1e-9) {
            two += p;
        }
    }
    let two = two.min(1.0);
    let one = (0..=(b.min(c) as u64))
        .map(|k| prob(k as f64))
        .sum::<f64>()
        .min(1.0);
    (n, two, one, p_obs)
}

fn kappa_stats(table: &[Vec<f64>], n: f64) -> Option<(f64, f64, f64, f64)> {
    if n <= 0.0 || table.is_empty() || table[0].len() != table.len() {
        return None;
    }
    let k = table.len();
    let mut agree = 0.0;
    let mut row = vec![0.0; k];
    let mut col = vec![0.0; k];
    for i in 0..k {
        for j in 0..k {
            let p = table[i][j] / n;
            if i == j {
                agree += p;
            }
            row[i] += p;
            col[j] += p;
        }
    }
    let pe: f64 = (0..k).map(|i| row[i] * col[i]).sum();
    if (1.0 - pe).abs() < 1e-15 {
        return None;
    }
    let kappa = (agree - pe) / (1.0 - pe);
    let mut term_a = 0.0;
    for i in 0..k {
        let p_ii = table[i][i] / n;
        term_a += p_ii * (1.0 - (row[i] + col[i]) * (1.0 - kappa)).powi(2);
    }
    let mut term_b = 0.0;
    for i in 0..k {
        for j in 0..k {
            if i == j {
                continue;
            }
            let p = table[i][j] / n;
            term_b += p * (col[i] + row[j]).powi(2);
        }
    }
    term_b *= (1.0 - kappa).powi(2);
    let term_c = (kappa - pe * (1.0 - kappa)).powi(2);
    let var = (term_a + term_b - term_c) / (1.0 - pe).powi(2) / n;
    let ase = var.max(0.0).sqrt();
    let mut term_c0 = 0.0;
    for i in 0..k {
        term_c0 += col[i] * row[i] * (col[i] + row[i]);
    }
    let var0 = (pe + pe * pe - term_c0) / (1.0 - pe).powi(2) / n;
    let ase0 = var0.max(0.0).sqrt();
    let z = kappa / ase0;
    let p = dist::norm_two_tail(z);
    Some((kappa, ase, z, p))
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let (tables, warnings) = {
        let data = session.active();
        build(
            data,
            command,
            include_missing,
            session.settings.format_decimals,
        )?
    };
    for warning in warnings {
        session.emit(OutputItem::Text(format!("warning: CROSSTABS: {warning}")));
    }
    for table in tables {
        session.emit(OutputItem::Table(table));
    }
    Ok(())
}

fn build(
    data: &stubhead_core::Dataset,
    command: &Command,
    include_missing: bool,
    decimals: u8,
) -> Result<(Vec<Table>, Vec<String>)> {
    let subs = parse_subcommands(&command.tokens);
    let mut opts = parse_options(&subs);
    opts.count = CountRule::from_tokens(&command.tokens);
    opts.decimals = decimals;

    let mut bounds = HashMap::new();
    if let Some(var_toks) = subs.get("VARIABLES").or_else(|| subs.get("VAR")) {
        bounds.extend(parse_integer_bounds(data, var_toks));
    } else if subs.body.first().is_some_and(|t| t.is_word("VARIABLES")) {
        bounds.extend(parse_integer_bounds(data, &subs.body[1..]));
    }

    let table_tokens: Vec<stubhead_core::Token> = subs
        .get("TABLES")
        .or_else(|| subs.get("TABLE"))
        .map(|t| t.to_vec())
        .unwrap_or_else(|| subs.body.clone());

    // Split on `BY` into 2-way (row BY col) or 3-way (row BY col BY layer).
    let mut segments: Vec<&[Token]> = Vec::new();
    let mut start = 0;
    for (i, tok) in table_tokens.iter().enumerate() {
        if tok.is_word("BY") {
            segments.push(&table_tokens[start..i]);
            start = i + 1;
        }
    }
    segments.push(&table_tokens[start..]);
    if segments.len() < 2 {
        return Err(Error::semantic("CROSSTABS: expected '<row> BY <column>'"));
    }
    let rows = words_as_vars(data, segments[0]);
    let cols = words_as_vars(data, segments[1]);
    let layers = if segments.len() >= 3 {
        words_as_vars(data, segments[2])
    } else {
        Vec::new()
    };
    if rows.is_empty() || cols.is_empty() {
        return Err(Error::semantic("CROSSTABS: no row or column variables"));
    }

    let mut out = Vec::new();
    if layers.is_empty() {
        for (&row_idx, &col_idx) in rows.iter().zip(cols.iter()) {
            crosstab(
                &mut out,
                data,
                row_idx,
                col_idx,
                include_missing,
                &opts,
                &bounds,
            );
        }
    } else {
        for &row_idx in &rows {
            for &col_idx in &cols {
                for &layer_idx in &layers {
                    crosstab_3way(
                        &mut out,
                        data,
                        row_idx,
                        col_idx,
                        layer_idx,
                        include_missing,
                        &opts,
                        &bounds,
                    );
                }
            }
        }
    }
    Ok((out, opts.warnings.take()))
}

/// Rounds (or truncates) every cell under `/COUNT CELL`. A row or column whose
/// cells all fall to zero is dropped, as PSPP drops zero cells before it
/// enumerates categories, unless integer mode fixed the axis range.
fn round_cells(
    cells: &mut Vec<Vec<f64>>,
    rows: &mut Axis,
    cols: &mut Axis,
    rule: &CountRule,
    bounds: &HashMap<usize, (i64, i64)>,
) {
    for v in cells.iter_mut().flatten() {
        *v = rule.cell(*v);
        if *v < 0.0 {
            *v = 0.0;
        }
    }
    if !bounds.contains_key(&rows.var) {
        let keep: Vec<bool> = cells.iter().map(|r| r.iter().any(|&v| v != 0.0)).collect();
        let mut k = keep.iter();
        cells.retain(|_| *k.next().unwrap());
        let mut k = keep.iter();
        rows.cats.retain(|_| *k.next().unwrap());
        let mut k = keep.iter();
        rows.labels.retain(|_| *k.next().unwrap());
    }
    if !bounds.contains_key(&cols.var) {
        let nc = cols.cats.len();
        let keep: Vec<bool> = (0..nc).map(|j| cells.iter().any(|r| r[j] != 0.0)).collect();
        for r in cells.iter_mut() {
            let mut k = keep.iter();
            r.retain(|_| *k.next().unwrap());
        }
        let mut k = keep.iter();
        cols.cats.retain(|_| *k.next().unwrap());
        let mut k = keep.iter();
        cols.labels.retain(|_| *k.next().unwrap());
    }
}

fn crosstab(
    out: &mut Vec<Table>,
    ds: &stubhead_core::Dataset,
    row_idx: usize,
    col_idx: usize,
    include_missing: bool,
    opts: &Options,
    bounds: &HashMap<usize, (i64, i64)>,
) {
    let weight = |c: usize| opts.count.case_weight(case_weight(ds, c));
    let raw_total: f64 = (0..ds.n_cases()).map(weight).sum();
    let valid_cases: Vec<usize> = (0..ds.n_cases())
        .filter(|&c| {
            weight(c) > 0.0
                && case_usable(ds, row_idx, c, include_missing)
                && case_usable(ds, col_idx, c, include_missing)
                && case_in_bounds(ds, row_idx, c, bounds)
                && case_in_bounds(ds, col_idx, c, bounds)
        })
        .collect();
    let mut axis_rows = build_axis(ds, row_idx, &valid_cases, include_missing, bounds);
    let mut axis_cols = build_axis(ds, col_idx, &valid_cases, include_missing, bounds);

    let mut cells = vec![vec![0.0f64; axis_cols.cats.len()]; axis_rows.cats.len()];
    let mut raw_valid = 0.0;
    for &case in &valid_cases {
        let (Some(i), Some(j)) = (
            cat_index(&axis_rows, ds, case),
            cat_index(&axis_cols, ds, case),
        ) else {
            continue;
        };
        let w = weight(case);
        cells[i][j] += w;
        raw_valid += w;
    }
    if opts.count.round_cell {
        round_cells(
            &mut cells,
            &mut axis_rows,
            &mut axis_cols,
            &opts.count,
            bounds,
        );
    }
    let nr = axis_rows.cats.len();
    let nc = axis_cols.cats.len();
    let valid_n: f64 = cells.iter().flatten().sum();
    // Missing cases are not cells, so they keep their weights; the total is
    // valid + missing, as in PSPP's summary.
    let total_weight = valid_n + (raw_total - raw_valid);

    // Case processing summary.
    let mut summary = Table::new(
        "Summary",
        vec![
            "".into(),
            "Cases".into(),
            "".into(),
            "".into(),
            "".into(),
            "".into(),
            "".into(),
        ],
    );
    summary.push_row(vec![
        Cell::Empty,
        Cell::Text("Valid".into()),
        Cell::Empty,
        Cell::Text("Missing".into()),
        Cell::Empty,
        Cell::Text("Total".into()),
        Cell::Empty,
    ]);
    summary.push_row(vec![
        Cell::Empty,
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
    ]);
    summary.push_row(vec![
        Cell::Text(format!(
            "{} × {}",
            ds.dict.vars[row_idx].name, ds.dict.vars[col_idx].name
        )),
        xtab_count_cell(ds, valid_n),
        pct_cell(100.0 * valid_n / total_weight.max(1e-300)),
        xtab_count_cell(ds, total_weight - valid_n),
        pct_cell(100.0 * (total_weight - valid_n) / total_weight.max(1e-300)),
        xtab_count_cell(ds, total_weight),
        pct_cell(100.0),
    ]);
    out.push(summary);

    // Crosstab body with nested column variable header.
    let title = format!(
        "{} × {}",
        ds.dict.vars[row_idx].name, ds.dict.vars[col_idx].name
    );
    if nr == 0 || nc == 0 {
        let mut table = Table::new(title, vec!["".into(), "".into(), "".into(), "Total".into()]);
        table.push_row(vec![
            Cell::Text("Total".into()),
            Cell::Empty,
            Cell::Text("Count".into()),
            count_cell(0.0),
        ]);
        out.push(table);
        return;
    }

    let mut column_titles: Vec<String> = vec!["".into(), "".into(), "".into()];
    column_titles.push(ds.dict.vars[col_idx].name.clone());
    for _ in 1..nc {
        column_titles.push(String::new());
    }
    column_titles.push("Total".into());
    let mut table = Table::new(title, column_titles);
    let mut subheader = vec![Cell::Empty, Cell::Empty, Cell::Empty];
    for lbl in &axis_cols.labels {
        subheader.push(Cell::Text(lbl.clone()));
    }
    subheader.push(Cell::Empty);
    table.push_row(subheader);

    let row_totals: Vec<f64> = cells.iter().map(|r| r.iter().sum()).collect();
    let col_totals: Vec<f64> = (0..nc)
        .map(|j| (0..nr).map(|i| cells[i][j]).sum())
        .collect();

    for (i, row_label) in axis_rows.labels.iter().enumerate() {
        let mut first = true;
        let mut push = |label: &str, values: Vec<Cell>| {
            let mut row = vec![
                if i == 0 && first {
                    Cell::Text(ds.dict.vars[row_idx].name.clone())
                } else {
                    Cell::Empty
                },
                if first {
                    Cell::Text(row_label.clone())
                } else {
                    Cell::Empty
                },
                Cell::Text(label.to_string()),
            ];
            row.extend(values);
            table.push_row(row);
            first = false;
        };
        if valid_n <= 0.0 {
            push("Count", vec![Cell::Empty; nc + 1]);
            continue;
        }
        push(
            "Count",
            cells[i]
                .iter()
                .map(|v| xtab_count_cell(ds, *v))
                .chain(std::iter::once(xtab_count_cell(ds, row_totals[i])))
                .collect(),
        );
        if opts.expected {
            push(
                "Expected",
                (0..nc)
                    .map(|j| {
                        let e = row_totals[i] * col_totals[j] / valid_n.max(1e-300);
                        num_cell(e, 2)
                    })
                    .chain(std::iter::once(num_cell(row_totals[i], 2)))
                    .collect(),
            );
        }
        if opts.row_pct {
            push(
                "Row %",
                (0..nc)
                    .map(|j| pct_cell(100.0 * cells[i][j] / row_totals[i].max(1e-300)))
                    .chain(std::iter::once(pct_cell(100.0)))
                    .collect(),
            );
        }
        if opts.col_pct {
            push(
                "Column %",
                (0..nc)
                    .map(|j| pct_cell(100.0 * cells[i][j] / col_totals[j].max(1e-300)))
                    .chain(std::iter::once(pct_cell(
                        100.0 * row_totals[i] / valid_n.max(1e-300),
                    )))
                    .collect(),
            );
        }
        if opts.total_pct {
            push(
                "Total %",
                (0..nc)
                    .map(|j| pct_cell(100.0 * cells[i][j] / valid_n.max(1e-300)))
                    .chain(std::iter::once(pct_cell(
                        100.0 * row_totals[i] / valid_n.max(1e-300),
                    )))
                    .collect(),
            );
        }
        if opts.resid || opts.sresid || opts.asresid {
            let resid: Vec<f64> = (0..nc)
                .map(|j| cells[i][j] - row_totals[i] * col_totals[j] / valid_n.max(1e-300))
                .collect();
            if opts.resid {
                push(
                    "Residual",
                    resid
                        .iter()
                        .map(|v| num_cell(*v, 2))
                        .chain(std::iter::once(Cell::Empty))
                        .collect(),
                );
            }
            if opts.sresid {
                push(
                    "Std. Residual",
                    (0..nc)
                        .map(|j| {
                            let e = row_totals[i] * col_totals[j] / valid_n.max(1e-300);
                            if e > 0.0 {
                                num_cell(resid[j] / e.sqrt(), 2)
                            } else {
                                Cell::Text(".".into())
                            }
                        })
                        .chain(std::iter::once(Cell::Empty))
                        .collect(),
                );
            }
            if opts.asresid {
                push(
                    "Adjusted Residual",
                    (0..nc)
                        .map(|j| {
                            let e = row_totals[i] * col_totals[j] / valid_n.max(1e-300);
                            let factor = (1.0 - row_totals[i] / valid_n.max(1e-300))
                                * (1.0 - col_totals[j] / valid_n.max(1e-300));
                            let denom = e * factor;
                            if denom > 0.0 {
                                num_cell(resid[j] / denom.sqrt(), 2)
                            } else {
                                Cell::Text(".".into())
                            }
                        })
                        .chain(std::iter::once(Cell::Empty))
                        .collect(),
                );
            }
        }
    }

    if valid_n <= 0.0 {
        let mut total_row = vec![
            Cell::Text("Total".into()),
            Cell::Empty,
            Cell::Text("Count".into()),
        ];
        total_row.extend(vec![Cell::Empty; nc + 1]);
        table.push_row(total_row);
        if !opts.cells_none {
            out.push(table);
        }
        return;
    }

    let mut total_values: Vec<Cell> = col_totals.iter().map(|v| xtab_count_cell(ds, *v)).collect();
    total_values.push(xtab_count_cell(ds, valid_n));
    let mut total_row = vec![
        Cell::Text("Total".into()),
        Cell::Empty,
        Cell::Text("Count".into()),
    ];
    total_row.extend(total_values);
    table.push_row(total_row);
    if opts.expected {
        let mut expected_row = vec![Cell::Empty, Cell::Empty, Cell::Text("Expected".into())];
        expected_row.extend(col_totals.iter().map(|v| num_cell(*v, 2)));
        expected_row.push(num_cell(valid_n, 2));
        table.push_row(expected_row);
    }
    if opts.row_pct {
        let mut r = vec![Cell::Empty, Cell::Empty, Cell::Text("Row %".into())];
        r.extend(
            col_totals
                .iter()
                .map(|v| pct_cell(100.0 * v / valid_n.max(1e-300))),
        );
        r.push(pct_cell(100.0));
        table.push_row(r);
    }
    if opts.col_pct {
        let mut r = vec![Cell::Empty, Cell::Empty, Cell::Text("Column %".into())];
        for _ in 0..=nc {
            r.push(pct_cell(100.0));
        }
        table.push_row(r);
    }
    if opts.total_pct {
        let mut r = vec![Cell::Empty, Cell::Empty, Cell::Text("Total %".into())];
        r.extend(
            col_totals
                .iter()
                .map(|v| pct_cell(100.0 * v / valid_n.max(1e-300))),
        );
        r.push(pct_cell(100.0));
        table.push_row(r);
    }
    if !opts.cells_none {
        out.push(table);
    }

    // Chi-square family.
    let df = if nr > 1 && nc > 1 {
        (nr - 1) * (nc - 1)
    } else {
        0
    };
    let mut pearson = 0.0;
    let mut lr = 0.0;
    let mut cc = 0.0;
    for i in 0..nr {
        for j in 0..nc {
            let o = cells[i][j];
            let e = row_totals[i] * col_totals[j] / valid_n.max(1e-300);
            if e > 0.0 {
                pearson += (o - e).powi(2) / e;
                if o > 0.0 {
                    lr += o * (o / e).ln();
                }
            }
            if nr == 2 && nc == 2 {
                cc += ((o - e).abs() - 0.5).max(0.0).powi(2) / e.max(1e-300);
            }
        }
    }
    lr *= 2.0;
    if nr == 2 && nc == 2 {
        // Yates' correction is only applied when every expected count is
        // positive.
        if cells.iter().flatten().any(|&o| o == 0.0) {
            cc = f64::NAN;
        }
    }
    let is_2x2 = nr == 2 && nc == 2;

    let mut columns = vec![
        "".to_string(),
        "Value".into(),
        "df".into(),
        "Asymptotic Sig. (2-tailed)".into(),
    ];
    if is_2x2 {
        columns.push("Exact Sig. (2-tailed)".into());
        columns.push("Exact Sig. (1-tailed)".into());
    }
    let pad = columns.len().saturating_sub(2);
    if opts.chisq {
        let mut chi = Table::new("Chi-Square Tests", columns);
        let p = if df > 0 {
            dist::chi2_sf(pearson, df as f64)
        } else {
            f64::NAN
        };
        if df > 0 {
            chi.push_row(vec![
                Cell::Text("Pearson Chi-Square".into()),
                num_cell(pearson, 2),
                xtab_count_cell(ds, df as f64),
                num_cell(p, 3),
            ]);
            if is_2x2 {
                chi.push_row(vec![
                    Cell::Text("Continuity Correction".into()),
                    num_cell(cc, 2),
                    xtab_count_cell(ds, 1.0),
                    num_cell(dist::chi2_sf(cc, 1.0), 3),
                    Cell::Empty,
                    Cell::Empty,
                ]);
            }
            chi.push_row(vec![
                Cell::Text("Likelihood Ratio".into()),
                num_cell(lr, 2),
                xtab_count_cell(ds, df as f64),
                num_cell(dist::chi2_sf(lr, df as f64), 3),
            ]);
            if is_2x2 {
                let a = cells[0][0];
                let b = cells[0][1];
                let c = cells[1][0];
                let d = cells[1][1];
                let two = fisher_two_tailed(a, b, c, d);
                let one = fisher_one_tailed(a, b, c, d);
                chi.push_row(vec![
                    Cell::Text("Fisher's Exact Test".into()),
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Empty,
                    num_cell(two, 3),
                    num_cell(one, 3),
                ]);
            }
            // Linear-by-linear association for any numeric r x c table.
            if ds.dict.vars[row_idx].is_numeric() && ds.dict.vars[col_idx].is_numeric() {
                let mut sx = 0.0;
                let mut sy = 0.0;
                let mut sxx = 0.0;
                let mut syy = 0.0;
                let mut sxy = 0.0;
                for (i, row) in cells.iter().enumerate() {
                    if let Some(x) = cat_score(&axis_rows, i) {
                        for (j, &o) in row.iter().enumerate() {
                            if let Some(y) = cat_score(&axis_cols, j) {
                                sx += o * x;
                                sy += o * y;
                                sxx += o * x * x;
                                syy += o * y * y;
                                sxy += o * x * y;
                            }
                        }
                    }
                }
                let cov = sxy - sx * sy / valid_n.max(1e-300);
                let vx = sxx - sx * sx / valid_n.max(1e-300);
                let vy = syy - sy * sy / valid_n.max(1e-300);
                if vx > 0.0 && vy > 0.0 {
                    let r = cov / (vx * vy).sqrt();
                    let l2 = (valid_n - 1.0) * r * r;
                    let mut lrow = vec![
                        Cell::Text("Linear-by-Linear Association".into()),
                        num_cell(l2, 2),
                        xtab_count_cell(ds, 1.0),
                        num_cell(dist::chi2_sf(l2, 1.0), 3),
                    ];
                    if is_2x2 {
                        lrow.push(Cell::Empty);
                        lrow.push(Cell::Empty);
                    }
                    chi.push_row(lrow);
                }
            }
            let mut n_row = vec![
                Cell::Text("N of Valid Cases".into()),
                xtab_count_cell(ds, valid_n),
            ];
            for _ in 0..pad {
                n_row.push(Cell::Empty);
            }
            chi.push_row(n_row);
        } else {
            let mut n_row = vec![
                Cell::Text("N of Valid Cases".into()),
                xtab_count_cell(ds, valid_n),
            ];
            for _ in 0..pad {
                n_row.push(Cell::Empty);
            }
            chi.push_row(n_row);
        }
        out.push(chi);
    }

    // Symmetric and directional measures of association.
    let numeric = ds.dict.vars[row_idx].is_numeric() && ds.dict.vars[col_idx].is_numeric();
    let scores = |axis: &Axis, n: usize| -> Vec<f64> {
        (0..n)
            .map(|k| cat_score(axis, k).unwrap_or(k as f64 + 1.0))
            .collect()
    };
    let xv = scores(&axis_rows, nr);
    let yv = scores(&axis_cols, nc);
    measures_tables(
        out,
        &MeasureInput {
            cells: &cells,
            row_totals: &row_totals,
            col_totals: &col_totals,
            n: valid_n,
            pearson,
            xv: &xv,
            yv: &yv,
            numeric,
            row_name: &ds.dict.vars[row_idx].name,
            col_name: &ds.dict.vars[col_idx].name,
            n_cell: xtab_count_cell(ds, valid_n),
        },
        opts,
    );

    // McNemar (2x2 only).
    if opts.mcnemar && is_2x2 {
        let b = cells[0][1];
        let c = cells[1][0];
        let (n, two, one, point) = mcnemar_exact(b, c);
        let mut table = Table::new(
            "McNemar Test",
            vec![
                "".into(),
                "N".into(),
                "Exact Sig. (2-tailed)".into(),
                "Exact Sig. (1-tailed)".into(),
                "Point Probability".into(),
            ],
        );
        table.push_row(vec![
            Cell::Text(format!(
                "{} & {}",
                ds.dict.vars[row_idx].name, ds.dict.vars[col_idx].name
            )),
            count_cell(n),
            num_cell(two, 3),
            num_cell(one, 3),
            num_cell(point, 3),
        ]);
        out.push(table);
    }
}

/// One two-way table's counts and the context its measures need.
struct MeasureInput<'a> {
    cells: &'a [Vec<f64>],
    row_totals: &'a [f64],
    col_totals: &'a [f64],
    n: f64,
    /// Pearson chi-square, already computed for the Chi-Square Tests table.
    pearson: f64,
    /// Category scores: the values themselves for numeric variables.
    xv: &'a [f64],
    yv: &'a [f64],
    /// Both variables numeric: CORR and ETA are only defined then.
    numeric: bool,
    row_name: &'a str,
    col_name: &'a str,
    n_cell: Cell,
}

/// Builds PSPP's two-way "Symmetric Measures" and "Directional Measures"
/// tables: one table each, measures in PSPP's order, and value columns no
/// requested measure fills are left out, as PSPP does.
fn measures_tables(out: &mut Vec<Table>, m: &MeasureInput, opts: &Options) {
    // SPSS shows three decimals; PSPP follows SET FORMAT. More decimals when
    // SET FORMAT asks for them, never fewer than SPSS.
    let dec = opts.decimals.max(3);
    use crate::xtab_measures::{calc_directional, calc_ordinal, calc_r};
    let nr = m.row_totals.len();
    let nc = m.col_totals.len();
    let usable = nr >= 2 && nc >= 2 && m.n > 0.0;
    let opt = |v: Option<f64>| match v {
        Some(x) if x.is_finite() => num_cell(x, dec),
        _ => Cell::Empty,
    };
    let sig = |v: Option<f64>| match v {
        Some(x) if x.is_finite() => num_cell(x, 3),
        _ => Cell::Empty,
    };
    let sig_of = |t: f64| Some(2.0 * dist::norm_sf(t.abs()));

    // Symmetric Measures.
    let mut rows: Vec<[Cell; 6]> = Vec::new();
    let push = |rows: &mut Vec<[Cell; 6]>,
                cat: &mut &str,
                name: &str,
                v: Option<f64>,
                ase: Option<f64>,
                t: Option<f64>,
                p: Option<f64>| {
        rows.push([
            Cell::Text(cat.to_string()),
            Cell::Text(name.to_string()),
            opt(v),
            opt(ase),
            opt(t),
            sig(p),
        ]);
        *cat = "";
    };
    if usable {
        let q = nr.min(nc) as f64;
        let mut nominal = "Nominal by Nominal";
        if opts.phi {
            let phi = (m.pearson / m.n).sqrt();
            push(&mut rows, &mut nominal, "Phi", Some(phi), None, None, None);
            let v = (m.pearson / (m.n * (q - 1.0))).sqrt();
            push(
                &mut rows,
                &mut nominal,
                "Cramer's V",
                Some(v),
                None,
                None,
                None,
            );
        }
        if opts.cc {
            let c = (m.pearson / (m.pearson + m.n)).sqrt();
            push(
                &mut rows,
                &mut nominal,
                "Contingency Coefficient",
                Some(c),
                None,
                None,
                None,
            );
        }
        let mut ordinal = "Ordinal by Ordinal";
        if opts.btau || opts.ctau || opts.gamma {
            let o = calc_ordinal(m.cells, m.row_totals, m.col_totals, m.n);
            if opts.btau {
                push(
                    &mut rows,
                    &mut ordinal,
                    "Kendall's tau-b",
                    Some(o.btau_v),
                    Some(o.btau_ase),
                    Some(o.btau_t),
                    None,
                );
            }
            if opts.ctau {
                push(
                    &mut rows,
                    &mut ordinal,
                    "Kendall's tau-c",
                    Some(o.ctau_v),
                    Some(o.ctau_ase),
                    Some(o.ctau_t),
                    None,
                );
            }
            if opts.gamma {
                push(
                    &mut rows,
                    &mut ordinal,
                    "Gamma",
                    Some(o.gamma_v),
                    Some(o.gamma_ase),
                    Some(o.gamma_t),
                    None,
                );
            }
        }
        if opts.corr && m.numeric {
            let ranks = |totals: &[f64]| -> Vec<f64> {
                let mut below = 0.0;
                totals
                    .iter()
                    .map(|&t| {
                        let r = below + (t + 1.0) / 2.0;
                        below += t;
                        r
                    })
                    .collect()
            };
            let (xr, yr) = (ranks(m.row_totals), ranks(m.col_totals));
            let s = calc_r(m.cells, m.row_totals, m.col_totals, m.n, &xr, &yr);
            push(
                &mut rows,
                &mut ordinal,
                "Spearman Correlation",
                Some(s.0),
                Some(s.1),
                Some(s.2),
                Some(s.3),
            );
            let r = calc_r(m.cells, m.row_totals, m.col_totals, m.n, m.xv, m.yv);
            let mut interval = "Interval by Interval";
            push(
                &mut rows,
                &mut interval,
                "Pearson's R",
                Some(r.0),
                Some(r.1),
                Some(r.2),
                Some(r.3),
            );
        }
    }
    if opts.kappa
        && let Some((kappa, ase, z, p)) = kappa_stats(m.cells, m.n)
    {
        let mut agreement = "Measure of Agreement";
        push(
            &mut rows,
            &mut agreement,
            "Kappa",
            Some(kappa),
            Some(ase),
            Some(z),
            Some(p),
        );
    }
    if !rows.is_empty() {
        let heads = [
            "",
            "",
            "Value",
            "Asymp. Std. Error",
            "Approx. T",
            "Approx. Sig.",
        ];
        // Value is always shown; the other columns only when a measure fills them.
        let keep: Vec<bool> = (0..6)
            .map(|c| c <= 2 || rows.iter().any(|r| !matches!(r[c], Cell::Empty)))
            .collect();
        let pick = |cells: Vec<Cell>| -> Vec<Cell> {
            cells
                .into_iter()
                .zip(&keep)
                .filter(|(_, k)| **k)
                .map(|(c, _)| c)
                .collect()
        };
        let mut table = Table::new(
            "Symmetric Measures",
            heads
                .iter()
                .zip(&keep)
                .filter(|(_, k)| **k)
                .map(|(h, _)| h.to_string())
                .collect(),
        );
        for r in rows {
            table.push_row(pick(r.into()));
        }
        let mut n_row = vec![
            Cell::Text("N of Valid Cases".into()),
            Cell::Empty,
            m.n_cell.clone(),
        ];
        n_row.extend(std::iter::repeat_n(Cell::Empty, 3));
        table.push_row(pick(n_row));
        out.push(table);
    }

    if (opts.corr || opts.eta) && !m.numeric {
        let which = match (opts.corr, opts.eta) {
            (true, true) => "CORR and ETA need",
            (true, false) => "CORR needs",
            _ => "ETA needs",
        };
        opts.warnings.borrow_mut().push(format!(
            "{which} numeric variables, so they were not computed for {} × {}.",
            m.row_name, m.col_name
        ));
    }

    // Directional Measures.
    let want_eta = opts.eta && m.numeric;
    if !usable || !(opts.lambda || opts.uc || opts.d || want_eta) {
        return;
    }
    let r_dep = format!("{} Dependent", m.row_name);
    let c_dep = format!("{} Dependent", m.col_name);
    let mut table = Table::new(
        "Directional Measures",
        [
            "",
            "",
            "",
            "Value",
            "Asymp. Std. Error",
            "Approx. T",
            "Approx. Sig.",
        ]
        .iter()
        .map(|h| h.to_string())
        .collect(),
    );
    let mut row = |cat: &mut &str,
                   stat: &mut &str,
                   sub: &str,
                   v: Option<f64>,
                   ase: Option<f64>,
                   t: Option<f64>,
                   p: Option<f64>| {
        table.push_row(vec![
            Cell::Text(cat.to_string()),
            Cell::Text(stat.to_string()),
            Cell::Text(sub.to_string()),
            opt(v),
            opt(ase),
            opt(t),
            sig(p),
        ]);
        *cat = "";
        *stat = "";
    };
    let dir = calc_directional(m.cells, m.row_totals, m.col_totals, m.n, m.xv, m.yv);
    let mut nominal = "Nominal by Nominal";
    if opts.lambda {
        let mut stat = "Lambda";
        for (k, sub) in ["Symmetric", r_dep.as_str(), c_dep.as_str()]
            .iter()
            .enumerate()
        {
            row(
                &mut nominal,
                &mut stat,
                sub,
                dir.lam_v[k],
                dir.lam_ase[k],
                dir.lam_t[k],
                dir.lam_sig[k],
            );
        }
        let mut stat = "Goodman and Kruskal tau";
        row(
            &mut nominal,
            &mut stat,
            &r_dep,
            dir.gk_tau_r,
            None,
            None,
            None,
        );
        row(
            &mut nominal,
            &mut stat,
            &c_dep,
            dir.gk_tau_c,
            None,
            None,
            None,
        );
    }
    if opts.uc {
        let mut stat = "Uncertainty Coefficient";
        for (k, sub) in ["Symmetric", r_dep.as_str(), c_dep.as_str()]
            .iter()
            .enumerate()
        {
            row(
                &mut nominal,
                &mut stat,
                sub,
                dir.uc_v[k],
                dir.uc_ase[k],
                dir.uc_t[k],
                None,
            );
        }
    }
    if opts.d {
        let o = calc_ordinal(m.cells, m.row_totals, m.col_totals, m.n);
        let mut ordinal = "Ordinal by Ordinal";
        let mut stat = "Somers' d";
        for (k, sub) in ["Symmetric", r_dep.as_str(), c_dep.as_str()]
            .iter()
            .enumerate()
        {
            let ase = (k > 0).then_some(o.somers_ase[k]);
            row(
                &mut ordinal,
                &mut stat,
                sub,
                Some(o.somers_v[k]),
                ase,
                Some(o.somers_t[k]),
                sig_of(o.somers_t[k]),
            );
        }
    }
    if want_eta {
        let mut interval = "Nominal by Interval";
        let mut stat = "Eta";
        row(
            &mut interval,
            &mut stat,
            &r_dep,
            dir.eta_r,
            None,
            None,
            None,
        );
        row(
            &mut interval,
            &mut stat,
            &c_dep,
            dir.eta_c,
            None,
            None,
            None,
        );
    }
    out.push(table);
}

fn cat_score(axis: &Axis, index: usize) -> Option<f64> {
    match axis.cats.get(index)? {
        CatKey::Num(v) => Some(*v),
        CatKey::Str(_) => Some(index as f64 + 1.0),
    }
}

#[allow(clippy::too_many_arguments)]
fn crosstab_3way(
    out: &mut Vec<Table>,
    ds: &stubhead_core::Dataset,
    row_idx: usize,
    col_idx: usize,
    layer_idx: usize,
    include_missing: bool,
    opts: &Options,
    bounds: &HashMap<usize, (i64, i64)>,
) {
    let total_weight: f64 = (0..ds.n_cases()).map(|c| case_weight(ds, c)).sum();
    let valid_cases: Vec<usize> = (0..ds.n_cases())
        .filter(|&c| {
            case_weight(ds, c) > 0.0
                && case_usable(ds, row_idx, c, include_missing)
                && case_usable(ds, col_idx, c, include_missing)
                && case_usable(ds, layer_idx, c, include_missing)
                && case_in_bounds(ds, row_idx, c, bounds)
                && case_in_bounds(ds, col_idx, c, bounds)
                && case_in_bounds(ds, layer_idx, c, bounds)
        })
        .collect();
    let valid_n: f64 = valid_cases.iter().map(|&c| case_weight(ds, c)).sum();
    let axis_layer = build_axis(ds, layer_idx, &valid_cases, include_missing, bounds);
    let axis_cols = build_axis(ds, col_idx, &valid_cases, include_missing, bounds);
    let nc = axis_cols.cats.len();

    let title = format!(
        "{} × {} × {}",
        ds.dict.vars[row_idx].name, ds.dict.vars[col_idx].name, ds.dict.vars[layer_idx].name
    );

    let mut summary = Table::new(
        "Summary",
        vec![
            "".into(),
            "Cases".into(),
            "".into(),
            "".into(),
            "".into(),
            "".into(),
            "".into(),
        ],
    );
    summary.push_row(vec![
        Cell::Empty,
        Cell::Text("Valid".into()),
        Cell::Empty,
        Cell::Text("Missing".into()),
        Cell::Empty,
        Cell::Text("Total".into()),
        Cell::Empty,
    ]);
    summary.push_row(vec![
        Cell::Empty,
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
    ]);
    summary.push_row(vec![
        Cell::Text(title.clone()),
        xtab_count_cell(ds, valid_n),
        pct_cell(100.0 * valid_n / total_weight.max(1e-300)),
        xtab_count_cell(ds, total_weight - valid_n),
        pct_cell(100.0 * (total_weight - valid_n) / total_weight.max(1e-300)),
        xtab_count_cell(ds, total_weight),
        pct_cell(100.0),
    ]);
    out.push(summary);

    let mut col_titles = vec!["".into(), "".into(), "".into(), "".into(), "".into()];
    if nc > 0 {
        col_titles.push(ds.dict.vars[col_idx].name.clone());
        for _ in 1..nc {
            col_titles.push(String::new());
        }
    }
    col_titles.push("Total".into());
    let mut table = Table::new(title, col_titles);
    let mut subheader = vec![
        Cell::Empty,
        Cell::Empty,
        Cell::Empty,
        Cell::Empty,
        Cell::Empty,
    ];
    for lbl in &axis_cols.labels {
        subheader.push(Cell::Text(lbl.clone()));
    }
    subheader.push(Cell::Empty);
    table.push_row(subheader);

    let mut chi = Table::new(
        "Chi-Square Tests",
        vec![
            "".into(),
            "".into(),
            "".into(),
            "Value".into(),
            "df".into(),
            "Asymptotic Sig. (2-tailed)".into(),
        ],
    );

    for (li, layer_lbl) in axis_layer.labels.iter().enumerate() {
        let layer_cases: Vec<usize> = valid_cases
            .iter()
            .copied()
            .filter(|&c| cat_index(&axis_layer, ds, c) == Some(li))
            .collect();
        let axis_rows = build_axis(ds, row_idx, &layer_cases, include_missing, bounds);
        let nr = axis_rows.cats.len();
        let mut cells = vec![vec![0.0f64; nc]; nr];
        let mut layer_n = 0.0;
        for &c in &layer_cases {
            if let (Some(i), Some(j)) = (cat_index(&axis_rows, ds, c), cat_index(&axis_cols, ds, c))
            {
                let w = case_weight(ds, c);
                cells[i][j] += w;
                layer_n += w;
            }
        }
        let row_totals: Vec<f64> = cells.iter().map(|r| r.iter().sum()).collect();
        let col_totals: Vec<f64> = (0..nc)
            .map(|j| (0..nr).map(|i| cells[i][j]).sum())
            .collect();

        for (i, row_lbl) in axis_rows.labels.iter().enumerate() {
            let mut row = vec![
                if li == 0 && i == 0 {
                    Cell::Text(ds.dict.vars[layer_idx].name.clone())
                } else {
                    Cell::Empty
                },
                if i == 0 {
                    Cell::Text(layer_lbl.clone())
                } else {
                    Cell::Empty
                },
                if i == 0 {
                    Cell::Text(ds.dict.vars[row_idx].name.clone())
                } else {
                    Cell::Empty
                },
                Cell::Text(row_lbl.clone()),
                Cell::Text("Count".into()),
            ];
            for &val in cells[i].iter().take(nc) {
                row.push(xtab_count_cell(ds, val));
            }
            row.push(xtab_count_cell(ds, row_totals[i]));
            table.push_row(row);
        }
        let mut tot = vec![
            Cell::Empty,
            Cell::Empty,
            Cell::Text("Total".into()),
            Cell::Empty,
            Cell::Text("Count".into()),
        ];
        for &ct in &col_totals {
            tot.push(xtab_count_cell(ds, ct));
        }
        tot.push(xtab_count_cell(ds, layer_n));
        table.push_row(tot);

        if opts.chisq || opts.phi {
            let df = if nr > 1 && nc > 1 {
                (nr - 1) * (nc - 1)
            } else {
                0
            };
            let mut pearson = 0.0;
            let mut lr = 0.0;
            for i in 0..nr {
                for j in 0..nc {
                    let o = cells[i][j];
                    let e = row_totals[i] * col_totals[j] / layer_n.max(1e-300);
                    if e > 0.0 {
                        pearson += (o - e).powi(2) / e;
                        if o > 0.0 {
                            lr += o * (o / e).ln();
                        }
                    }
                }
            }
            lr *= 2.0;
            if df > 0 {
                chi.push_row(vec![
                    if li == 0 {
                        Cell::Text(ds.dict.vars[layer_idx].name.clone())
                    } else {
                        Cell::Empty
                    },
                    Cell::Text(layer_lbl.clone()),
                    Cell::Text("Pearson Chi-Square".into()),
                    num_cell(pearson, 2),
                    count_cell(df as f64),
                    num_cell(dist::chi2_sf(pearson, df as f64), 3),
                ]);
                chi.push_row(vec![
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Text("Likelihood Ratio".into()),
                    num_cell(lr, 2),
                    count_cell(df as f64),
                    num_cell(dist::chi2_sf(lr, df as f64), 3),
                ]);
                if ds.dict.vars[row_idx].is_numeric() && ds.dict.vars[col_idx].is_numeric() {
                    let mut sx = 0.0;
                    let mut sy = 0.0;
                    let mut sxx = 0.0;
                    let mut syy = 0.0;
                    let mut sxy = 0.0;
                    for (i, row) in cells.iter().enumerate() {
                        if let Some(x) = cat_score(&axis_rows, i) {
                            for (j, &o) in row.iter().enumerate() {
                                if let Some(y) = cat_score(&axis_cols, j) {
                                    sx += o * x;
                                    sy += o * y;
                                    sxx += o * x * x;
                                    syy += o * y * y;
                                    sxy += o * x * y;
                                }
                            }
                        }
                    }
                    let cov = sxy - sx * sy / layer_n.max(1e-300);
                    let vx = sxx - sx * sx / layer_n.max(1e-300);
                    let vy = syy - sy * sy / layer_n.max(1e-300);
                    if vx > 0.0 && vy > 0.0 {
                        let r = cov / (vx * vy).sqrt();
                        let l2 = (layer_n - 1.0) * r * r;
                        chi.push_row(vec![
                            Cell::Empty,
                            Cell::Empty,
                            Cell::Text("Linear-by-Linear Association".into()),
                            num_cell(l2, 2),
                            count_cell(1.0),
                            num_cell(dist::chi2_sf(l2, 1.0), 3),
                        ]);
                    }
                }
                chi.push_row(vec![
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Text("N of Valid Cases".into()),
                    xtab_count_cell(ds, layer_n),
                    Cell::Empty,
                    Cell::Empty,
                ]);
            }
        }
    }
    out.push(table);
    if (opts.chisq || opts.phi) && !chi.rows.is_empty() {
        out.push(chi);
    }
}
