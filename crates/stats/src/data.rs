//! Shared plumbing: token parsing, case weights, missing-value rules and
//! weighted moments.

use stubhead_core::{ColumnValues, Command, Dataset, Session, Token, TokenKind};

/// SPSS system-missing value in an uncompressed `.sav` file.
pub const SYSMIS: f64 = -1.7976931348623157e308;

pub fn is_sysmiss(v: f64) -> bool {
    v.is_nan() || v <= SYSMIS
}

/// One command split into its leading token run and `/KEYWORD` subcommands.
pub struct Subcommands {
    pub body: Vec<Token>,
    pub subs: Vec<(String, Vec<Token>)>,
}

impl Subcommands {
    pub fn get(&self, name: &str) -> Option<&[Token]> {
        self.subs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
    }
    pub fn get_all(&self, name: &str) -> Vec<&[Token]> {
        self.subs
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
            .collect()
    }
    pub fn has(&self, name: &str) -> bool {
        self.subs.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
    }

    /// SPSS lets the first subcommand drop its slash (`T-TEST GROUPS=g(1 2)
    /// /VARIABLES=x`). When the body opens with one of `keys`, move it into
    /// the subcommand list so `get` finds it either way.
    pub fn promote_leading(&mut self, keys: &[&str]) {
        let Some(TokenKind::Word(first)) = self.body.first().map(|t| &t.kind) else {
            return;
        };
        let Some(key) = keys.iter().find(|k| k.eq_ignore_ascii_case(first)) else {
            return;
        };
        let key = key.to_ascii_uppercase();
        if self.has(&key) {
            return;
        }
        let mut tokens = std::mem::take(&mut self.body);
        tokens.remove(0);
        self.subs.insert(0, (key, tokens));
    }
}

pub fn parse_subcommands(tokens: &[Token]) -> Subcommands {
    let mut parts: Vec<Vec<Token>> = vec![Vec::new()];
    for token in tokens {
        if matches!(token.kind, TokenKind::Punct('/')) {
            parts.push(Vec::new());
        } else {
            parts
                .last_mut()
                .expect("parts always has one entry")
                .push(token.clone());
        }
    }
    let mut iter = parts.into_iter();
    let body = iter.next().unwrap_or_default();
    let subs = iter
        .filter_map(|mut part| {
            if part.is_empty() {
                return None;
            }
            let key = match &part[0].kind {
                TokenKind::Word(w) => w.to_ascii_uppercase(),
                _ => return None,
            };
            part.remove(0);
            Some((key, part))
        })
        .collect();
    Subcommands { body, subs }
}

/// Variables named in a token run, in order, without repeats. Words that are
/// not variables (subcommand keywords, `=`) are skipped; `a TO b` and `ALL`
/// expand as in SPSS (see [`expand_var_list`]).
pub fn words_as_vars(ds: &Dataset, tokens: &[Token]) -> Vec<usize> {
    expand_var_list(ds, tokens)
}

/// [`words_as_vars`] keeping numeric variables only, for procedures that
/// cannot use strings (`ALL` or a `TO` range may sweep strings in).
pub fn numeric_vars(ds: &Dataset, tokens: &[Token]) -> Vec<usize> {
    expand_var_list(ds, tokens)
        .into_iter()
        .filter(|&i| ds.dict.vars[i].is_numeric())
        .collect()
}

/// Expand a variable list supporting `v1 TO v2` ranges and `ALL`.
pub fn expand_var_list(ds: &Dataset, tokens: &[Token]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if let TokenKind::Word(w) = &tokens[i].kind {
            if w.eq_ignore_ascii_case("ALL") {
                for idx in 0..ds.dict.vars.len() {
                    if !out.contains(&idx) {
                        out.push(idx);
                    }
                }
                i += 1;
                continue;
            }
            if let Some(start) = ds.dict.by_name(w) {
                if i + 2 < tokens.len()
                    && tokens[i + 1].is_word("TO")
                    && let TokenKind::Word(end_w) = &tokens[i + 2].kind
                    && let Some(end) = ds.dict.by_name(end_w)
                {
                    let (lo, hi) = if start <= end {
                        (start, end)
                    } else {
                        (end, start)
                    };
                    for idx in lo..=hi {
                        if !out.contains(&idx) {
                            out.push(idx);
                        }
                    }
                    i += 3;
                    continue;
                }
                if !out.contains(&start) {
                    out.push(start);
                }
            }
        }
        i += 1;
    }
    out
}

