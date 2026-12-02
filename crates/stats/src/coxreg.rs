//! COXREG: Cox Proportional Hazards Regression using the exact Breslow
//! partial likelihood, Newton-Raphson optimization with step-halving,
//! observed Fisher information SEs, Wald tests, Exp(B) with confidence
//! intervals, and Omnibus Tests (Score and Likelihood Ratio).

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, Error, OutputItem, Result, Session, Table, Token,
    TokenKind,
};

use crate::data::{
    case_usable, case_weight, count_cell, expand_var_list, include_user_missing, is_sysmiss,
    num_cell, num_column, parse_subcommands, signed_numbers, spss_pct_cell, var_display,
};
use crate::dist;
use crate::linalg::{invert_matrix, solve_linear};

#[derive(Clone, Debug)]
enum EventMatcher {
    Nums(Vec<f64>),
    Range(f64, f64),
    Strs(Vec<String>),
}

impl EventMatcher {
    fn matches(&self, ds: &Dataset, var: usize, case: usize) -> bool {
        match (&self, &ds.columns[var].values) {
            (EventMatcher::Nums(vals), ColumnValues::Num(col)) => {
                let x = col[case];
                vals.iter().any(|&v| (x - v).abs() < 1e-9)
            }
            (EventMatcher::Range(lo, hi), ColumnValues::Num(col)) => {
                let x = col[case];
                x >= *lo - 1e-9 && x <= *hi + 1e-9
            }
            (EventMatcher::Strs(vals), ColumnValues::Str(col)) => col[case]
                .as_deref()
                .is_some_and(|s| vals.iter().any(|v| v == s)),
            _ => false,
        }
    }
}

struct CoxObs {
    time: f64,
    event: bool,
    weight: f64,
    x: Vec<f64>,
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

fn parse_status(ds: &Dataset, tokens: &[Token]) -> Result<(usize, EventMatcher)> {
    let mut var_idx = None;
    let mut after_var = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        if matches!(tok.kind, TokenKind::Punct('=')) {
            continue;
        }
        if let TokenKind::Word(w) = &tok.kind
            && let Some(idx) = ds.dict.by_name(w)
        {
            var_idx = Some(idx);
            after_var = i + 1;
            break;
        }
    }
    let status_var =
        var_idx.ok_or_else(|| Error::semantic("COXREG /STATUS: status variable not found"))?;
    let rest = &tokens[after_var..];

    let inner: &[Token] = if let Some(lp) = rest
        .iter()
        .position(|t| matches!(t.kind, TokenKind::Punct('(')))
    {
        let rp = rest[lp + 1..]
            .iter()
            .position(|t| matches!(t.kind, TokenKind::Punct(')')))
            .map(|p| lp + 1 + p)
            .unwrap_or(rest.len());
        &rest[lp + 1..rp]
    } else {
        rest
    };

