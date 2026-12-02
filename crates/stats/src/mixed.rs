//! MIXED: Linear Mixed-Effects Models via exact profiled REML and ML using
//! per-subject sufficient statistics, Cholesky/Woodbury marginal likelihood
//! evaluation, multi-start Nelder-Mead + Brent variance-component optimization,
//! exact GLS fixed effects, Satterthwaite/residual df, Type III F-tests,
//! Information Criteria (-2LL, AIC, BIC), and Covariance Parameter estimates.

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, Error, OutputItem, Result, Session, Table, Token,
    TokenKind,
};

use crate::data::{
    case_usable, case_weight, count_cell, expand_var_list, has_word, include_user_missing,
    is_sysmiss, num_cell, num_column, numeric_label, parse_subcommands, string_label, var_display,
    words,
};
use crate::dist;
use crate::linalg::{invert_matrix, solve_linear};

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
enum FitMethod {
    Reml,
    Ml,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CovType {
    Vc,
    Un,
}

impl CovType {
    fn label(self) -> &'static str {
        match self {
            CovType::Vc => "Variance Components",
            CovType::Un => "Unstructured",
        }
    }
}

#[derive(Clone, Debug)]
struct FixedTerm {
    name: String,
    /// Indices into the full design matrix `X` belonging to this term.
    col_indices: Vec<usize>,
}

#[derive(Clone, Debug)]
struct RandomSpec {
    has_intercept: bool,
    slopes: Vec<usize>,
    subject_var: usize,
    cov_type: CovType,
}

/// Precomputed per-subject sufficient statistics for O(M * (q^3 + q * p^2)) likelihood evaluation.
struct GroupSuff {
    s_xx: Vec<Vec<f64>>,
    s_xy: Vec<f64>,
    s_yy: f64,
    s_zz: Vec<Vec<f64>>,
    s_zx: Vec<Vec<f64>>,
    s_zy: Vec<f64>,
}