/// Signed numeric literals from a token run, handling both `Number(-2.0)`
/// and `Punct('-')` followed by `Number(2.0)`.
pub fn signed_numbers(tokens: &[Token]) -> Vec<f64> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].kind {
            TokenKind::Punct('-') => {
                if let Some(Token {
                    kind: TokenKind::Number(v),
                    ..
                }) = tokens.get(i + 1)
                {
                    out.push(-*v);
                    i += 2;
                    continue;
                }
            }
            TokenKind::Punct('+') => {
                if let Some(Token {
                    kind: TokenKind::Number(v),
                    ..
                }) = tokens.get(i + 1)
                {
                    out.push(*v);
                    i += 2;
                    continue;
                }
            }
            TokenKind::Number(v) => out.push(v),
            _ => {}
        }
        i += 1;
    }
    out
}

/// Variable display name: variable label if set, otherwise variable name.
pub fn var_display(ds: &Dataset, idx: usize) -> String {
    let var = &ds.dict.vars[idx];
    if !var.label.is_empty() {
        var.label.clone()
    } else {
        var.name.clone()
    }
}

/// Upper-cased word tokens, useful for option lists.
pub fn words(tokens: &[Token]) -> Vec<String> {
    tokens
        .iter()
        .filter_map(|t| t.word().map(|w| w.to_ascii_uppercase()))
        .collect()
}

pub fn has_word(tokens: &[Token], word: &str) -> bool {
    tokens.iter().any(|t| t.is_word(word))
}

pub fn numbers(tokens: &[Token]) -> Vec<f64> {
    tokens
        .iter()
        .filter_map(|t| match t.kind {
            TokenKind::Number(v) => Some(v),
            _ => None,
        })
        .collect()
}

/// `MISSING=INCLUDE` on the command or the session setting.
pub fn include_user_missing(session: &Session, command: &Command) -> bool {
    let subs = parse_subcommands(&command.tokens);
    let include = subs
        .get("MISSING")
        .is_some_and(|tokens| has_word(tokens, "INCLUDE"));
    include || session.settings.include_user_missing
}

pub fn num_column(ds: &Dataset, idx: usize) -> Option<&[f64]> {
    match &ds.columns.get(idx)?.values {
        ColumnValues::Num(v) => Some(v),
        ColumnValues::Str(_) => None,
    }
}

/// Is the case's value for `idx` usable in an analysis?
pub fn case_usable(ds: &Dataset, idx: usize, case: usize, include_user_missing: bool) -> bool {
    let var = &ds.dict.vars[idx];
    match &ds.columns[idx].values {
        ColumnValues::Num(v) => {
            let x = v[case];
            if is_sysmiss(x) {
                return false;
            }
            include_user_missing || !var.missing.is_missing_num(x)
        }
        ColumnValues::Str(v) => match v.get(case).and_then(|s| s.as_deref()) {
            None => false,
            Some(s) => include_user_missing || !var.missing.is_missing_str(s),
        },
    }
}

/// Frequency weight for a case. Zero means the case is dropped.
pub fn case_weight(ds: &Dataset, case: usize) -> f64 {
    match ds.dict.weight {
        None => 1.0,
        Some(idx) => match &ds.columns.get(idx).map(|c| &c.values) {
            Some(ColumnValues::Num(v)) => {
                let w = v.get(case).copied().unwrap_or(0.0);
                if is_sysmiss(w) || w < 0.0 { 0.0 } else { w }
            }
            _ => 1.0,
        },
    }
}

/// Weighted moment accumulator.
///
/// Values are retained and the central moments are computed in a second pass.
/// The one-pass `sum(x^2) - n*mean^2` shortcut loses all precision when the
/// mean is large relative to the spread (e.g. a constant variable such as
/// 3420), producing negative variances and bogus standard deviations.
#[derive(Clone, Debug)]
pub struct WMoments {
    pub sw: f64,
    swx: f64,
    values: Vec<(f64, f64)>,
    pub min: f64,
    pub max: f64,
    pub n_cases: usize,
}

impl Default for WMoments {
    fn default() -> Self {
        Self::new()
    }
}

