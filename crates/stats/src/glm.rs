//! GLM / UNIANOVA: Univariate General Linear Model with categorical factors,
//! interactions, continuous covariates, Type I / II / III Sums of Squares,
//! optional Descriptives, Partial Eta Squared, and Parameter Estimates.

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, Error, OutputItem, Result, Session, Table, Token,
    TokenKind,
};

use crate::data::{
    WMoments, case_usable, case_weight, count_cell, expand_var_list, has_word,
    include_user_missing, is_sysmiss, num_cell, num_column, numeric_label, parse_subcommands,
    string_label, var_display, words,
};
use crate::dist;
use crate::linalg::PivotedQr;

#[derive(Clone, Debug, PartialEq)]
enum CatKey {
    Num(f64),
    Str(String),
}

impl CatKey {
    fn cmp_key(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (CatKey::Num(a), CatKey::Num(b)) => a.total_cmp(b),
            (CatKey::Str(a), CatKey::Str(b)) => a.cmp(b),
            (CatKey::Num(_), CatKey::Str(_)) => std::cmp::Ordering::Less,
            (CatKey::Str(_), CatKey::Num(_)) => std::cmp::Ordering::Greater,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SsType {
    Type1,
    Type2,
    Type3,
}

impl SsType {
    fn col_title(self) -> &'static str {
        match self {
            SsType::Type1 => "Type I Sum Of Squares",
            SsType::Type2 => "Type II Sum Of Squares",
            SsType::Type3 => "Type III Sum Of Squares",
        }
    }
}

/// One term in the GLM design, e.g. `[A]`, `[A, B]` (for `A*B`), or `[cov]`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DesignTerm {
    /// Sorted unique variable indices composing this term.
    vars: Vec<usize>,
    /// Display order variable indices as written in `/DESIGN` or default.
    display_vars: Vec<usize>,
}

impl DesignTerm {
    fn new(display_vars: Vec<usize>) -> Self {
        let mut vars = display_vars.clone();
        vars.sort_unstable();
        vars.dedup();
        DesignTerm { vars, display_vars }
    }

    fn contains(&self, other: &DesignTerm) -> bool {
        other.vars.iter().all(|v| self.vars.contains(v))
    }

    fn label(&self, ds: &Dataset) -> String {
        self.display_vars
            .iter()
            .map(|&v| var_display(ds, v))
            .collect::<Vec<_>>()
            .join(" × ")
    }
}

struct FactorInfo {
    var: usize,
    levels: Vec<(CatKey, String)>,
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let tables = {
        let ds = session.active();
        build(ds, command, include_missing)?
    };
    for table in tables {
        session.emit(OutputItem::Table(table));
    }
    Ok(())
}

fn parse_sstype(tokens: &[Token]) -> SsType {
    for (i, tok) in tokens.iter().enumerate() {
        if tok.is_word("SSTYPE") {
            for t in &tokens[i + 1..] {
                match t.kind {
                    TokenKind::Punct('(') | TokenKind::Punct('=') => continue,
                    TokenKind::Number(v) => {
                        return match v.round() as i32 {
                            1 => SsType::Type1,
                            2 => SsType::Type2,
                            _ => SsType::Type3,
                        };
                    }
                    _ => break,
                }
            }
        }
    }
    SsType::Type3
}