    match &ds.columns[status_var].values {
        ColumnValues::Num(_) => {
            let nums = signed_numbers(inner);
            if nums.is_empty() {
                return Err(Error::semantic(
                    "COXREG /STATUS: expected event value(s) in parentheses",
                ));
            }
            if inner.iter().any(|t| t.is_word("THRU")) && nums.len() >= 2 {
                Ok((status_var, EventMatcher::Range(nums[0], nums[1])))
            } else {
                Ok((status_var, EventMatcher::Nums(nums)))
            }
        }
        ColumnValues::Str(_) => {
            let strs: Vec<String> = inner
                .iter()
                .filter_map(|t| match &t.kind {
                    TokenKind::Str(s) => Some(s.clone()),
                    TokenKind::Word(w) if !w.eq_ignore_ascii_case("EVENT") => Some(w.clone()),
                    _ => None,
                })
                .collect();
            if strs.is_empty() {
                return Err(Error::semantic(
                    "COXREG /STATUS: expected string event value in parentheses",
                ));
            }
            Ok((status_var, EventMatcher::Strs(strs)))
        }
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

    // Body: `time [WITH cov1 cov2 ...]`
    let (time_var, body_covs) = if let Some(wp) = subs.body.iter().position(|t| t.is_word("WITH")) {
        let tv = first_var(ds, &subs.body[..wp])
            .ok_or_else(|| Error::semantic("COXREG: missing time variable"))?;
        let covs = expand_var_list(ds, &subs.body[wp + 1..]);
        (tv, covs)
    } else {
        let tv = first_var(ds, &subs.body)
            .ok_or_else(|| Error::semantic("COXREG: missing time variable"))?;
        (tv, Vec::new())
    };

    let time_col = num_column(ds, time_var).ok_or_else(|| {
        Error::semantic(format!(
            "COXREG: time variable '{}' must be numeric",
            ds.dict.vars[time_var].name
        ))
    })?;

    let status_tokens = subs
        .get("STATUS")
        .ok_or_else(|| Error::semantic("COXREG: /STATUS subcommand is required"))?;
    let (status_var, event_matcher) = parse_status(ds, status_tokens)?;

    // Gather covariates from `/METHOD=ENTER ...` subcommands (or `WITH ...`).
    let mut covs: Vec<usize> = Vec::new();
    for m_toks in subs.get_all("METHOD") {
        let mut slice = m_toks;
        if slice
            .first()
            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
        {
            slice = &slice[1..];
        }
        if slice
            .first()
            .is_some_and(|t| t.is_word("ENTER") || t.is_word("FSTEP") || t.is_word("BSTEP"))
        {
            slice = &slice[1..];
        }
        for v in expand_var_list(ds, slice) {
            if !covs.contains(&v) {
                covs.push(v);
            }
        }
    }
    if covs.is_empty() {
        covs = body_covs;
    }
    if covs.is_empty() {
        return Err(Error::semantic(
            "COXREG: no covariates specified (use /METHOD=ENTER ...)",
        ));
    }
    let mut cov_cols: Vec<&[f64]> = Vec::with_capacity(covs.len());
    for &v in &covs {
        let col = num_column(ds, v).ok_or_else(|| {
            Error::semantic(format!(
                "COXREG: covariate '{}' must be numeric",
                ds.dict.vars[v].name
            ))
        })?;
        cov_cols.push(col);
    }

    let ci_pct = subs
        .get("PRINT")
        .and_then(|t| parse_paren_number(t, "CI"))
        .map(|v| if v > 0.0 && v < 1.0 { v * 100.0 } else { v })
        .filter(|&v| v > 0.0 && v < 100.0)
        .unwrap_or(95.0);
    let alpha = 1.0 - ci_pct / 100.0;

    let bcon = subs
        .get("CRITERIA")
        .and_then(|t| parse_paren_number(t, "BCON"))
        .filter(|&v| v > 0.0)
        .unwrap_or(1e-9)
        .min(1e-9);
    let max_iter = subs
        .get("CRITERIA")
        .and_then(|t| parse_paren_number(t, "ITERATE"))
        .map(|v| (v.round() as usize).clamp(5, 500))
        .unwrap_or(50);

    let p = covs.len();
    let mut obs: Vec<CoxObs> = Vec::new();
    let mut total_w = 0.0;
    let mut event_w = 0.0;
    let mut censored_w = 0.0;
    let mut dropped_w = 0.0;

    for c in 0..ds.n_cases() {
        let w = case_weight(ds, c);
        if w <= 0.0 {
            continue;
        }
        total_w += w;
        let ok = case_usable(ds, time_var, c, include_missing)
            && case_usable(ds, status_var, c, include_missing)
            && covs.iter().all(|&v| case_usable(ds, v, c, include_missing))
            && !is_sysmiss(time_col[c])
            && time_col[c] >= 0.0;
        if !ok {
            dropped_w += w;
            continue;
        }
        let is_ev = event_matcher.matches(ds, status_var, c);
        if is_ev {
            event_w += w;
        } else {
            censored_w += w;
        }
        let x: Vec<f64> = cov_cols.iter().map(|col| col[c]).collect();
        obs.push(CoxObs {
            time: time_col[c],
            event: is_ev,
            weight: w,
            x,
        });
    }

    if obs.is_empty() || event_w <= 0.0 {
        return Err(Error::semantic("COXREG: no valid event cases"));
    }

    // Sort observations by time ascending (events before censorings at tied times for clarity).
    obs.sort_by(|a, b| {
        a.time
            .total_cmp(&b.time)
            .then_with(|| b.event.cmp(&a.event))
    });

    // Standardize covariates internally for numerical stability during Newton-Raphson.
    let avail_w = event_w + censored_w;
    let mut x_mean = vec![0.0; p];
    for o in &obs {
        for j in 0..p {
            x_mean[j] += o.weight * o.x[j];
        }
    }
    for m in &mut x_mean {
        *m /= avail_w;
    }
    let mut x_sd = vec![0.0; p];
    for o in &obs {
        for j in 0..p {
            let d = o.x[j] - x_mean[j];
            x_sd[j] += o.weight * d * d;
        }
    }
    for s in &mut x_sd {
        *s = (*s / avail_w).sqrt();
        if !s.is_finite() || *s < 1e-12 {
            *s = 1.0;
        }
    }

    let z_obs: Vec<CoxObs> = obs
        .iter()
        .map(|o| CoxObs {
            time: o.time,
            event: o.event,
            weight: o.weight,
            x: (0..p).map(|j| (o.x[j] - x_mean[j]) / x_sd[j]).collect(),
        })
        .collect();

    // Null model (beta = 0): -2LL_0 and Score test.
    let beta_zero = vec![0.0; p];
    let (ll0, u0, info0) = breslow_eval(&z_obs, &beta_zero, p);
    let score_chi2 = solve_linear(&info0, &u0)
        .map(|sol| {
            u0.iter()
                .zip(&sol)
                .map(|(a, b)| a * b)
                .sum::<f64>()
                .max(0.0)
        })
        .unwrap_or(f64::NAN);
    let score_sig = if score_chi2.is_finite() {
        dist::chi2_sf(score_chi2, p as f64)
    } else {
        f64::NAN
    };

    // Newton-Raphson with step-halving on standardized covariates.
    let mut beta_z = vec![0.0; p];
    let mut ll = ll0;
    let mut u = u0;
    let mut info = info0;

    for _ in 0..max_iter {
        let step_dir = match solve_linear(&info, &u) {
            Some(d) => d,
            None => {
                // Damped fallback if information matrix is near-singular.
                let mut reg = info.clone();
                for (i, row) in reg.iter_mut().enumerate() {
                    row[i] += 1e-8;
                }
                match solve_linear(&reg, &u) {
                    Some(d) => d,
                    None => break,
                }
            }
        };

        let max_step = step_dir.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
        if !max_step.is_finite() {
            break;
        }
        // Cap initial step to prevent exp overflow.
        let mut scale = if max_step > 5.0 { 5.0 / max_step } else { 1.0 };
        let mut accepted = false;
        let mut next_beta = beta_z.clone();
        let mut next_ll = ll;
        for _ in 0..30 {
            for j in 0..p {
                next_beta[j] = beta_z[j] + scale * step_dir[j];
            }
            let cand_ll = breslow_ll_only(&z_obs, &next_beta);
            if cand_ll.is_finite() && cand_ll >= ll - 1e-12 {
                next_ll = cand_ll;
                accepted = true;
                break;
            }
            scale *= 0.5;
        }
        if !accepted {
            break;
        }

        let max_delta = (0..p)
            .map(|j| (next_beta[j] - beta_z[j]).abs())
            .fold(0.0_f64, f64::max);
        let ll_diff = (next_ll - ll).abs();
        beta_z = next_beta;
        let (new_ll, new_u, new_info) = breslow_eval(&z_obs, &beta_z, p);
        ll = new_ll;
        u = new_u;
        info = new_info;

        let grad_norm = u.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
        if max_delta < bcon && (ll_diff < 1e-12 || grad_norm < 1e-8) {
            break;
        }
    }

    // Back-transform beta and covariance matrix to original covariate scale.
    let beta: Vec<f64> = (0..p).map(|j| beta_z[j] / x_sd[j]).collect();
    let cov_z = invert_matrix(&info);
    let se: Vec<f64> = match &cov_z {
        Some(inv) => (0..p)
            .map(|j| {
                let v = inv[j][j] / (x_sd[j] * x_sd[j]);
                if v >= 0.0 { v.sqrt() } else { f64::NAN }
            })
            .collect(),
        None => vec![f64::NAN; p],
    };

    let neg2ll = -2.0 * ll;
    let lr_chi2 = (2.0 * (ll - ll0)).max(0.0);
    let lr_sig = dist::chi2_sf(lr_chi2, p as f64);

    let mut tables = Vec::new();

    // 1. Case Processing Summary
    let mut cps = Table::new(
        "Case Processing Summary",
        vec!["".into(), "N".into(), "Percent".into()],
    );
    let pct = |n: f64| {
        if total_w > 0.0 {
            100.0 * n / total_w
        } else {
            0.0
        }
    };
    cps.push_row(vec![
        Cell::Text("Event".into()),
        count_cell(event_w),
        spss_pct_cell(pct(event_w)),
    ]);
    cps.push_row(vec![
        Cell::Text("Censored".into()),
        count_cell(censored_w),
        spss_pct_cell(pct(censored_w)),
    ]);
    cps.push_row(vec![
        Cell::Text("Total Available".into()),
        count_cell(avail_w),
        spss_pct_cell(pct(avail_w)),
    ]);
    cps.push_row(vec![
        Cell::Text("Cases Dropped".into()),
        count_cell(dropped_w),
        spss_pct_cell(pct(dropped_w)),
    ]);
    cps.push_row(vec![
        Cell::Text("Total".into()),
        count_cell(total_w),
        spss_pct_cell(if total_w > 0.0 { 100.0 } else { 0.0 }),
    ]);
    tables.push(cps);

    // 2. Omnibus Tests of Model Coefficients
    let mut omni = Table::new(
        "Omnibus Tests of Model Coefficients",
        vec![
            "-2 Log Likelihood".into(),
            "Overall (score) Chi-square".into(),
            "Overall (score) df".into(),
            "Overall (score) Sig.".into(),
            "Change From Previous Step Chi-square".into(),
            "Change From Previous Step df".into(),
            "Change From Previous Step Sig.".into(),
        ],
    );
    omni.push_row(vec![
        num_cell(neg2ll, 3),
        num_cell(score_chi2, 3),
        count_cell(p as f64),
        num_cell(score_sig, 3),
        num_cell(lr_chi2, 3),
        count_cell(p as f64),
        num_cell(lr_sig, 3),
    ]);
    tables.push(omni);

    // 3. Variables in the Equation
    let z_crit = dist::norm_quantile_two_tail(alpha);
    let ci_lbl = if (ci_pct - ci_pct.round()).abs() < 1e-6 {
        format!("{}.0% CI for Exp(B)", ci_pct.round() as u32)
    } else {
        format!("{ci_pct:.1}% CI for Exp(B)")
    };
    let mut eq = Table::new(
        "Variables in the Equation",
        vec![
            "".into(),
            "B".into(),
            "SE".into(),
            "Wald".into(),
            "df".into(),
            "Sig.".into(),
            "Exp(B)".into(),
            format!("{ci_lbl} Lower"),
            format!("{ci_lbl} Upper"),
        ],
    );
    for (j, &v) in covs.iter().enumerate() {
        let b = beta[j];
        let s = se[j];
        let wald = if s.is_finite() && s > 0.0 {
            (b / s).powi(2)
        } else {
            f64::NAN
        };
        let sig = if wald.is_finite() {
            dist::chi2_sf(wald, 1.0)
        } else {
            f64::NAN
        };
        let exp_b = b.exp();
        let lo = if s.is_finite() {
            (b - z_crit * s).exp()
        } else {
            f64::NAN
        };
        let hi = if s.is_finite() {
            (b + z_crit * s).exp()
        } else {
            f64::NAN
        };
        eq.push_row(vec![
            Cell::Text(var_display(ds, v)),
            num_cell(b, 3),
            num_cell(s, 3),
            num_cell(wald, 3),
            count_cell(1.0),
            num_cell(sig, 3),
            num_cell(exp_b, 3),
            num_cell(lo, 3),
            num_cell(hi, 3),
        ]);
    }
    tables.push(eq);

    Ok(tables)
}

/// Evaluate Breslow partial log-likelihood only (for step-halving line search).
/// `obs` must be sorted by `time` ascending.
fn breslow_ll_only(obs: &[CoxObs], beta: &[f64]) -> f64 {
    let n = obs.len();
    // Compute linear predictors with shift to prevent overflow.
    let etas: Vec<f64> = obs
        .iter()
        .map(|o| o.x.iter().zip(beta).map(|(x, b)| x * b).sum::<f64>())
        .collect();
    let max_eta = etas.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !max_eta.is_finite() {
        return f64::NEG_INFINITY;
    }

    let mut s0 = 0.0;
    let mut ll = 0.0;
    let mut i = n;
    while i > 0 {
        let t = obs[i - 1].time;
        let mut start = i - 1;
        while start > 0 && (obs[start - 1].time - t).abs() == 0.0 {
            start -= 1;
        }
        let mut d_sum = 0.0;
        let mut eta_ev_sum = 0.0;
        for idx in start..i {
            let o = &obs[idx];
            let w_exp = o.weight * (etas[idx] - max_eta).exp();
            s0 += w_exp;
            if o.event {
                d_sum += o.weight;
                eta_ev_sum += o.weight * (etas[idx] - max_eta);
            }
        }
        if d_sum > 0.0 {
            if s0 <= 0.0 || !s0.is_finite() {
                return f64::NEG_INFINITY;
            }
            ll += eta_ev_sum - d_sum * s0.ln();
        }
        i = start;
    }
    ll
}

/// Evaluate Breslow partial log-likelihood, score vector, and observed Fisher information.
/// `obs` must be sorted by `time` ascending.
fn breslow_eval(obs: &[CoxObs], beta: &[f64], p: usize) -> (f64, Vec<f64>, Vec<Vec<f64>>) {
    let n = obs.len();
    let etas: Vec<f64> = obs
        .iter()
        .map(|o| o.x.iter().zip(beta).map(|(x, b)| x * b).sum::<f64>())
        .collect();
    let max_eta = etas.iter().copied().fold(f64::NEG_INFINITY, f64::max);

    let mut s0 = 0.0;
    let mut s1 = vec![0.0; p];
    let mut s2 = vec![vec![0.0; p]; p];

    let mut ll = 0.0;
    let mut score = vec![0.0; p];
    let mut info = vec![vec![0.0; p]; p];

    let mut i = n;
    while i > 0 {
        let t = obs[i - 1].time;
        let mut start = i - 1;
        while start > 0 && (obs[start - 1].time - t).abs() == 0.0 {
            start -= 1;
        }
        let mut d_sum = 0.0;
        let mut eta_ev_sum = 0.0;
        let mut x_ev_sum = vec![0.0; p];
        for idx in start..i {
            let o = &obs[idx];
            let w_exp = o.weight * (etas[idx] - max_eta).exp();
            s0 += w_exp;
            for a in 0..p {
                s1[a] += w_exp * o.x[a];
                for b in a..p {
                    s2[a][b] += w_exp * o.x[a] * o.x[b];
                }
            }
            if o.event {
                d_sum += o.weight;
                eta_ev_sum += o.weight * (etas[idx] - max_eta);
                for a in 0..p {
                    x_ev_sum[a] += o.weight * o.x[a];
                }
            }
        }
        if d_sum > 0.0 && s0 > 0.0 {
            ll += eta_ev_sum - d_sum * s0.ln();
            let xbar: Vec<f64> = s1.iter().map(|&v| v / s0).collect();
            for a in 0..p {
                score[a] += x_ev_sum[a] - d_sum * xbar[a];
                for b in a..p {
                    let delta = d_sum * (s2[a][b] / s0 - xbar[a] * xbar[b]);
                    info[a][b] += delta;
                    if a != b {
                        info[b][a] += delta;
                    }
                }
            }
        }
        i = start;
    }

    (ll, score, info)
}