impl WMoments {
    pub fn new() -> Self {
        WMoments {
            sw: 0.0,
            swx: 0.0,
            values: Vec::new(),
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            n_cases: 0,
        }
    }
    pub fn add(&mut self, value: f64, weight: f64) {
        if weight <= 0.0 || is_sysmiss(value) {
            return;
        }
        self.sw += weight;
        self.swx += weight * value;
        self.values.push((value, weight));
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        self.n_cases += 1;
    }
    pub fn n(&self) -> f64 {
        self.sw
    }
    pub fn mean(&self) -> f64 {
        if self.sw <= 0.0 {
            return f64::NAN;
        }
        self.swx / self.sw
    }
    /// Weighted central sums: `sum(w d^2)`, `sum(w d^3)`, `sum(w d^4)`,
    /// where `d = x - mean`. Second pass, so constant data yields exactly 0.
    fn central_sums(&self) -> (f64, f64, f64) {
        let mean = self.mean();
        let mut s2 = 0.0;
        let mut s3 = 0.0;
        let mut s4 = 0.0;
        for &(value, weight) in &self.values {
            let d = value - mean;
            let d2 = d * d;
            s2 += weight * d2;
            s3 += weight * d2 * d;
            s4 += weight * d2 * d2;
        }
        (s2, s3, s4)
    }
    /// Unbiased (n-1) variance, clamped at zero against round-off.
    pub fn variance(&self) -> f64 {
        if self.sw <= 1.0 {
            return f64::NAN;
        }
        if self.min == self.max {
            return 0.0;
        }
        let (s2, _, _) = self.central_sums();
        (s2 / (self.sw - 1.0)).max(0.0)
    }
    pub fn stddev(&self) -> f64 {
        self.variance().sqrt()
    }
    pub fn se_mean(&self) -> f64 {
        self.stddev() / self.sw.sqrt()
    }
    pub fn sum(&self) -> f64 {
        self.swx
    }
    #[allow(dead_code)]
    pub fn skewness(&self) -> f64 {
        if self.sw < 3.0 || self.min == self.max {
            return f64::NAN;
        }
        let (s2, s3, _) = self.central_sums();
        let m2 = s2 / self.sw;
        if m2 <= 0.0 {
            return f64::NAN;
        }
        (s3 / self.sw) / m2.powf(1.5)
    }
    /// Excess kurtosis, as SPSS reports it.
    #[allow(dead_code)]
    pub fn kurtosis(&self) -> f64 {
        if self.sw < 4.0 || self.min == self.max {
            return f64::NAN;
        }
        let (s2, _, s4) = self.central_sums();
        let m2 = s2 / self.sw;
        if m2 <= 0.0 {
            return f64::NAN;
        }
        (s4 / self.sw) / (m2 * m2) - 3.0
    }
    pub fn range(&self) -> f64 {
        self.max - self.min
    }
    pub fn se_skewness(&self) -> f64 {
        let n = self.sw;
        if n < 3.0 {
            return f64::NAN;
        }
        (6.0 * n * (n - 1.0) / ((n - 2.0) * (n + 1.0) * (n + 3.0))).sqrt()
    }
    pub fn se_kurtosis(&self) -> f64 {
        let n = self.sw;
        if n < 4.0 {
            return f64::NAN;
        }
        (24.0 * n * (n - 1.0) * (n - 1.0) / ((n - 3.0) * (n - 2.0) * (n + 3.0) * (n + 5.0))).sqrt()
    }
    /// Unbiased Fisher-Pearson skewness G1 as reported by SPSS/PSPP EXAMINE.
    pub fn skewness_unbiased(&self) -> f64 {
        let n = self.sw;
        if n < 3.0 || self.min == self.max {
            return f64::NAN;
        }
        let s = self.stddev();
        if !s.is_finite() || s <= 0.0 {
            return f64::NAN;
        }
        let (_, s3, _) = self.central_sums();
        (n / ((n - 1.0) * (n - 2.0))) * (s3 / (s * s * s))
    }
    /// Unbiased excess kurtosis G2 as reported by SPSS/PSPP EXAMINE.
    pub fn kurtosis_unbiased(&self) -> f64 {
        let n = self.sw;
        if n < 4.0 || self.min == self.max {
            return f64::NAN;
        }
        let s = self.stddev();
        if !s.is_finite() || s <= 0.0 {
            return f64::NAN;
        }
        let (_, _, s4) = self.central_sums();
        let s4_norm = s4 / (s * s * s * s);
        (n * (n + 1.0) / ((n - 1.0) * (n - 2.0) * (n - 3.0))) * s4_norm
            - 3.0 * (n - 1.0) * (n - 1.0) / ((n - 2.0) * (n - 3.0))
    }
    /// Stored `(value, weight)` pairs for order statistics (median, percentiles, trimmed mean).
    pub fn values(&self) -> &[(f64, f64)] {
        &self.values
    }
}

