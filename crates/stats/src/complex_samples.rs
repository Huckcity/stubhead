//! CSDESCRIPTIVES: Complex Samples Descriptives with stratified-clustered
//! Taylor-series linearization variance estimation, exact design df
//! (`n_clusters - n_strata`), t-based confidence intervals, Design Effect
//! (DEFF), Population Size, and domain/subpopulation estimation.

use std::collections::BTreeMap;

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, Error, OutputItem, Result, Session, Table, Token,
    TokenKind,
};

use crate::data::{
    case_usable, case_weight, count_cell, expand_var_list, include_user_missing, is_sysmiss,
    num_cell, num_column, numeric_label, parse_subcommands, string_label, var_display, words,
};
use crate::dist;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Num(u64), // Canonicalized f64 bits for deterministic ordering
    Str(String),
}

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

    fn to_map_key(&self) -> Key {
        match self {
            CatKey::Num(x) => {
                let v = if *x == 0.0 { 0.0 } else { *x };
                Key::Num(v.to_bits())
            }
            CatKey::Str(s) => Key::Str(s.clone()),
        }
    }
}

struct DesignCase {
    case_idx: usize,
    stratum: Key,
    cluster: Key,
    weight: f64,
    subpop: Option<CatKey>,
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

fn first_var(ds: &Dataset, tokens: &[Token]) -> Option<usize> {
    for tok in tokens {
        if let TokenKind::Word(w) = &tok.kind
            && let Some(idx) = ds.dict.by_name(w)
        {
            return Some(idx);
        }
    }
    None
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

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<Table>> {
    let subs = parse_subcommands(&command.tokens);

    let strata_var = subs.get("STRATA").and_then(|t| first_var(ds, t));
    let cluster_var = subs.get("CLUSTER").and_then(|t| first_var(ds, t));
    let weight_var = subs.get("WEIGHT").and_then(|t| first_var(ds, t));
    if let Some(wv) = weight_var
        && num_column(ds, wv).is_none()
    {
        return Err(Error::semantic(format!(
            "CSDESCRIPTIVES: weight variable '{}' must be numeric",
            ds.dict.vars[wv].name
        )));
    }

    let subpop_var = subs.get("SUBPOP").and_then(|t| first_var(ds, t));

    // Summary variables from `/SUMMARY VARIABLES=...` or `/VARIABLES=...` or body.
    let summary_vars = if let Some(toks) = subs.get("SUMMARY") {
        let mut slice = toks;
        if let Some(pos) = slice
            .iter()
            .position(|t| t.is_word("VARIABLES") || t.is_word("VAR"))
        {
            slice = &slice[pos + 1..];
        }
        if slice
            .first()
            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
        {
            slice = &slice[1..];
        }
        expand_var_list(ds, slice)
    } else if let Some(toks) = subs.get("VARIABLES") {
        expand_var_list(ds, toks)
    } else {
        expand_var_list(ds, &subs.body)
    };

    if summary_vars.is_empty() {
        return Err(Error::semantic(
            "CSDESCRIPTIVES: no summary variables specified (use /SUMMARY VARIABLES=...)",
        ));
    }
    for &v in &summary_vars {
        if num_column(ds, v).is_none() {
            return Err(Error::semantic(format!(
                "CSDESCRIPTIVES: variable '{}' must be numeric",
                ds.dict.vars[v].name
            )));
        }
    }

    // Parse /STATISTICS (default: MEAN; include SUM if requested).
    let stat_tokens = subs.get("STATISTICS").unwrap_or(&[]);
    let stat_words = words(stat_tokens);
    let mut want_mean = stat_words.iter().any(|w| w == "MEAN");
    let want_sum = stat_words.iter().any(|w| w == "SUM");
    if !want_mean && !want_sum {
        want_mean = true;
    }

    let ci_pct = parse_paren_number(stat_tokens, "CIN")
        .or_else(|| parse_paren_number(stat_tokens, "CI"))
        .or_else(|| {
            subs.get("CRITERIA")
                .and_then(|t| parse_paren_number(t, "CIN").or_else(|| parse_paren_number(t, "CI")))
        })
        .map(|v| if v > 0.0 && v < 1.0 { v * 100.0 } else { v })
        .filter(|&v| v > 0.0 && v < 100.0)
        .unwrap_or(95.0);
    let alpha = 1.0 - ci_pct / 100.0;

    // Collect design-valid cases (valid strata, cluster, positive sampling weight).
    let w_col = weight_var.and_then(|wv| num_column(ds, wv));
    let mut design_cases: Vec<DesignCase> = Vec::new();
    let mut subpop_keys: Vec<CatKey> = Vec::new();

    for c in 0..ds.n_cases() {
        let w = match (weight_var, w_col) {
            (Some(wv), Some(col)) => {
                if !case_usable(ds, wv, c, include_missing) {
                    continue;
                }
                let val = col[c];
                if is_sysmiss(val) || val <= 0.0 {
                    continue;
                }
                val
            }
            _ => {
                let val = case_weight(ds, c);
                if val <= 0.0 {
                    continue;
                }
                val
            }
        };

        let stratum = match strata_var {
            Some(sv) => {
                let Some(k) = case_key(ds, sv, c, include_missing) else {
                    continue;
                };
                k.to_map_key()
            }
            None => Key::Num(0),
        };
        let cluster = match cluster_var {
            Some(cv) => {
                let Some(k) = case_key(ds, cv, c, include_missing) else {
                    continue;
                };
                k.to_map_key()
            }
            None => Key::Num((c as f64).to_bits()),
        };

        let subpop = match subpop_var {
            Some(spv) => {
                let k = case_key(ds, spv, c, include_missing);
                if let Some(ref key) = k
                    && !subpop_keys.contains(key)
                {
                    subpop_keys.push(key.clone());
                }
                k
            }
            None => None,
        };

        design_cases.push(DesignCase {
            case_idx: c,
            stratum,
            cluster,
            weight: w,
            subpop,
        });
    }

    if design_cases.is_empty() {
        return Err(Error::semantic("CSDESCRIPTIVES: no valid cases"));
    }
    subpop_keys.sort_by(|a, b| a.cmp_key(b));

    // Group cases into strata -> clusters (PSUs).
    let mut strata_map: BTreeMap<Key, BTreeMap<Key, Vec<usize>>> = BTreeMap::new();
    for (idx, dc) in design_cases.iter().enumerate() {
        strata_map
            .entry(dc.stratum.clone())
            .or_default()
            .entry(dc.cluster.clone())
            .or_default()
            .push(idx);
    }

    let n_strata = strata_map.len();
    let n_clusters: usize = strata_map.values().map(BTreeMap::len).sum();
    let design_df = n_clusters.saturating_sub(n_strata) as f64;
    let total_unweighted = design_cases.len() as f64;
    let total_pop_size: f64 = design_cases.iter().map(|dc| dc.weight).sum();

    let mut tables = Vec::new();

    // 1. Sample Design Summary
    let mut sds = Table::new(
        "Sample Design Summary",
        vec!["Design Information".into(), "Value".into()],
    );
    sds.push_row(vec![
        Cell::Text("Strata".into()),
        count_cell(n_strata as f64),
    ]);
    sds.push_row(vec![
        Cell::Text("Clusters (PSUs)".into()),
        count_cell(n_clusters as f64),
    ]);
    sds.push_row(vec![Cell::Text("Design df".into()), count_cell(design_df)]);
    sds.push_row(vec![
        Cell::Text("Unweighted N".into()),
        count_cell(total_unweighted),
    ]);
    sds.push_row(vec![
        Cell::Text("Population Size".into()),
        num_cell(total_pop_size, 3),
    ]);
    tables.push(sds);

    // 2. Univariate Statistics
    let ci_lbl = if (ci_pct - ci_pct.round()).abs() < 1e-6 {
        format!("{}% Confidence Interval", ci_pct.round() as u32)
    } else {
        format!("{ci_pct:.1}% Confidence Interval")
    };
    let mut uni_cols = vec!["Variable".into()];
    if let Some(spv) = subpop_var {
        uni_cols.push(var_display(ds, spv));
    }
    uni_cols.extend([
        "Statistic".into(),
        "Estimate".into(),
        "Std. Error".into(),
        format!("{ci_lbl} Lower"),
        format!("{ci_lbl} Upper"),
        "Design Effect".into(),
        "Unweighted Count".into(),
        "Population Size".into(),
    ]);
    let mut uni = Table::new("Univariate Statistics", uni_cols);

    let domains: Vec<Option<CatKey>> = match subpop_var {
        Some(_) => subpop_keys.into_iter().map(Some).collect(),
        None => vec![None],
    };

    for &var in &summary_vars {
        let col = num_column(ds, var).expect("verified numeric");
        let v_lbl = var_display(ds, var);

        for domain in &domains {
            let domain_lbl = match (subpop_var, domain) {
                (Some(spv), Some(k)) => Some(key_label(ds, spv, k)),
                _ => None,
            };

            let res = taylor_domain_stats(
                ds,
                var,
                col,
                include_missing,
                &design_cases,
                &strata_map,
                domain.as_ref(),
                alpha,
            );

            if want_mean {
                let mut r = vec![Cell::Text(v_lbl.clone())];
                if let Some(ref dl) = domain_lbl {
                    r.push(Cell::Text(dl.clone()));
                }
                r.extend([
                    Cell::Text("Mean".into()),
                    num_cell(res.mean, 4),
                    num_cell(res.mean_se, 4),
                    num_cell(res.mean_lo, 4),
                    num_cell(res.mean_hi, 4),
                    num_cell(res.mean_deff, 4),
                    count_cell(res.unweighted_n as f64),
                    num_cell(res.pop_size, 3),
                ]);
                uni.push_row(r);
            }
            if want_sum {
                let mut r = vec![Cell::Text(v_lbl.clone())];
                if let Some(ref dl) = domain_lbl {
                    r.push(Cell::Text(dl.clone()));
                }
                r.extend([
                    Cell::Text("Sum".into()),
                    num_cell(res.sum, 4),
                    num_cell(res.sum_se, 4),
                    num_cell(res.sum_lo, 4),
                    num_cell(res.sum_hi, 4),
                    num_cell(res.sum_deff, 4),
                    count_cell(res.unweighted_n as f64),
                    num_cell(res.pop_size, 3),
                ]);
                uni.push_row(r);
            }
        }
    }

    tables.push(uni);
    Ok(tables)
}

struct DomainStats {
    mean: f64,
    mean_se: f64,
    mean_lo: f64,
    mean_hi: f64,
    mean_deff: f64,
    sum: f64,
    sum_se: f64,
    sum_lo: f64,
    sum_hi: f64,
    sum_deff: f64,
    unweighted_n: usize,
    pop_size: f64,
}

#[allow(clippy::too_many_arguments)]
fn taylor_domain_stats(
    ds: &Dataset,
    var: usize,
    col: &[f64],
    include_missing: bool,
    design_cases: &[DesignCase],
    strata_map: &BTreeMap<Key, BTreeMap<Key, Vec<usize>>>,
    domain: Option<&CatKey>,
    alpha: f64,
) -> DomainStats {
    // Pass 1: domain totals (Y_hat, N_hat, unweighted n) and active strata/PSUs for this variable.
    let mut sum_wy = 0.0;
    let mut sum_w = 0.0;
    let mut unweighted_n = 0usize;

    let in_domain = |dc: &DesignCase| -> bool {
        if !case_usable(ds, var, dc.case_idx, include_missing) || is_sysmiss(col[dc.case_idx]) {
            return false;
        }
        match domain {
            None => true,
            Some(k) => dc.subpop.as_ref() == Some(k),
        }
    };

    for dc in design_cases {
        if in_domain(dc) {
            sum_wy += dc.weight * col[dc.case_idx];
            sum_w += dc.weight;
            unweighted_n += 1;
        }
    }

    if unweighted_n == 0 || sum_w <= 0.0 {
        return DomainStats {
            mean: f64::NAN,
            mean_se: f64::NAN,
            mean_lo: f64::NAN,
            mean_hi: f64::NAN,
            mean_deff: f64::NAN,
            sum: f64::NAN,
            sum_se: f64::NAN,
            sum_lo: f64::NAN,
            sum_hi: f64::NAN,
            sum_deff: f64::NAN,
            unweighted_n: 0,
            pop_size: 0.0,
        };
    }

    let mean = sum_wy / sum_w;

    // Pass 2: exact stratified-clustered Taylor-series linearization variance.
    // All PSUs in strata that have at least one valid observation for `var` are retained
    // (domain out-of-subpop cases contribute 0 to their PSU total, per standard survey domain theory).
    let mut var_mean = 0.0;
    let mut var_sum = 0.0;
    let mut active_strata = 0usize;
    let mut active_clusters = 0usize;

    for clusters in strata_map.values() {
        // Count PSUs in this stratum with at least one case valid on `var` (for missing-value handling).
        let mut psu_u: Vec<f64> = Vec::new();
        let mut psu_z: Vec<f64> = Vec::new();
        for case_indices in clusters.values() {
            let mut has_var_valid = false;
            let mut u_hi = 0.0;
            let mut z_hi = 0.0;
            for &idx in case_indices {
                let dc = &design_cases[idx];
                if case_usable(ds, var, dc.case_idx, include_missing)
                    && !is_sysmiss(col[dc.case_idx])
                {
                    has_var_valid = true;
                    let match_dom = match domain {
                        None => true,
                        Some(k) => dc.subpop.as_ref() == Some(k),
                    };
                    if match_dom {
                        let y = col[dc.case_idx];
                        u_hi += dc.weight * (y - mean) / sum_w;
                        z_hi += dc.weight * y;
                    }
                }
            }
            if has_var_valid {
                psu_u.push(u_hi);
                psu_z.push(z_hi);
            }
        }
        let m_h = psu_u.len();
        if m_h == 0 {
            continue;
        }
        active_strata += 1;
        active_clusters += m_h;
        if m_h >= 2 {
            let mf = m_h as f64;
            let factor = mf / (mf - 1.0);
            let mean_u: f64 = psu_u.iter().sum::<f64>() / mf;
            let mean_z: f64 = psu_z.iter().sum::<f64>() / mf;
            let ss_u: f64 = psu_u.iter().map(|&u| (u - mean_u).powi(2)).sum();
            let ss_z: f64 = psu_z.iter().map(|&z| (z - mean_z).powi(2)).sum();
            var_mean += factor * ss_u;
            var_sum += factor * ss_z;
        }
    }

    let df = active_clusters.saturating_sub(active_strata) as f64;
    let mean_se = var_mean.max(0.0).sqrt();
    let sum_se = var_sum.max(0.0).sqrt();

    let t_crit = if df > 0.0 {
        dist::t_quantile_two_tail(alpha, df)
    } else {
        f64::NAN
    };
    let mean_lo = mean - t_crit * mean_se;
    let mean_hi = mean + t_crit * mean_se;
    let sum_lo = sum_wy - t_crit * sum_se;
    let sum_hi = sum_wy + t_crit * sum_se;

    // SRS variance for Design Effect (scale-invariant WR SRS variance so equal-weight SRS -> DEFF = 1.0).
    let mut sum_w_sq_dev = 0.0;
    for dc in design_cases {
        if in_domain(dc) {
            let d = col[dc.case_idx] - mean;
            sum_w_sq_dev += dc.weight * d * d;
        }
    }
    let nf = unweighted_n as f64;
    let var_srs_mean = if unweighted_n > 1 {
        sum_w_sq_dev / ((nf - 1.0) * sum_w)
    } else {
        f64::NAN
    };
    let var_srs_sum = if unweighted_n > 1 {
        sum_w * sum_w * var_srs_mean
    } else {
        f64::NAN
    };

    let mean_deff = if var_srs_mean.is_finite() && var_srs_mean > 0.0 {
        var_mean / var_srs_mean
    } else {
        f64::NAN
    };
    let sum_deff = if var_srs_sum.is_finite() && var_srs_sum > 0.0 {
        var_sum / var_srs_sum
    } else {
        f64::NAN
    };

    DomainStats {
        mean,
        mean_se,
        mean_lo,
        mean_hi,
        mean_deff,
        sum: sum_wy,
        sum_se,
        sum_lo,
        sum_hi,
        sum_deff,
        unweighted_n,
        pop_size: sum_w,
    }
}