fn parse_design(ds: &Dataset, tokens: &[Token]) -> Result<Vec<DesignTerm>> {
    // Strip optional `=` at start.
    let mut i = 0;
    if tokens
        .first()
        .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
    {
        i = 1;
    }
    let mut terms: Vec<DesignTerm> = Vec::new();
    while i < tokens.len() {
        match &tokens[i].kind {
            TokenKind::Punct(',') | TokenKind::Punct('+') => {
                i += 1;
            }
            TokenKind::Word(w) => {
                if w.eq_ignore_ascii_case("INTERCEPT") {
                    i += 1;
                    continue;
                }
                let Some(first_var) = ds.dict.by_name(w) else {
                    return Err(Error::semantic(format!(
                        "GLM: unknown variable '{w}' in /DESIGN"
                    )));
                };
                let mut vars = vec![first_var];
                i += 1;
                while i + 1 < tokens.len()
                    && (matches!(tokens[i].kind, TokenKind::Punct('*')) || tokens[i].is_word("BY"))
                {
                    if let TokenKind::Word(next_w) = &tokens[i + 1].kind {
                        let Some(nv) = ds.dict.by_name(next_w) else {
                            return Err(Error::semantic(format!(
                                "GLM: unknown variable '{next_w}' in /DESIGN"
                            )));
                        };
                        vars.push(nv);
                        i += 2;
                    } else {
                        break;
                    }
                }
                let term = DesignTerm::new(vars);
                if !terms.iter().any(|t| t.vars == term.vars) {
                    terms.push(term);
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    Ok(terms)
}

fn default_design(factors: &[usize], covariates: &[usize]) -> Vec<DesignTerm> {
    let mut terms = Vec::new();
    // Covariates first (SPSS puts covariates before factors in full factorial, or after;
    // either way main effects then 2-way, 3-way, ... interactions of factors).
    for &c in covariates {
        terms.push(DesignTerm::new(vec![c]));
    }
    let nf = factors.len();
    for order in 1..=nf {
        generate_combos(factors, order, 0, &mut Vec::new(), &mut terms);
    }
    terms
}

fn generate_combos(
    factors: &[usize],
    k: usize,
    start: usize,
    cur: &mut Vec<usize>,
    out: &mut Vec<DesignTerm>,
) {
    if cur.len() == k {
        out.push(DesignTerm::new(cur.clone()));
        return;
    }
    for i in start..factors.len() {
        cur.push(factors[i]);
        generate_combos(factors, k, i + 1, cur, out);
        cur.pop();
    }
}

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<Table>> {
    let subs = parse_subcommands(&command.tokens);
    let body = &subs.body;
    if body.is_empty() {
        return Err(Error::semantic("GLM: missing variable specification"));
    }

    // Parse `dep_vars [BY factor1 ...] [WITH cov1 ...]`.
    let by_pos = body.iter().position(|t| t.is_word("BY"));
    let with_pos = body.iter().position(|t| t.is_word("WITH"));

    let dep_end = by_pos.or(with_pos).unwrap_or(body.len());
    let deps = expand_var_list(ds, &body[..dep_end]);
    let factors = match (by_pos, with_pos) {
        (Some(bp), Some(wp)) if wp > bp => expand_var_list(ds, &body[bp + 1..wp]),
        (Some(bp), None) => expand_var_list(ds, &body[bp + 1..]),
        _ => Vec::new(),
    };
    let covariates = match with_pos {
        Some(wp) => expand_var_list(ds, &body[wp + 1..]),
        None => Vec::new(),
    };

    if deps.is_empty() {
        return Err(Error::semantic("GLM: no dependent variable named"));
    }
    for &d in &deps {
        if num_column(ds, d).is_none() {
            return Err(Error::semantic(format!(
                "GLM: dependent variable '{}' must be numeric",
                ds.dict.vars[d].name
            )));
        }
    }
    for &c in &covariates {
        if num_column(ds, c).is_none() {
            return Err(Error::semantic(format!(
                "GLM: covariate '{}' must be numeric",
                ds.dict.vars[c].name
            )));
        }
    }

    let include_intercept = !subs
        .get("INTERCEPT")
        .is_some_and(|t| has_word(t, "EXCLUDE"));

    let ss_type = subs
        .get("METHOD")
        .map(parse_sstype)
        .unwrap_or(SsType::Type3);

    let mut want_desc = false;
    let mut want_etasq = false;
    let mut want_param = false;
    for toks in subs.get_all("PRINT") {
        for w in words(toks) {
            match w.as_str() {
                "DESCRIPTIVES" | "DESC" => want_desc = true,
                "ETASQ" => want_etasq = true,
                "PARAMETER" | "PARAMETERS" => want_param = true,
                _ => {}
            }
        }
    }

    let terms = if let Some(toks) = subs.get("DESIGN") {
        let parsed = parse_design(ds, toks)?;
        if parsed.is_empty() {
            default_design(&factors, &covariates)
        } else {
            parsed
        }
    } else {
        default_design(&factors, &covariates)
    };

    if terms.is_empty() && !include_intercept {
        return Err(Error::semantic("GLM: empty design with intercept excluded"));
    }

    let mut out = Vec::new();
    for &dep in &deps {
        run_univariate_glm(
            &mut out,
            ds,
            dep,
            &factors,
            &covariates,
            &terms,
            include_intercept,
            ss_type,
            include_missing,
            want_desc,
            want_etasq,
            want_param,
        )?;
    }
    Ok(out)
}

fn case_key(ds: &Dataset, var: usize, case: usize, include_missing: bool) -> Option<CatKey> {
    if !case_usable(ds, var, case, include_missing) {
        return None;
    }
    match &ds.columns[var].values {
        ColumnValues::Num(v) => {
            let x = v[case];
            if is_sysmiss(x) {
                None
            } else {
                Some(CatKey::Num(x))
            }
        }
        ColumnValues::Str(v) => v[case].as_deref().map(|s| CatKey::Str(s.to_string())),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_univariate_glm(
    out: &mut Vec<Table>,
    ds: &Dataset,
    dep: usize,
    factors: &[usize],
    covariates: &[usize],
    terms: &[DesignTerm],
    include_intercept: bool,
    ss_type: SsType,
    include_missing: bool,
    want_desc: bool,
    want_etasq: bool,
    want_param: bool,
) -> Result<()> {
    // Collect all variables required by the model for listwise case filtering.
    let mut all_vars = vec![dep];
    for &f in factors {
        if !all_vars.contains(&f) {
            all_vars.push(f);
        }
    }
    for &c in covariates {
        if !all_vars.contains(&c) {
            all_vars.push(c);
        }
    }
    for term in terms {
        for &v in &term.vars {
            if !all_vars.contains(&v) {
                all_vars.push(v);
            }
        }
    }

    let cases: Vec<usize> = (0..ds.n_cases())
        .filter(|&c| {
            case_weight(ds, c) > 0.0
                && all_vars
                    .iter()
                    .all(|&v| case_usable(ds, v, c, include_missing))
        })
        .collect();
    if cases.is_empty() {
        return Err(Error::semantic("GLM: no valid cases"));
    }

    // Build factor level tables.
    let mut factor_infos: Vec<FactorInfo> = Vec::with_capacity(factors.len());
    for &fvar in factors {
        let mut keys: Vec<CatKey> = Vec::new();
        for &c in &cases {
            if let Some(k) = case_key(ds, fvar, c, include_missing)
                && !keys.contains(&k)
            {
                keys.push(k);
            }
        }
        keys.sort_by(|a, b| a.cmp_key(b));
        let levels = keys
            .into_iter()
            .map(|k| {
                let lbl = match &k {
                    CatKey::Num(x) => numeric_label(ds, fvar, *x),
                    CatKey::Str(s) => string_label(ds, fvar, s),
                };
                (k, lbl)
            })
            .collect();
        factor_infos.push(FactorInfo { var: fvar, levels });
    }

    // 1. Between-Subjects Factors table (only when /PRINT=DESCRIPTIVES)
    if want_desc && !factor_infos.is_empty() {
        let mut bsf = Table::new(
            "Between-Subjects Factors",
            vec!["".into(), "Value Label".into(), "N".into()],
        );
        for fi in &factor_infos {
            let flbl = var_display(ds, fi.var);
            for (li, (key, lbl)) in fi.levels.iter().enumerate() {
                let nw: f64 = cases
                    .iter()
                    .filter(|&&c| case_key(ds, fi.var, c, include_missing).as_ref() == Some(key))
                    .map(|&c| case_weight(ds, c))
                    .sum();
                bsf.push_row(vec![
                    if li == 0 {
                        Cell::Text(flbl.clone())
                    } else {
                        Cell::Empty
                    },
                    Cell::Text(lbl.clone()),
                    count_cell(nw),
                ]);
            }
        }
        out.push(bsf);
    }

    // Optional Descriptive Statistics table (cell means across factors).
    if want_desc && !factor_infos.is_empty() {
        emit_glm_descriptives(out, ds, dep, &factor_infos, &cases, include_missing);
    }

    // Build weighted response vector y_w = sqrt(w) * y and design columns per block.
    let dep_col = num_column(ds, dep).expect("validated numeric");
    let n_rows = cases.len();
    let sqrt_w: Vec<f64> = cases.iter().map(|&c| case_weight(ds, c).sqrt()).collect();
    let total_w: f64 = cases.iter().map(|&c| case_weight(ds, c)).sum();
    let y_w: Vec<f64> = cases
        .iter()
        .zip(&sqrt_w)
        .map(|(&c, &sw)| sw * dep_col[c])
        .collect();
    let ss_total_uncorrected: f64 = y_w.iter().map(|v| v * v).sum();
    let y_mean: f64 = cases
        .iter()
        .map(|&c| case_weight(ds, c) * dep_col[c])
        .sum::<f64>()
        / total_w;
    let ss_corrected_total: f64 = cases
        .iter()
        .map(|&c| case_weight(ds, c) * (dep_col[c] - y_mean).powi(2))
        .sum();

    // Precompute factor level index per case for each factor.
    let factor_level_idx: Vec<Vec<usize>> = factor_infos
        .iter()
        .map(|fi| {
            cases
                .iter()
                .map(|&c| {
                    let key = case_key(ds, fi.var, c, include_missing).expect("valid");
                    fi.levels
                        .iter()
                        .position(|(k, _)| k == &key)
                        .expect("present")
                })
                .collect()
        })
        .collect();

    // Build columns for Intercept (if included) and each DesignTerm.
    // Coding:
    // - When include_intercept is true: sum-to-zero (deviation) coding (L-1 cols per factor)
    //   so that Type III SS = SSR(Full) - SSR(Full \ term) matches SPSS & statsmodels C(x, Sum)!
    // - When include_intercept is false: full indicator (0/1) coding (L cols per factor)
    //   so that a 1-way model without intercept spans all L group means!
    let mut all_cols: Vec<Vec<f64>> = Vec::new();
    let mut col_names: Vec<String> = Vec::new();
    let intercept_range: Option<std::ops::Range<usize>> = if include_intercept {
        let start = all_cols.len();
        all_cols.push(sqrt_w.clone());
        col_names.push("Intercept".into());
        Some(start..all_cols.len())
    } else {
        None
    };

    let mut term_ranges: Vec<std::ops::Range<usize>> = Vec::with_capacity(terms.len());
    for term in terms {
        let start = all_cols.len();
        let (tcols, tnames) = build_term_columns(
            ds,
            term,
            &factor_infos,
            &factor_level_idx,
            &cases,
            &sqrt_w,
            include_intercept,
        );
        all_cols.extend(tcols);
        col_names.extend(tnames);
        term_ranges.push(start..all_cols.len());
    }

    // Fit full model with PivotedQr.
    let full_qr = PivotedQr::decompose(&all_cols, n_rows);
    let (ssr_full, sse_full) = full_qr.ssr_and_sse(&y_w);
    let full_rank = full_qr.rank;
    let df_error = (total_w - full_rank as f64).max(0.0);
    let ms_error = if df_error > 0.0 {
        sse_full / df_error
    } else {
        f64::NAN
    };

    let helper_ssr_rank = |col_indices: &[usize]| -> (f64, usize) {
        if col_indices.is_empty() {
            return (0.0, 0);
        }
        let subset: Vec<Vec<f64>> = col_indices.iter().map(|&j| all_cols[j].clone()).collect();
        let qr = PivotedQr::decompose(&subset, n_rows);
        let (ssr, _) = qr.ssr_and_sse(&y_w);
        (ssr, qr.rank)
    };

    // Compute SS and df for Intercept (when included).
    let intercept_ss_df: Option<(f64, usize)> = if let Some(ref ir) = intercept_range {
        match ss_type {
            SsType::Type1 => {
                let cols: Vec<usize> = ir.clone().collect();
                Some(helper_ssr_rank(&cols))
            }
            SsType::Type2 | SsType::Type3 => {
                let without: Vec<usize> = (0..all_cols.len()).filter(|j| !ir.contains(j)).collect();
                let (ssr_wo, rank_wo) = helper_ssr_rank(&without);
                Some((
                    (ssr_full - ssr_wo).max(0.0),
                    full_rank.saturating_sub(rank_wo),
                ))
            }
        }
    } else {
        None
    };

    // Compute SS and df for each term according to Type I / II / III.
    let mut term_ss_df: Vec<(f64, usize)> = Vec::with_capacity(terms.len());
    for (ti, term) in terms.iter().enumerate() {
        let (ss, df) = match ss_type {
            SsType::Type1 => {
                let mut prev_cols: Vec<usize> =
                    intercept_range.iter().flat_map(|r| r.clone()).collect();
                for r in &term_ranges[..ti] {
                    prev_cols.extend(r.clone());
                }
                let mut cur_cols = prev_cols.clone();
                cur_cols.extend(term_ranges[ti].clone());
                let (ssr_prev, rank_prev) = helper_ssr_rank(&prev_cols);
                let (ssr_cur, rank_cur) = helper_ssr_rank(&cur_cols);
                (
                    (ssr_cur - ssr_prev).max(0.0),
                    rank_cur.saturating_sub(rank_prev),
                )
            }
            SsType::Type2 => {
                // Include intercept + all terms NOT containing `term` (i.e. exclude `term`
                // and any higher-order interaction containing all vars of `term`).
                let mut base_cols: Vec<usize> =
                    intercept_range.iter().flat_map(|r| r.clone()).collect();
                for (tj, other) in terms.iter().enumerate() {
                    if !other.contains(term) {
                        base_cols.extend(term_ranges[tj].clone());
                    }
                }
                let mut plus_cols = base_cols.clone();
                plus_cols.extend(term_ranges[ti].clone());
                let (ssr_base, rank_base) = helper_ssr_rank(&base_cols);
                let (ssr_plus, rank_plus) = helper_ssr_rank(&plus_cols);
                (
                    (ssr_plus - ssr_base).max(0.0),
                    rank_plus.saturating_sub(rank_base),
                )
            }
            SsType::Type3 => {
                let tr = &term_ranges[ti];
                let without: Vec<usize> = (0..all_cols.len()).filter(|j| !tr.contains(j)).collect();
                let (ssr_wo, rank_wo) = helper_ssr_rank(&without);
                (
                    (ssr_full - ssr_wo).max(0.0),
                    full_rank.saturating_sub(rank_wo),
                )
            }
        };
        term_ss_df.push((ss, df));
    }

    // Model row statistics & R² / Adjusted R².
    let (model_ss, model_df, r2, adj_r2) = if include_intercept {
        let ss_int0 = total_w * y_mean * y_mean;
        let ss_m = (ssr_full - ss_int0).max(0.0);
        let df_m = full_rank.saturating_sub(1);
        let r2 = if ss_corrected_total > 0.0 {
            (1.0 - sse_full / ss_corrected_total).clamp(0.0, 1.0)
        } else {
            f64::NAN
        };
        let adj = if df_error > 0.0 && total_w > 1.0 && r2.is_finite() {
            1.0 - (1.0 - r2) * (total_w - 1.0) / df_error
        } else {
            f64::NAN
        };
        (ss_m, df_m, r2, adj)
    } else {
        let ss_m = ssr_full;
        let df_m = full_rank;
        let r2 = if ss_total_uncorrected > 0.0 {
            (1.0 - sse_full / ss_total_uncorrected).clamp(0.0, 1.0)
        } else {
            f64::NAN
        };
        let adj = if df_error > 0.0 && total_w > 0.0 && r2.is_finite() {
            1.0 - (1.0 - r2) * total_w / df_error
        } else {
            f64::NAN
        };
        (ss_m, df_m, r2, adj)
    };

    // 2. Tests of Between-Subjects Effects table
    let mut headers = vec![
        "".into(),
        ss_type.col_title().into(),
        "df".into(),
        "Mean Square".into(),
        "F".into(),
        "Sig.".into(),
    ];
    if want_etasq {
        headers.push("Partial Eta Squared".into());
    }
    let mut anova = Table::new("Tests of Between-Subjects Effects", headers);

    let push_effect = |table: &mut Table, name: String, ss: f64, df: usize| {
        let df_f = df as f64;
        let ms = if df > 0 { ss / df_f } else { f64::NAN };
        let f_val = if df > 0 && ms_error > 0.0 {
            ms / ms_error
        } else {
            f64::NAN
        };
        let sig = if f_val.is_finite() && df_error > 0.0 {
            dist::f_sf(f_val, df_f, df_error)
        } else {
            f64::NAN
        };
        let mut row = vec![
            Cell::Text(name),
            num_cell(ss, 3),
            count_cell(df_f),
            num_cell(ms, 3),
            num_cell(f_val, 3),
            num_cell(sig, 3),
        ];
        if want_etasq {
            let eta_p = if ss + sse_full > 0.0 {
                ss / (ss + sse_full)
            } else {
                f64::NAN
            };
            row.push(num_cell(eta_p, 3));
        }
        table.push_row(row);
    };

    push_effect(
        &mut anova,
        if include_intercept {
            "Corrected Model".into()
        } else {
            "Model".into()
        },
        model_ss,
        model_df,
    );

    if let Some((ss_int, df_int)) = intercept_ss_df {
        push_effect(&mut anova, "Intercept".into(), ss_int, df_int);
    }

    for (term, &(ss, df)) in terms.iter().zip(&term_ss_df) {
        push_effect(&mut anova, term.label(ds), ss, df);
    }

    // Error row
    let mut err_row = vec![
        Cell::Text("Error".into()),
        num_cell(sse_full, 3),
        count_cell(df_error),
        num_cell(ms_error, 3),
        Cell::Empty,
        Cell::Empty,
    ];
    if want_etasq {
        err_row.push(Cell::Empty);
    }
    anova.push_row(err_row);

    // Total row (uncorrected)
    let mut tot_row = vec![
        Cell::Text("Total".into()),
        num_cell(ss_total_uncorrected, 3),
        count_cell(total_w),
        Cell::Empty,
        Cell::Empty,
        Cell::Empty,
    ];
    if want_etasq {
        tot_row.push(Cell::Empty);
    }
    anova.push_row(tot_row);

    // Corrected Total row (when intercept included)
    if include_intercept {
        let mut ctot_row = vec![
            Cell::Text("Corrected Total".into()),
            num_cell(ss_corrected_total, 3),
            count_cell((total_w - 1.0).max(0.0)),
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
        ];
        if want_etasq {
            ctot_row.push(Cell::Empty);
        }
        anova.push_row(ctot_row);
    }

    let r2_note = format!(
        "a. R Squared = {:.3} (Adjusted R Squared = {:.3})",
        r2, adj_r2
    );
    anova = anova.with_footnote(r2_note);
    out.push(anova);

    // 3. Optional Parameter Estimates table
    if want_param {
        let (beta, estimable) = full_qr.solve_basic(&y_w);
        let inv_diag = full_qr.basis_inv_diag();
        let crit = if df_error > 0.0 {
            dist::t_quantile_two_tail(0.05, df_error)
        } else {
            f64::NAN
        };
        let mut ptable = Table::new(
            "Parameter Estimates",
            vec![
                "Parameter".into(),
                "B".into(),
                "Std. Error".into(),
                "t".into(),
                "Sig.".into(),
                "95% CI Lower".into(),
                "95% CI Upper".into(),
            ],
        );
        for j in 0..all_cols.len() {
            if estimable[j] {
                let se = inv_diag[j]
                    .map(|d| (d * ms_error).max(0.0).sqrt())
                    .unwrap_or(f64::NAN);
                let t = if se > 0.0 { beta[j] / se } else { f64::NAN };
                let sig = dist::t_two_tail(t, df_error);
                let hw = crit * se;
                ptable.push_row(vec![
                    Cell::Text(col_names[j].clone()),
                    num_cell(beta[j], 3),
                    num_cell(se, 3),
                    num_cell(t, 3),
                    num_cell(sig, 3),
                    num_cell(beta[j] - hw, 3),
                    num_cell(beta[j] + hw, 3),
                ]);
            } else {
                ptable.push_row(vec![
                    Cell::Text(col_names[j].clone()),
                    num_cell(0.0, 3),
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Empty,
                ]);
            }
        }
        out.push(ptable);
    }

    Ok(())
}

/// Build weighted design columns (each multiplied by `sqrt_w`) for a single term.
fn build_term_columns(
    ds: &Dataset,
    term: &DesignTerm,
    factor_infos: &[FactorInfo],
    factor_level_idx: &[Vec<usize>],
    cases: &[usize],
    sqrt_w: &[f64],
    include_intercept: bool,
) -> (Vec<Vec<f64>>, Vec<String>) {
    let n = cases.len();
    // Start with a single constant column of 1.0 (unweighted; multiply by sqrt_w at end).
    let mut cols: Vec<Vec<f64>> = vec![vec![1.0; n]];
    let mut names: Vec<String> = vec![String::new()];

    for &var in &term.display_vars {
        let (vcols, vnames) = if let Some(fpos) = factor_infos.iter().position(|f| f.var == var) {
            let fi = &factor_infos[fpos];
            let l = fi.levels.len();
            let vname = var_display(ds, var);
            if include_intercept {
                // Sum-to-zero (deviation) coding: L - 1 columns.
                let ncols = l.saturating_sub(1);
                let mut out_c = Vec::with_capacity(ncols);
                let mut out_n = Vec::with_capacity(ncols);
                for (lvl, (_, lbl)) in fi.levels.iter().enumerate().take(ncols) {
                    let mut col = Vec::with_capacity(n);
                    for &case_lvl in &factor_level_idx[fpos] {
                        if case_lvl == lvl {
                            col.push(1.0);
                        } else if case_lvl == l - 1 {
                            col.push(-1.0);
                        } else {
                            col.push(0.0);
                        }
                    }
                    out_c.push(col);
                    out_n.push(format!("[{vname}={lbl}]"));
                }
                (out_c, out_n)
            } else {
                // Full indicator (0/1) coding: L columns.
                let mut out_c = Vec::with_capacity(l);
                let mut out_n = Vec::with_capacity(l);
                for (lvl, (_, lbl)) in fi.levels.iter().enumerate() {
                    let col: Vec<f64> = factor_level_idx[fpos]
                        .iter()
                        .map(|&case_lvl| if case_lvl == lvl { 1.0 } else { 0.0 })
                        .collect();
                    out_c.push(col);
                    out_n.push(format!("[{vname}={lbl}]"));
                }
                (out_c, out_n)
            }
        } else {
            // Continuous covariate.
            let num_col = num_column(ds, var).expect("numeric covariate");
            let col: Vec<f64> = cases.iter().map(|&c| num_col[c]).collect();
            (vec![col], vec![var_display(ds, var)])
        };

        // Kronecker product of existing `cols` with `vcols`.
        let mut next_cols = Vec::with_capacity(cols.len() * vcols.len());
        let mut next_names = Vec::with_capacity(names.len() * vnames.len());
        for (c1, n1) in cols.iter().zip(&names) {
            for (c2, n2) in vcols.iter().zip(&vnames) {
                let prod: Vec<f64> = c1.iter().zip(c2).map(|(a, b)| a * b).collect();
                let nm = if n1.is_empty() {
                    n2.clone()
                } else {
                    format!("{n1} * {n2}")
                };
                next_cols.push(prod);
                next_names.push(nm);
            }
        }
        cols = next_cols;
        names = next_names;
    }

    // Apply sqrt(weight) scaling.
    for col in &mut cols {
        for (v, &sw) in col.iter_mut().zip(sqrt_w) {
            *v *= sw;
        }
    }
    (cols, names)
}

fn emit_glm_descriptives(
    out: &mut Vec<Table>,
    ds: &Dataset,
    dep: usize,
    factor_infos: &[FactorInfo],
    cases: &[usize],
    include_missing: bool,
) {
    let dep_col = num_column(ds, dep).expect("numeric");
    let mut headers: Vec<String> = factor_infos
        .iter()
        .map(|fi| var_display(ds, fi.var))
        .collect();
    headers.extend(["Mean".into(), "Std. Deviation".into(), "N".into()]);
    let mut table = Table::new("Descriptive Statistics", headers);

    #[allow(clippy::too_many_arguments)]
    fn recurse(
        table: &mut Table,
        ds: &Dataset,
        dep_col: &[f64],
        factor_infos: &[FactorInfo],
        depth: usize,
        cases: &[usize],
        prefix: &[String],
        include_missing: bool,
    ) {
        if depth == factor_infos.len() {
            let mut m = WMoments::new();
            for &c in cases {
                m.add(dep_col[c], case_weight(ds, c));
            }
            let mut row: Vec<Cell> = prefix.iter().map(|s| Cell::Text(s.clone())).collect();
            row.push(num_cell(m.mean(), 3));
            row.push(num_cell(m.stddev(), 3));
            row.push(count_cell(m.n()));
            table.push_row(row);
            return;
        }
        let fi = &factor_infos[depth];
        for (key, lbl) in &fi.levels {
            let sub: Vec<usize> = cases
                .iter()
                .copied()
                .filter(|&c| case_key(ds, fi.var, c, include_missing).as_ref() == Some(key))
                .collect();
            if sub.is_empty() {
                continue;
            }
            let mut next = prefix.to_vec();
            next.push(lbl.clone());
            recurse(
                table,
                ds,
                dep_col,
                factor_infos,
                depth + 1,
                &sub,
                &next,
                include_missing,
            );
        }
        let mut tot = prefix.to_vec();
        tot.push("Total".into());
        recurse(
            table,
            ds,
            dep_col,
            factor_infos,
            depth + 1,
            cases,
            &tot,
            include_missing,
        );
    }

    recurse(
        &mut table,
        ds,
        dep_col,
        factor_infos,
        0,
        cases,
        &[],
        include_missing,
    );
    out.push(table);
}