/// Accumulate a variable's usable values, honouring case weights.
pub fn moments_for(ds: &Dataset, idx: usize, include_user_missing: bool) -> WMoments {
    let mut m = WMoments::new();
    if let Some(values) = num_column(ds, idx) {
        for (case, &value) in values.iter().enumerate() {
            if case_usable(ds, idx, case, include_user_missing) {
                m.add(value, case_weight(ds, case));
            }
        }
    }
    m
}

/// Number of cases (weighted) valid on every named variable.
pub fn listwise_n(ds: &Dataset, vars: &[usize], include_user_missing: bool) -> f64 {
    (0..ds.n_cases())
        .filter(|&case| {
            vars.iter()
                .all(|&idx| case_usable(ds, idx, case, include_user_missing))
        })
        .map(|case| case_weight(ds, case))
        .sum()
}

/// Formatting helpers shared by every procedure. SPSS display precision:
/// counts are integers, percentages carry one decimal, and each statistic
/// chooses decimals from its PSPP table.
/// Round half away from zero, as SPSS does (Rust's float formatting rounds
/// ties to even, so `3.125` would otherwise print `3.12`).
fn spss_round(value: f64, decimals: u8) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let scale = 10.0f64.powi(decimals as i32);
    let scaled = value * scale;
    if !scaled.is_finite() {
        return value;
    }
    let rounded = if scaled >= 0.0 {
        (scaled + 0.5).floor()
    } else {
        (scaled - 0.5).ceil()
    };
    let out = rounded / scale;
    if out == 0.0 { 0.0 } else { out }
}

pub fn count_cell(value: f64) -> stubhead_core::Cell {
    if value.is_finite() {
        stubhead_core::Cell::Num(spss_round(value, 0), 0)
    } else {
        stubhead_core::Cell::Text(".".into())
    }
}

pub fn num_cell(value: f64, decimals: u8) -> stubhead_core::Cell {
    if value.is_finite() {
        stubhead_core::Cell::Num(spss_round(value, decimals), decimals)
    } else {
        stubhead_core::Cell::Text(".".into())
    }
}

/// SPSS/PSPP percentage cell without leading zero on `(-1, 1)` (e.g. `.0%`).
pub fn spss_pct_cell(value: f64) -> stubhead_core::Cell {
    if !value.is_finite() {
        return stubhead_core::Cell::Text(".".into());
    }
    let rounded = spss_round(value, 1);
    let mut s = format!("{:.1}%", rounded.abs());
    if rounded.is_sign_negative() && rounded != 0.0 {
        s.insert(0, '-');
    }
    if s.starts_with("0.") {
        s.remove(0);
    } else if s.starts_with("-0.") {
        s.remove(1);
    }
    stubhead_core::Cell::Text(s)
}

/// Decimals of a variable's print format (SPSS prints minimum/maximum as the
/// variable itself would print).
pub fn var_decimals(ds: &Dataset, idx: usize) -> u8 {
    ds.dict.vars[idx].print_format.decimals
}

/// Display label for a numeric category: value label, else the print format.
pub fn numeric_label(ds: &Dataset, idx: usize, value: f64) -> String {
    let var = &ds.dict.vars[idx];
    if let Some(vl) = &var.value_labels
        && let Some(label) = vl.get_num(value)
    {
        return label.to_string();
    }
    let text = var
        .print_format
        .format_num(value)
        .ok()
        .filter(|s| !s.contains('*'))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| format!("{value}"));
    // PSPP prints fractional values without a leading zero (".00").
    if let Some(rest) = text.strip_prefix("0.") {
        format!(".{rest}")
    } else if let Some(rest) = text.strip_prefix("-0.") {
        format!("-.{rest}")
    } else {
        text
    }
}

pub fn string_label(ds: &Dataset, idx: usize, value: &str) -> String {
    let var = &ds.dict.vars[idx];
    if let Some(vl) = &var.value_labels
        && let Some(label) = vl.get_str(value)
    {
        return label.to_string();
    }
    value.to_string()
}