struct ProfileEval {
    neg2ll: f64,
    sigma2: f64,
    beta: Vec<f64>,
    h_mat: Vec<Vec<f64>>,
    logdet_v: f64,
    logdet_h: f64,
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

fn key_label(ds: &Dataset, var: usize, key: &CatKey) -> String {
    match key {
        CatKey::Num(x) => numeric_label(ds, var, *x),
        CatKey::Str(s) => string_label(ds, var, s),
    }
}

fn parse_paren_word(tokens: &[Token], keyword: &str) -> Option<String> {
    for (i, tok) in tokens.iter().enumerate() {
        if tok.is_word(keyword) {
            for t in &tokens[i + 1..] {
                match &t.kind {
                    TokenKind::Punct('(') | TokenKind::Punct('=') => continue,
                    TokenKind::Word(w) => return Some(w.clone()),
                    _ => break,
                }
            }
        }
    }
    None
}

fn parse_paren_number(tokens: &[Token], keyword: &str) -> Option<f64> {
    for (i, tok) in tokens.iter().enumerate() {
        if tok.is_word(keyword) {
            for t in &tokens[i + 1..] {
                match t.kind {
                    TokenKind::Punct('(') | TokenKind::Punct('=') => continue,
                    TokenKind::Number(v) => return Some(v),
                    _ => break,
                }
            }
        }
    }
    None
}

fn parse_random(ds: &Dataset, tokens: &[Token]) -> Result<RandomSpec> {
    // Syntax: `INTERCEPT [slope1 ...] | SUBJECT(subj) [COVTYPE(VC|UN)]`
    let (lhs, rhs) = if let Some(bar) = tokens
        .iter()
        .position(|t| matches!(t.kind, TokenKind::Punct('|')))
    {
        (&tokens[..bar], &tokens[bar + 1..])
    } else if let Some(sp) = tokens.iter().position(|t| t.is_word("SUBJECT")) {
        (&tokens[..sp], &tokens[sp..])
    } else {
        (tokens, &[][..])
    };

    let mut has_intercept = has_word(lhs, "INTERCEPT");
    let mut slopes: Vec<usize> = Vec::new();
    for tok in lhs {
        if let TokenKind::Word(w) = &tok.kind {
            if w.eq_ignore_ascii_case("INTERCEPT") || w.eq_ignore_ascii_case("RANDOM") {
                continue;
            }
            if let Some(idx) = ds.dict.by_name(w)
                && !slopes.contains(&idx)
            {
                slopes.push(idx);
            }
        }
    }
    if !has_intercept && slopes.is_empty() {
        has_intercept = true;
    }

    for &sv in &slopes {
        if num_column(ds, sv).is_none() {
            return Err(Error::semantic(format!(
                "MIXED /RANDOM: random slope '{}' must be numeric",
                ds.dict.vars[sv].name
            )));
        }
    }

    let subj_name = parse_paren_word(rhs, "SUBJECT")
        .or_else(|| parse_paren_word(tokens, "SUBJECT"))
        .ok_or_else(|| Error::semantic("MIXED /RANDOM: SUBJECT(var) is required"))?;
    let subject_var = ds.dict.by_name(&subj_name).ok_or_else(|| {
        Error::semantic(format!(
            "MIXED /RANDOM: subject variable '{subj_name}' not found"
        ))
    })?;

    let cov_type = match parse_paren_word(rhs, "COVTYPE")
        .or_else(|| parse_paren_word(tokens, "COVTYPE"))
        .map(|s| s.to_ascii_uppercase())
        .as_deref()
    {
        Some("UN") | Some("UNSTRUCTURED") => CovType::Un,
        _ => CovType::Vc,
    };

    Ok(RandomSpec {
        has_intercept,
        slopes,
        subject_var,
        cov_type,
    })
}

/// Parse `/FIXED=terms [| NOINT ...]` into `(include_intercept, raw_terms)` where each
/// raw term is a list of variable indices (length 1 for main effect, >=2 for interaction `a*b`).
fn parse_fixed_terms(
    ds: &Dataset,
    tokens: &[Token],
    default_vars: &[usize],
) -> (bool, Vec<Vec<usize>>) {
    let (lhs, rhs) = if let Some(bar) = tokens
        .iter()
        .position(|t| matches!(t.kind, TokenKind::Punct('|')))
    {
        (&tokens[..bar], &tokens[bar + 1..])
    } else {
        (tokens, &[][..])
    };
    let noint = has_word(rhs, "NOINT") || has_word(lhs, "NOINT");
    let include_intercept = !noint;

    let mut slice = lhs;
    if slice
        .first()
        .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
    {
        slice = &slice[1..];
    }

    let mut terms: Vec<Vec<usize>> = Vec::new();
    let mut i = 0;
    while i < slice.len() {
        if let TokenKind::Word(w) = &slice[i].kind {
            if w.eq_ignore_ascii_case("INTERCEPT")
                || w.eq_ignore_ascii_case("NOINT")
                || w.eq_ignore_ascii_case("SSTYPE")
            {
                i += 1;
                continue;
            }
            if let Some(v0) = ds.dict.by_name(w) {
                let mut term = vec![v0];
                let mut j = i + 1;
                while j + 1 < slice.len()
                    && (matches!(slice[j].kind, TokenKind::Punct('*')) || slice[j].is_word("BY"))
                    && let TokenKind::Word(w2) = &slice[j + 1].kind
                    && let Some(v_next) = ds.dict.by_name(w2)
                {
                    if !term.contains(&v_next) {
                        term.push(v_next);
                    }
                    j += 2;
                }
                if !terms.contains(&term) {
                    terms.push(term);
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }

    if terms.is_empty() && slice.is_empty() {
        for &v in default_vars {
            terms.push(vec![v]);
        }
    }
    (include_intercept, terms)
}

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<Table>> {
    let subs = parse_subcommands(&command.tokens);

    // Body: `dep [BY fac1 ...] [WITH cov1 ...]`
    let body = &subs.body;
    let by_pos = body.iter().position(|t| t.is_word("BY"));
    let with_pos = body.iter().position(|t| t.is_word("WITH"));
    let dep_end = match (by_pos, with_pos) {
        (Some(b), Some(w)) => b.min(w),
        (Some(b), None) => b,
        (None, Some(w)) => w,
        (None, None) => body.len(),
    };
    let dep_vars = expand_var_list(ds, &body[..dep_end]);
    let dep_var = *dep_vars
        .first()
        .ok_or_else(|| Error::semantic("MIXED: missing dependent variable"))?;
    let dep_col = num_column(ds, dep_var).ok_or_else(|| {
        Error::semantic(format!(
            "MIXED: dependent variable '{}' must be numeric",
            ds.dict.vars[dep_var].name
        ))
    })?;

    let factors: Vec<usize> = match by_pos {
        Some(bp) => {
            let end = with_pos.filter(|&wp| wp > bp).unwrap_or(body.len());
            expand_var_list(ds, &body[bp + 1..end])
        }
        None => Vec::new(),
    };
    let covariates: Vec<usize> = match with_pos {
        Some(wp) => {
            let end = by_pos.filter(|&bp| bp > wp).unwrap_or(body.len());
            expand_var_list(ds, &body[wp + 1..end])
        }
        None => Vec::new(),
    };
    for &cv in &covariates {
        if num_column(ds, cv).is_none() {
            return Err(Error::semantic(format!(
                "MIXED: covariate '{}' must be numeric",
                ds.dict.vars[cv].name
            )));
        }
    }

    let mut default_fixed_vars = factors.clone();
    for &cv in &covariates {
        if !default_fixed_vars.contains(&cv) {
            default_fixed_vars.push(cv);
        }
    }

    let (include_intercept, raw_fixed_terms) = match subs.get("FIXED") {
        Some(toks) => parse_fixed_terms(ds, toks, &default_fixed_vars),
        None => (true, default_fixed_vars.iter().map(|&v| vec![v]).collect()),
    };

    let random_spec = match subs.get("RANDOM") {
        Some(toks) => Some(parse_random(ds, toks)?),
        None => None,
    };

    let method = match subs.get("METHOD").map(words) {
        Some(ws) if ws.iter().any(|w| w == "ML") => FitMethod::Ml,
        _ => FitMethod::Reml,
    };

    let ci_pct = subs
        .get("CRITERIA")
        .and_then(|t| parse_paren_number(t, "CIN").or_else(|| parse_paren_number(t, "CI")))
        .map(|v| if v > 0.0 && v < 1.0 { v * 100.0 } else { v })
        .filter(|&v| v > 0.0 && v < 100.0)
        .unwrap_or(95.0);
    let alpha = 1.0 - ci_pct / 100.0;

    // Collect all variables required to be non-missing (listwise).
    let mut needed_vars = vec![dep_var];
    for term in &raw_fixed_terms {
        for &v in term {
            if !needed_vars.contains(&v) {
                needed_vars.push(v);
            }
        }
    }
    if let Some(ref rs) = random_spec {
        if !needed_vars.contains(&rs.subject_var) {
            needed_vars.push(rs.subject_var);
        }
        for &sv in &rs.slopes {
            if !needed_vars.contains(&sv) {
                needed_vars.push(sv);
            }
        }
    }

    let mut valid_cases: Vec<usize> = Vec::new();
    for (c, &y_val) in dep_col.iter().enumerate().take(ds.n_cases()) {
        if case_weight(ds, c) <= 0.0 {
            continue;
        }
        if needed_vars
            .iter()
            .all(|&v| case_usable(ds, v, c, include_missing))
            && !is_sysmiss(y_val)
        {
            valid_cases.push(c);
        }
    }
    let n = valid_cases.len();
    if n < 2 {
        return Err(Error::semantic("MIXED: insufficient valid cases"));
    }

    // Collect distinct sorted levels for each factor.
    let mut factor_levels: Vec<(usize, Vec<CatKey>)> = Vec::new();
    for &fv in &factors {
        let mut keys: Vec<CatKey> = Vec::new();
        for &c in &valid_cases {
            if let Some(k) = case_key(ds, fv, c, include_missing)
                && !keys.contains(&k)
            {
                keys.push(k);
            }
        }
        keys.sort_by(|a, b| a.cmp_key(b));
        factor_levels.push((fv, keys));
    }

    let levels_for = |var: usize| -> Option<&[CatKey]> {
        factor_levels
            .iter()
            .find(|(v, _)| *v == var)
            .map(|(_, ks)| ks.as_slice())
    };

    // Build fixed-effects design matrix X (n x p), parameter names, and term column groups.
    let mut param_names: Vec<String> = Vec::new();
    let mut x_cols: Vec<Vec<f64>> = Vec::new();
    let mut fixed_terms: Vec<FixedTerm> = Vec::new();

    if include_intercept {
        let idx = x_cols.len();
        param_names.push("Intercept".into());
        x_cols.push(vec![1.0; n]);
        fixed_terms.push(FixedTerm {
            name: "Intercept".into(),
            col_indices: vec![idx],
        });
    }

    for term_vars in &raw_fixed_terms {
        let term_name = term_vars
            .iter()
            .map(|&v| var_display(ds, v))
            .collect::<Vec<_>>()
            .join(" * ");
        let start_col = x_cols.len();

        // Build per-variable basis columns:
        // - Factor with L levels -> L - 1 indicator columns (reference = last level, matching SPSS).
        // - Covariate -> 1 numeric column.
        let mut var_bases: Vec<Vec<(String, Vec<f64>)>> = Vec::new();
        for &v in term_vars {
            if let Some(levels) = levels_for(v) {
                let mut cols_v = Vec::new();
                // Use first L-1 levels (last level is reference = 0, matching SPSS MIXED).
                for lvl in levels.iter().take(levels.len().saturating_sub(1)) {
                    let lbl = format!("{}={}", var_display(ds, v), key_label(ds, v, lvl));
                    let col: Vec<f64> = valid_cases
                        .iter()
                        .map(|&c| {
                            if case_key(ds, v, c, include_missing).as_ref() == Some(lvl) {
                                1.0
                            } else {
                                0.0
                            }
                        })
                        .collect();
                    cols_v.push((lbl, col));
                }
                var_bases.push(cols_v);
            } else {
                let col_num = num_column(ds, v).ok_or_else(|| {
                    Error::semantic(format!(
                        "MIXED: fixed variable '{}' must be numeric or listed under BY",
                        ds.dict.vars[v].name
                    ))
                })?;
                let vals: Vec<f64> = valid_cases.iter().map(|&c| col_num[c]).collect();
                var_bases.push(vec![(var_display(ds, v), vals)]);
            }
        }

        // Cartesian product across variables in the term (handles main effects & interactions).
        let mut combos: Vec<(String, Vec<f64>)> = vec![(String::new(), vec![1.0; n])];
        for basis in var_bases {
            let mut next = Vec::new();
            for (lbl_a, col_a) in &combos {
                for (lbl_b, col_b) in &basis {
                    let lbl = if lbl_a.is_empty() {
                        lbl_b.clone()
                    } else {
                        format!("{lbl_a} * {lbl_b}")
                    };
                    let prod: Vec<f64> = col_a.iter().zip(col_b).map(|(a, b)| a * b).collect();
                    next.push((lbl, prod));
                }
            }
            combos = next;
        }

        for (lbl, col) in combos {
            param_names.push(lbl);
            x_cols.push(col);
        }
        let end_col = x_cols.len();
        if end_col > start_col {
            fixed_terms.push(FixedTerm {
                name: term_name,
                col_indices: (start_col..end_col).collect(),
            });
        }
    }

    let p = x_cols.len();
    if p == 0 || n <= p {
        return Err(Error::semantic(
            "MIXED: insufficient observations for fixed-effects design",
        ));
    }

    // Response vector y.
    let y: Vec<f64> = valid_cases.iter().map(|&c| dep_col[c]).collect();

    // Random effects design Z and subject grouping.
    let (groups, q, cov_type, re_names, n_subjects) = if let Some(ref rs) = random_spec {
        let mut z_cols: Vec<Vec<f64>> = Vec::new();
        let mut names_re: Vec<String> = Vec::new();
        if rs.has_intercept {
            z_cols.push(vec![1.0; n]);
            names_re.push("Intercept".into());
        }
        for &sv in &rs.slopes {
            let col = num_column(ds, sv).expect("verified numeric");
            z_cols.push(valid_cases.iter().map(|&c| col[c]).collect());
            names_re.push(var_display(ds, sv));
        }
        let q = z_cols.len();

        // Group row indices by subject key.
        let mut subj_keys: Vec<CatKey> = Vec::new();
        let mut subj_rows: Vec<Vec<usize>> = Vec::new();
        for (row_i, &c) in valid_cases.iter().enumerate() {
            let k = case_key(ds, rs.subject_var, c, include_missing).unwrap();
            if let Some(pos) = subj_keys.iter().position(|sk| sk == &k) {
                subj_rows[pos].push(row_i);
            } else {
                subj_keys.push(k);
                subj_rows.push(vec![row_i]);
            }
        }
        let m = subj_rows.len();
        let mut suffs = Vec::with_capacity(m);
        for rows in &subj_rows {
            suffs.push(compute_group_suff(rows, &x_cols, &z_cols, &y, p, q));
        }
        (suffs, q, rs.cov_type, names_re, m)
    } else {
        // Fixed-effects only (single pseudo-group, q = 0).
        let rows: Vec<usize> = (0..n).collect();
        let suff = compute_group_suff(&rows, &x_cols, &[], &y, p, 0);
        (vec![suff], 0, CovType::Vc, Vec::new(), 0)
    };

    // Fit variance components via exact profiled REML/ML.
    let (opt_theta, eval) = optimize_mixed(&groups, n, p, q, cov_type, method)?;
    let g_rel = theta_to_g(&opt_theta, q, cov_type);
    let g_abs: Vec<Vec<f64>> = (0..q)
        .map(|i| (0..q).map(|j| eval.sigma2 * g_rel[i][j]).collect())
        .collect();

    // Fixed effects covariance: Cov(beta) = sigma^2 * H^{-1}.
    let h_inv = invert_matrix(&eval.h_mat)
        .ok_or_else(|| Error::semantic("MIXED: fixed-effects information matrix is singular"))?;
    let cov_beta: Vec<Vec<f64>> = (0..p)
        .map(|i| (0..p).map(|j| eval.sigma2 * h_inv[i][j]).collect())
        .collect();

    // Variance component parameter vector psi = [sigma2, g_params...] and numerical Hessian SEs.
    let (cov_param_labels, psi_hat) = pack_cov_params(eval.sigma2, &g_abs, q, cov_type, &re_names);
    let n_cov_params = psi_hat.len();
    let cov_psi = estimate_cov_param_covariance(&groups, n, p, q, cov_type, method, &psi_hat);

    // Satterthwaite degrees of freedom for each fixed effect parameter (with clean fallback to N - p).
    let resid_df = (n - p) as f64;
    let fe_dfs: Vec<f64> = (0..p)
        .map(|j| {
            satterthwaite_df_param(
                &groups,
                n,
                p,
                q,
                cov_type,
                &psi_hat,
                cov_psi.as_deref(),
                j,
                cov_beta[j][j],
                resid_df,
            )
        })
        .collect();

    // Information Criteria (SPSS MIXED conventions).
    let neg2ll = eval.neg2ll;
    let k_ic = match method {
        FitMethod::Reml => n_cov_params as f64,
        FitMethod::Ml => (p + n_cov_params) as f64,
    };
    let n_bic = match method {
        FitMethod::Reml => (n - p) as f64,
        FitMethod::Ml => n as f64,
    };
    let aic = neg2ll + 2.0 * k_ic;
    let bic = neg2ll + k_ic * n_bic.max(1.0).ln();

    let mut tables = Vec::new();

    // 1. Model Dimension
    let mut dim = Table::new(
        "Model Dimension",
        vec![
            "".into(),
            "Number of Levels".into(),
            "Covariance Structure".into(),
            "Number of Parameters".into(),
            "Subject Variables".into(),
        ],
    );
    dim.push_row(vec![
        Cell::Text("Fixed Effects".into()),
        count_cell(p as f64),
        Cell::Empty,
        count_cell(p as f64),
        Cell::Empty,
    ]);
    if let Some(ref rs) = random_spec {
        let re_param_count = n_cov_params - 1;
        dim.push_row(vec![
            Cell::Text("Random Effects".into()),
            count_cell(q as f64),
            Cell::Text(cov_type.label().into()),
            count_cell(re_param_count as f64),
            Cell::Text(var_display(ds, rs.subject_var)),
        ]);
    }
    dim.push_row(vec![
        Cell::Text("Residual".into()),
        Cell::Empty,
        Cell::Empty,
        count_cell(1.0),
        Cell::Empty,
    ]);
    dim.push_row(vec![
        Cell::Text("Total".into()),
        count_cell((p + q) as f64),
        Cell::Empty,
        count_cell((p + n_cov_params) as f64),
        if n_subjects > 0 {
            Cell::Text(format!("{n_subjects} subjects"))
        } else {
            Cell::Empty
        },
    ]);
    tables.push(dim);

    // 2. Information Criteria
    let ll_label = match method {
        FitMethod::Reml => "-2 Restricted Log Likelihood",
        FitMethod::Ml => "-2 Log Likelihood",
    };
    let mut ic = Table::new("Information Criteria", vec!["".into(), "Value".into()]);
    ic.push_row(vec![Cell::Text(ll_label.into()), num_cell(neg2ll, 3)]);
    ic.push_row(vec![
        Cell::Text("Akaike's Information Criterion (AIC)".into()),
        num_cell(aic, 3),
    ]);
    ic.push_row(vec![
        Cell::Text("Schwarz's Bayesian Criterion (BIC)".into()),
        num_cell(bic, 3),
    ]);
    tables.push(ic);

    // 3. Type III Tests of Fixed Effects
    let mut type3 = Table::new(
        "Type III Tests of Fixed Effects",
        vec![
            "Source".into(),
            "Numerator df".into(),
            "Denominator df".into(),
            "F".into(),
            "Sig.".into(),
        ],
    );
    for term in &fixed_terms {
        let r = term.col_indices.len();
        let b_sub: Vec<f64> = term.col_indices.iter().map(|&idx| eval.beta[idx]).collect();
        let c_sub: Vec<Vec<f64>> = term
            .col_indices
            .iter()
            .map(|&i| term.col_indices.iter().map(|&j| cov_beta[i][j]).collect())
            .collect();
        let f_stat = solve_linear(&c_sub, &b_sub)
            .map(|sol| {
                (b_sub.iter().zip(&sol).map(|(a, b)| a * b).sum::<f64>() / r as f64).max(0.0)
            })
            .unwrap_or(f64::NAN);
        let denom_df = term.col_indices.iter().map(|&idx| fe_dfs[idx]).sum::<f64>() / (r as f64);
        let sig = if f_stat.is_finite() {
            dist::f_sf(f_stat, r as f64, denom_df)
        } else {
            f64::NAN
        };
        type3.push_row(vec![
            Cell::Text(term.name.clone()),
            count_cell(r as f64),
            num_cell(denom_df, 3),
            num_cell(f_stat, 3),
            num_cell(sig, 3),
        ]);
    }
    tables.push(type3);

    // 4. Estimates of Fixed Effects
    let ci_lbl = if (ci_pct - ci_pct.round()).abs() < 1e-6 {
        format!("{}% Confidence Interval", ci_pct.round() as u32)
    } else {
        format!("{ci_pct:.1}% Confidence Interval")
    };
    let mut fe_t = Table::new(
        "Estimates of Fixed Effects",
        vec![
            "Parameter".into(),
            "Estimate".into(),
            "Std. Error".into(),
            "df".into(),
            "t".into(),
            "Sig.".into(),
            format!("{ci_lbl} Lower Bound"),
            format!("{ci_lbl} Upper Bound"),
        ],
    );
    for j in 0..p {
        let est = eval.beta[j];
        let se = cov_beta[j][j].max(0.0).sqrt();
        let df = fe_dfs[j];
        let t_val = if se > 0.0 { est / se } else { f64::NAN };
        let sig = if t_val.is_finite() {
            dist::t_two_tail(t_val, df)
        } else {
            f64::NAN
        };
        let t_crit = dist::t_quantile_two_tail(alpha, df);
        let lo = est - t_crit * se;
        let hi = est + t_crit * se;
        fe_t.push_row(vec![
            Cell::Text(param_names[j].clone()),
            num_cell(est, 4),
            num_cell(se, 4),
            num_cell(df, 3),
            num_cell(t_val, 3),
            num_cell(sig, 3),
            num_cell(lo, 4),
            num_cell(hi, 4),
        ]);
    }
    tables.push(fe_t);

    // 5. Estimates of Covariance Parameters
    let z_crit = dist::norm_quantile_two_tail(alpha);
    let mut cp_t = Table::new(
        "Estimates of Covariance Parameters",
        vec![
            "Parameter".into(),
            "Estimate".into(),
            "Std. Error".into(),
            "Wald Z".into(),
            "Sig.".into(),
            format!("{ci_lbl} Lower Bound"),
            format!("{ci_lbl} Upper Bound"),
        ],
    );
    for (idx, (lbl, &est)) in cov_param_labels.iter().zip(&psi_hat).enumerate() {
        let se = cov_psi
            .as_ref()
            .and_then(|c| c.get(idx).and_then(|r| r.get(idx)).copied())
            .filter(|&v| v.is_finite() && v >= 0.0)
            .map(f64::sqrt)
            .unwrap_or(f64::NAN);
        let wald_z = if se.is_finite() && se > 0.0 {
            est / se
        } else {
            f64::NAN
        };
        let sig = if wald_z.is_finite() {
            dist::norm_two_tail(wald_z)
        } else {
            f64::NAN
        };
        let lo = if se.is_finite() {
            est - z_crit * se
        } else {
            f64::NAN
        };
        let hi = if se.is_finite() {
            est + z_crit * se
        } else {
            f64::NAN
        };
        cp_t.push_row(vec![
            Cell::Text(lbl.clone()),
            num_cell(est, 4),
            num_cell(se, 4),
            num_cell(wald_z, 3),
            num_cell(sig, 3),
            num_cell(lo, 4),
            num_cell(hi, 4),
        ]);
    }
    tables.push(cp_t);

    Ok(tables)
}

fn compute_group_suff(
    rows: &[usize],
    x_cols: &[Vec<f64>],
    z_cols: &[Vec<f64>],
    y: &[f64],
    p: usize,
    q: usize,
) -> GroupSuff {
    let mut s_xx = vec![vec![0.0; p]; p];
    let mut s_xy = vec![0.0; p];
    let mut s_yy = 0.0;
    let mut s_zz = vec![vec![0.0; q]; q];
    let mut s_zx = vec![vec![0.0; p]; q];
    let mut s_zy = vec![0.0; q];

    for &r in rows {
        let yr = y[r];
        s_yy += yr * yr;
        for a in 0..p {
            let xa = x_cols[a][r];
            s_xy[a] += xa * yr;
            for b in a..p {
                s_xx[a][b] += xa * x_cols[b][r];
            }
        }
        for a in 0..q {
            let za = z_cols[a][r];
            s_zy[a] += za * yr;
            for b in a..q {
                s_zz[a][b] += za * z_cols[b][r];
            }
            for b in 0..p {
                s_zx[a][b] += za * x_cols[b][r];
            }
        }
    }
    for a in 0..p {
        for b in (a + 1)..p {
            s_xx[b][a] = s_xx[a][b];
        }
    }
    for a in 0..q {
        for b in (a + 1)..q {
            s_zz[b][a] = s_zz[a][b];
        }
    }
    GroupSuff {
        s_xx,
        s_xy,
        s_yy,
        s_zz,
        s_zx,
        s_zy,
    }
}

/// Lower-triangular Cholesky decomposition `A = L L^T` for small symmetric PD matrices.
fn cholesky(a: &[Vec<f64>]) -> Option<Vec<Vec<f64>>> {
    let n = a.len();
    let mut l = vec![vec![0.0; n]; n];
    for i in 0..n {
        for j in 0..=i {
            let mut sum = a[i][j];
            for k in 0..j {
                sum -= l[i][k] * l[j][k];
            }
            if i == j {
                if sum <= 1e-15 || !sum.is_finite() {
                    return None;
                }
                l[i][i] = sum.sqrt();
            } else {
                l[i][j] = sum / l[j][j];
            }
        }
    }
    Some(l)
}

/// Solve `L x = b` for lower-triangular `L`.
fn solve_lower(l: &[Vec<f64>], b: &[f64]) -> Vec<f64> {
    let n = l.len();
    let mut x = vec![0.0; n];
    for i in 0..n {
        let mut s = b[i];
        for j in 0..i {
            s -= l[i][j] * x[j];
        }
        x[i] = s / l[i][i];
    }
    x
}

/// Solve `L^T x = b` for lower-triangular `L`.
fn solve_upper_t(l: &[Vec<f64>], b: &[f64]) -> Vec<f64> {
    let n = l.len();
    let mut x = vec![0.0; n];
    for i in (0..n).rev() {
        let mut s = b[i];
        for j in (i + 1)..n {
            s -= l[j][i] * x[j];
        }
        x[i] = s / l[i][i];
    }
    x
}

/// Convert unconstrained Cholesky parameter vector `theta` into lower-triangular factor `L` (q x q).
fn theta_to_l(theta: &[f64], q: usize, cov_type: CovType) -> Vec<Vec<f64>> {
    let mut l = vec![vec![0.0; q]; q];
    match cov_type {
        CovType::Vc => {
            for i in 0..q {
                l[i][i] = theta[i];
            }
        }
        CovType::Un => {
            let mut idx = 0;
            for (i, row) in l.iter_mut().enumerate().take(q) {
                for cell in row.iter_mut().take(i + 1) {
                    *cell = theta[idx];
                    idx += 1;
                }
            }
        }
    }
    l
}

/// Convert `theta` to relative covariance matrix `G_tilde = L L^T`.
fn theta_to_g(theta: &[f64], q: usize, cov_type: CovType) -> Vec<Vec<f64>> {
    let l = theta_to_l(theta, q, cov_type);
    let mut g = vec![vec![0.0; q]; q];
    for i in 0..q {
        for j in 0..=i {
            let mut s = 0.0;
            for k in 0..=j {
                s += l[i][k] * l[j][k];
            }
            g[i][j] = s;
            g[j][i] = s;
        }
    }
    g
}

/// Exact profiled REML/ML evaluation via Woodbury on `V_tilde_g = I + (Z_g L)(Z_g L)^T`.
fn eval_profile(
    groups: &[GroupSuff],
    n: usize,
    p: usize,
    q: usize,
    l_re: &[Vec<f64>],
    method: FitMethod,
) -> Option<ProfileEval> {
    let mut h_mat = vec![vec![0.0; p]; p];
    let mut r_vec = vec![0.0; p];
    let mut q_y = 0.0;
    let mut logdet_v = 0.0;

    for grp in groups {
        for a in 0..p {
            r_vec[a] += grp.s_xy[a];
            for b in 0..p {
                h_mat[a][b] += grp.s_xx[a][b];
            }
        }
        q_y += grp.s_yy;

        if q > 0 {
            // Compute M_g = I_q + L^T S_zz L (symmetric PD, eigenvalues >= 1).
            let mut tmp_zz_l = vec![vec![0.0; q]; q];
            for a in 0..q {
                for b in 0..q {
                    let mut s = 0.0;
                    for k in 0..q {
                        s += grp.s_zz[a][k] * l_re[k][b];
                    }
                    tmp_zz_l[a][b] = s;
                }
            }
            let mut m_g = vec![vec![0.0; q]; q];
            for a in 0..q {
                for b in 0..=a {
                    let mut s = if a == b { 1.0 } else { 0.0 };
                    for k in 0..q {
                        s += l_re[k][a] * tmp_zz_l[k][b];
                    }
                    m_g[a][b] = s;
                    m_g[b][a] = s;
                }
            }

            let c_g = cholesky(&m_g)?;
            for (i, row) in c_g.iter().enumerate().take(q) {
                logdet_v += 2.0 * row[i].ln();
            }

            // Compute L^T S_zx (q x p) and L^T S_zy (q).
            let mut lt_zx = vec![vec![0.0; p]; q];
            for a in 0..q {
                for b in 0..p {
                    let mut s = 0.0;
                    for k in 0..q {
                        s += l_re[k][a] * grp.s_zx[k][b];
                    }
                    lt_zx[a][b] = s;
                }
            }
            let mut lt_zy = vec![0.0; q];
            for a in 0..q {
                let mut s = 0.0;
                for k in 0..q {
                    s += l_re[k][a] * grp.s_zy[k];
                }
                lt_zy[a] = s;
            }

            // Solve C_g B_x = L^T S_zx (column by column) and C_g b_y = L^T S_zy.
            let b_y = solve_lower(&c_g, &lt_zy);
            let mut b_x = vec![vec![0.0; p]; q];
            let mut col_rhs = vec![0.0; q];
            for col in 0..p {
                for row in 0..q {
                    col_rhs[row] = lt_zx[row][col];
                }
                let sol = solve_lower(&c_g, &col_rhs);
                for row in 0..q {
                    b_x[row][col] = sol[row];
                }
            }

            // Subtract B_x^T B_x, B_x^T b_y, b_y^T b_y.
            for k in 0..q {
                q_y -= b_y[k] * b_y[k];
                for a in 0..p {
                    r_vec[a] -= b_x[k][a] * b_y[k];
                    for b in a..p {
                        h_mat[a][b] -= b_x[k][a] * b_x[k][b];
                    }
                }
            }
        }
    }

    for a in 0..p {
        for b in (a + 1)..p {
            h_mat[b][a] = h_mat[a][b];
        }
    }

    let c_h = cholesky(&h_mat)?;
    let logdet_h: f64 = (0..p).map(|i| 2.0 * c_h[i][i].ln()).sum();
    let z_r = solve_lower(&c_h, &r_vec);
    let beta = solve_upper_t(&c_h, &z_r);
    let q_resid = (q_y - z_r.iter().map(|v| v * v).sum::<f64>()).max(1e-15);

    let df_denom = match method {
        FitMethod::Reml => (n - p) as f64,
        FitMethod::Ml => n as f64,
    };
    let sigma2 = q_resid / df_denom;
    if !sigma2.is_finite() || sigma2 <= 0.0 {
        return None;
    }

    let two_pi = 2.0 * std::f64::consts::PI;
    let neg2ll = match method {
        FitMethod::Reml => logdet_v + logdet_h + df_denom * (1.0 + two_pi.ln() + sigma2.ln()),
        FitMethod::Ml => logdet_v + df_denom * (1.0 + two_pi.ln() + sigma2.ln()),
    };

    Some(ProfileEval {
        neg2ll,
        sigma2,
        beta,
        h_mat,
        logdet_v,
        logdet_h,
    })
}

/// Optimize profiled REML/ML over `theta` (exact Brent for 1D, multi-start Nelder-Mead for >=2D).
fn optimize_mixed(
    groups: &[GroupSuff],
    n: usize,
    p: usize,
    q: usize,
    cov_type: CovType,
    method: FitMethod,
) -> Result<(Vec<f64>, ProfileEval)> {
    let dim = match cov_type {
        CovType::Vc => q,
        CovType::Un => q * (q + 1) / 2,
    };
    if dim == 0 {
        let eval = eval_profile(groups, n, p, 0, &[], method)
            .ok_or_else(|| Error::semantic("MIXED: singular fixed-effects model"))?;
        return Ok((Vec::new(), eval));
    }

    let obj = |theta: &[f64]| -> f64 {
        let l = theta_to_l(theta, q, cov_type);
        match eval_profile(groups, n, p, q, &l, method) {
            Some(ev) if ev.neg2ll.is_finite() => ev.neg2ll,
            _ => 1e300,
        }
    };

    let best_theta = if dim == 1 {
        // 1D exact grid scan + Brent minimization on tau >= 0 (symmetric around 0).
        let grid = [
            0.0, 1e-4, 1e-3, 5e-3, 0.01, 0.03, 0.07, 0.15, 0.3, 0.5, 0.8, 1.2, 1.8, 2.5, 4.0, 6.0,
            10.0, 20.0, 50.0, 150.0,
        ];
        let mut best_i = 0usize;
        let mut best_f = obj(&[grid[0]]);
        for (i, &g) in grid.iter().enumerate().skip(1) {
            let f = obj(&[g]);
            if f < best_f {
                best_f = f;
                best_i = i;
            }
        }
        let a = if best_i == 0 { 0.0 } else { grid[best_i - 1] };
        let b = if best_i + 1 < grid.len() {
            grid[best_i + 1]
        } else {
            grid[best_i] * 3.0
        };
        let tau = brent_min(|x| obj(&[x]), a, b, 1e-12, 200);
        // Also compare strictly at boundary 0.0.
        if obj(&[0.0]) <= obj(&[tau]) {
            vec![0.0]
        } else {
            vec![tau.abs()]
        }
    } else {
        // Multi-start Nelder-Mead with restart polishing.
        let mut starts: Vec<Vec<f64>> = vec![
            initial_theta(q, cov_type, 0.5, 0.0),
            initial_theta(q, cov_type, 1.0, 0.0),
            initial_theta(q, cov_type, 0.1, 0.0),
            initial_theta(q, cov_type, 2.5, 0.0),
        ];
        if cov_type == CovType::Un {
            starts.push(initial_theta(q, cov_type, 0.8, 0.3));
            starts.push(initial_theta(q, cov_type, 0.8, -0.3));
        }

        let mut best_x = starts[0].clone();
        let mut best_val = obj(&best_x);
        for s in starts {
            let (cand_x, cand_val) = nelder_mead(&obj, &s, 0.35, 1e-11, 2500);
            // Restart from optimum with smaller simplex to tighten convergence.
            let (pol_x, pol_val) = nelder_mead(&obj, &cand_x, 0.03, 1e-13, 1500);
            let (fx, fv) = if pol_val < cand_val {
                (pol_x, pol_val)
            } else {
                (cand_x, cand_val)
            };
            if fv < best_val {
                best_val = fv;
                best_x = fx;
            }
        }
        // Canonicalize signs of diagonal entries of L to be non-negative (does not change L L^T).
        canonicalize_theta(&mut best_x, q, cov_type);
        best_x
    };

    let l_best = theta_to_l(&best_theta, q, cov_type);
    let eval = eval_profile(groups, n, p, q, &l_best, method)
        .ok_or_else(|| Error::semantic("MIXED: optimization failed to converge"))?;
    Ok((best_theta, eval))
}

fn initial_theta(q: usize, cov_type: CovType, diag: f64, off: f64) -> Vec<f64> {
    match cov_type {
        CovType::Vc => vec![diag; q],
        CovType::Un => {
            let mut v = Vec::with_capacity(q * (q + 1) / 2);
            for i in 0..q {
                for j in 0..=i {
                    v.push(if i == j { diag } else { off });
                }
            }
            v
        }
    }
}

fn canonicalize_theta(theta: &mut [f64], q: usize, cov_type: CovType) {
    match cov_type {
        CovType::Vc => {
            for t in theta.iter_mut() {
                *t = t.abs();
            }
        }
        CovType::Un => {
            // Flip column signs so L[j][j] >= 0 (multiplying column j of L by -1 leaves L L^T identical).
            let mut l = theta_to_l(theta, q, cov_type);
            for j in 0..q {
                if l[j][j] < 0.0 {
                    for row in l.iter_mut().skip(j) {
                        row[j] = -row[j];
                    }
                }
            }
            let mut idx = 0;
            for (i, row) in l.iter().enumerate().take(q) {
                for &val in row.iter().take(i + 1) {
                    theta[idx] = val;
                    idx += 1;
                }
            }
        }
    }
}

/// Brent's 1D minimization on `[ax, bx]`.
fn brent_min<F: Fn(f64) -> f64>(f: F, ax: f64, bx: f64, tol: f64, max_iter: usize) -> f64 {
    const CGOLD: f64 = 0.3819660112501051;
    let mut a = ax.min(bx);
    let mut b = ax.max(bx);
    let mut x = a + CGOLD * (b - a);
    let mut w = x;
    let mut v = x;
    let mut fx = f(x);
    let mut fw = fx;
    let mut fv = fx;
    let mut d = 0.0_f64;
    let mut e = 0.0_f64;

    for _ in 0..max_iter {
        let xm = 0.5 * (a + b);
        let tol1 = tol * x.abs() + 1e-13;
        let tol2 = 2.0 * tol1;
        if (x - xm).abs() <= tol2 - 0.5 * (b - a) {
            return x;
        }
        let mut use_golden = true;
        if e.abs() > tol1 {
            let r = (x - w) * (fx - fv);
            let q = (x - v) * (fx - fw);
            let mut p = (x - v) * q - (x - w) * r;
            let mut q = 2.0 * (q - r);
            if q > 0.0 {
                p = -p;
            }
            q = q.abs();
            let etemp = e;
            e = d;
            if p.abs() < (0.5 * q * etemp).abs() && p > q * (a - x) && p < q * (b - x) {
                d = p / q;
                let u = x + d;
                if u - a < tol2 || b - u < tol2 {
                    d = if xm >= x { tol1 } else { -tol1 };
                }
                use_golden = false;
            }
        }
        if use_golden {
            e = if x >= xm { a - x } else { b - x };
            d = CGOLD * e;
        }
        let u = if d.abs() >= tol1 {
            x + d
        } else {
            x + if d >= 0.0 { tol1 } else { -tol1 }
        };
        let fu = f(u);
        if fu <= fx {
            if u >= x {
                a = x;
            } else {
                b = x;
            }
            v = w;
            fv = fw;
            w = x;
            fw = fx;
            x = u;
            fx = fu;
        } else {
            if u < x {
                a = u;
            } else {
                b = u;
            }
            if fu <= fw || w == x {
                v = w;
                fv = fw;
                w = u;
                fw = fu;
            } else if fu <= fv || v == x || v == w {
                v = u;
                fv = fu;
            }
        }
    }
    x
}

/// Nelder-Mead simplex minimizer for low-dimensional unconstrained optimization.
fn nelder_mead<F: Fn(&[f64]) -> f64>(
    f: &F,
    x0: &[f64],
    step: f64,
    tol: f64,
    max_iter: usize,
) -> (Vec<f64>, f64) {
    let n = x0.len();
    let mut simplex: Vec<(Vec<f64>, f64)> = Vec::with_capacity(n + 1);
    simplex.push((x0.to_vec(), f(x0)));
    for i in 0..n {
        let mut pt = x0.to_vec();
        let delta = if pt[i].abs() > 1e-4 {
            pt[i].abs() * step
        } else {
            step
        };
        pt[i] += delta;
        let val = f(&pt);
        simplex.push((pt, val));
    }

    for _ in 0..max_iter {
        simplex.sort_by(|a, b| a.1.total_cmp(&b.1));
        let f_best = simplex[0].1;
        let f_worst = simplex[n].1;
        let mut max_coord = 0.0_f64;
        for pt in simplex.iter().skip(1) {
            for j in 0..n {
                max_coord = max_coord.max((pt.0[j] - simplex[0].0[j]).abs());
            }
        }
        if (f_worst - f_best).abs() < tol && max_coord < tol.sqrt() {
            break;
        }

        // Centroid of best n points.
        let mut centroid = vec![0.0; n];
        for pt in simplex.iter().take(n) {
            for j in 0..n {
                centroid[j] += pt.0[j];
            }
        }
        for c in &mut centroid {
            *c /= n as f64;
        }

        // Reflection
        let xr: Vec<f64> = (0..n)
            .map(|j| centroid[j] + (centroid[j] - simplex[n].0[j]))
            .collect();
        let fr = f(&xr);
        if fr < simplex[0].1 {
            // Expansion
            let xe: Vec<f64> = (0..n)
                .map(|j| centroid[j] + 2.0 * (xr[j] - centroid[j]))
                .collect();
            let fe = f(&xe);
            if fe < fr {
                simplex[n] = (xe, fe);
            } else {
                simplex[n] = (xr, fr);
            }
        } else if fr < simplex[n - 1].1 {
            simplex[n] = (xr, fr);
        } else {
            // Contraction
            let (xc, fc) = if fr < simplex[n].1 {
                let xc: Vec<f64> = (0..n)
                    .map(|j| centroid[j] + 0.5 * (xr[j] - centroid[j]))
                    .collect();
                let fc = f(&xc);
                (xc, fc)
            } else {
                let xc: Vec<f64> = (0..n)
                    .map(|j| centroid[j] + 0.5 * (simplex[n].0[j] - centroid[j]))
                    .collect();
                let fc = f(&xc);
                (xc, fc)
            };
            if fc < fr.min(simplex[n].1) {
                simplex[n] = (xc, fc);
            } else {
                // Shrink toward best point.
                let best = simplex[0].0.clone();
                for item in simplex.iter_mut().skip(1) {
                    for j in 0..n {
                        item.0[j] = best[j] + 0.5 * (item.0[j] - best[j]);
                    }
                    item.1 = f(&item.0);
                }
            }
        }
    }
    simplex.sort_by(|a, b| a.1.total_cmp(&b.1));
    simplex.into_iter().next().unwrap()
}

fn pack_cov_params(
    sigma2: f64,
    g_abs: &[Vec<f64>],
    q: usize,
    cov_type: CovType,
    re_names: &[String],
) -> (Vec<String>, Vec<f64>) {
    let mut labels = vec!["Residual".to_string()];
    let mut vals = vec![sigma2];
    if q == 0 {
        return (labels, vals);
    }
    match cov_type {
        CovType::Vc => {
            for i in 0..q {
                labels.push(re_names[i].clone());
                vals.push(g_abs[i][i]);
            }
        }
        CovType::Un => {
            if q == 1 {
                labels.push(re_names[0].clone());
                vals.push(g_abs[0][0]);
            } else {
                for (i, row) in g_abs.iter().enumerate().take(q) {
                    for (j, &val) in row.iter().enumerate().take(i + 1) {
                        labels.push(format!("UN ({},{})", i + 1, j + 1));
                        vals.push(val);
                    }
                }
            }
        }
    }
    (labels, vals)
}

/// Evaluate unprofiled `-2 * ll(sigma2, G)` and `Cov(beta)(sigma2, G)` directly from `psi`.
fn eval_unprofiled(
    groups: &[GroupSuff],
    n: usize,
    p: usize,
    q: usize,
    cov_type: CovType,
    method: FitMethod,
    psi: &[f64],
) -> Option<(f64, Vec<Vec<f64>>)> {
    let sigma2 = psi[0];
    if !sigma2.is_finite() || sigma2 <= 1e-12 {
        return None;
    }
    let mut g_rel = vec![vec![0.0; q]; q];
    if q > 0 {
        match cov_type {
            CovType::Vc => {
                for i in 0..q {
                    let v = psi[1 + i] / sigma2;
                    if v < -1e-12 {
                        return None;
                    }
                    g_rel[i][i] = v.max(0.0);
                }
            }
            CovType::Un => {
                let mut idx = 1;
                for i in 0..q {
                    for j in 0..=i {
                        let v = psi[idx] / sigma2;
                        g_rel[i][j] = v;
                        g_rel[j][i] = v;
                        idx += 1;
                    }
                }
            }
        }
    }

    // Factor G_rel = L L^T via Cholesky (allowing tiny zero diagonal entries via small jitter).
    let l_re = if q == 0 {
        Vec::new()
    } else {
        let mut g_jit = g_rel.clone();
        for (i, row) in g_jit.iter_mut().enumerate().take(q) {
            if row[i] < 1e-14 {
                row[i] = 1e-14;
            }
        }
        cholesky(&g_jit)?
    };

    let ev = eval_profile(groups, n, p, q, &l_re, method)?;
    let df_denom = match method {
        FitMethod::Reml => (n - p) as f64,
        FitMethod::Ml => n as f64,
    };
    let q_resid = ev.sigma2 * df_denom;
    let two_pi = 2.0 * std::f64::consts::PI;
    let neg2ll = match method {
        FitMethod::Reml => {
            ev.logdet_v + ev.logdet_h + df_denom * (two_pi.ln() + sigma2.ln()) + q_resid / sigma2
        }
        FitMethod::Ml => ev.logdet_v + df_denom * (two_pi.ln() + sigma2.ln()) + q_resid / sigma2,
    };
    let h_inv = invert_matrix(&ev.h_mat)?;
    let cov_beta: Vec<Vec<f64>> = (0..p)
        .map(|i| (0..p).map(|j| sigma2 * h_inv[i][j]).collect())
        .collect();
    Some((neg2ll, cov_beta))
}

/// Observed inverse-Hessian asymptotic covariance of variance components `psi`.
fn estimate_cov_param_covariance(
    groups: &[GroupSuff],
    n: usize,
    p: usize,
    q: usize,
    cov_type: CovType,
    method: FitMethod,
    psi: &[f64],
) -> Option<Vec<Vec<f64>>> {
    let k = psi.len();
    let f = |v: &[f64]| -> Option<f64> {
        eval_unprofiled(groups, n, p, q, cov_type, method, v).map(|(n2ll, _)| 0.5 * n2ll)
    };
    let f0 = f(psi)?;
    let steps: Vec<f64> = psi.iter().map(|&x| (x.abs() * 1e-4).max(1e-5)).collect();
    let mut hess = vec![vec![0.0; k]; k];

    for i in 0..k {
        let mut p_plus = psi.to_vec();
        let mut p_minus = psi.to_vec();
        p_plus[i] += steps[i];
        p_minus[i] -= steps[i];
        let (Some(fp), Some(fm)) = (f(&p_plus), f(&p_minus)) else {
            return None;
        };
        hess[i][i] = (fp - 2.0 * f0 + fm) / (steps[i] * steps[i]);

        for j in (i + 1)..k {
            let mut pp = psi.to_vec();
            let mut pm = psi.to_vec();
            let mut mp = psi.to_vec();
            let mut mm = psi.to_vec();
            pp[i] += steps[i];
            pp[j] += steps[j];
            pm[i] += steps[i];
            pm[j] -= steps[j];
            mp[i] -= steps[i];
            mp[j] += steps[j];
            mm[i] -= steps[i];
            mm[j] -= steps[j];
            let (Some(fpp), Some(fpm), Some(fmp), Some(fmm)) = (f(&pp), f(&pm), f(&mp), f(&mm))
            else {
                return None;
            };
            let hij = (fpp - fpm - fmp + fmm) / (4.0 * steps[i] * steps[j]);
            hess[i][j] = hij;
            hess[j][i] = hij;
        }
    }

    let inv = invert_matrix(&hess)?;
    // Verify diagonal entries are positive (valid interior optimum).
    if inv
        .iter()
        .enumerate()
        .any(|(i, r)| !r[i].is_finite() || r[i] < 0.0)
    {
        return None;
    }
    Some(inv)
}

#[allow(clippy::too_many_arguments)]
fn satterthwaite_df_param(
    groups: &[GroupSuff],
    n: usize,
    p: usize,
    q: usize,
    cov_type: CovType,
    psi: &[f64],
    cov_psi: Option<&[Vec<f64>]>,
    param_idx: usize,
    var_beta_j: f64,
    resid_df: f64,
) -> f64 {
    let Some(cov_p) = cov_psi else {
        return resid_df;
    };
    if !var_beta_j.is_finite() || var_beta_j <= 0.0 {
        return resid_df;
    }
    let k = psi.len();
    let mut grad = vec![0.0; k];
    for i in 0..k {
        let h = (psi[i].abs() * 1e-4).max(1e-5);
        let mut p_plus = psi.to_vec();
        let mut p_minus = psi.to_vec();
        p_plus[i] += h;
        p_minus[i] -= h;
        let (Some((_, cp)), Some((_, cm))) = (
            eval_unprofiled(groups, n, p, q, cov_type, FitMethod::Reml, &p_plus),
            eval_unprofiled(groups, n, p, q, cov_type, FitMethod::Reml, &p_minus),
        ) else {
            return resid_df;
        };
        grad[i] = (cp[param_idx][param_idx] - cm[param_idx][param_idx]) / (2.0 * h);
    }
    let mut denom = 0.0;
    for i in 0..k {
        for j in 0..k {
            denom += grad[i] * cov_p[i][j] * grad[j];
        }
    }
    if !denom.is_finite() || denom <= 1e-15 {
        return resid_df;
    }
    let df = (2.0 * var_beta_j * var_beta_j) / denom;
    if df.is_finite() && df >= 1.0 {
        df.min(resid_df)
    } else {
        resid_df
    }
}
