//! `REGRESSION` with explicit `/STATISTICS`, `/ORIGIN`, or `/SAVE` subcommands.
//!
//! Handles OLS regression (with or without intercept via `/ORIGIN`), QR/normal-equation
//! estimation, confidence intervals (`/STATISTICS=CI`), collinearity tolerance/VIF
//! (`/STATISTICS=TOL`), coefficient covariances (`/STATISTICS=BCOV`), `/SAVE=PRED RESID`,
//! and PSPP's `FILTER` interaction diagnostics.

use stubhead_core::{
    Alignment, Cell, Column, ColumnValues, Command, Error, Format, Measure, OutputItem, Result,
    Table, Value, VarType, Variable,
};

use crate::Runtime;
use crate::commands::{Cur, parse_var_list};
use crate::factor_matrix::fmt_f;

/// Returns true if a `REGRESSION` command specifies `/STATISTICS`, `/ORIGIN`, or `/SAVE`.
pub fn should_handle(cmd: &Command) -> bool {
    let toks = &cmd.tokens;
    for i in 0..toks.len() {
        if let Some(w) = toks[i].word() {
            let up = w.to_ascii_uppercase();
            if matches!(
                up.as_str(),
                "STATISTICS" | "STAT" | "STATS" | "ORIGIN" | "NOORIGIN" | "SAVE"
            ) {
                return true;
            }
        }
    }
    false
}

#[derive(Default)]
struct RegStatsOpts {
    r: bool,
    anova: bool,
    coeff: bool,
    ci: Option<f64>,
    tol: bool,
    bcov: bool,
}

pub fn run(rt: &mut Runtime, cmd: &Command) -> Result<()> {
    rt.flush()?;

    let mut vars_list: Vec<usize> = Vec::new();
    let mut dep_idx: Option<usize> = None;
    let mut enter_vars: Vec<usize> = Vec::new();
    let mut origin = false;
    let mut save_pred = false;
    let mut save_resid = false;
    let mut stats = RegStatsOpts::default();
    let mut explicit_stats = false;

    let mut cur = Cur::new(&cmd.tokens);
    while !cur.at_end() {
        cur.match_punct('/');
        let Some(sub) = cur.word() else {
            cur.next();
            continue;
        };
        match sub.to_ascii_uppercase().as_str() {
            "VARIABLES" | "VAR" | "VARS" => {
                cur.match_assign();
                vars_list = parse_var_list(rt.data(), &mut cur, false)?;
            }
            "DEPENDENT" | "DEP" => {
                cur.match_assign();
                let list = parse_var_list(rt.data(), &mut cur, false)?;
                if let Some(&first) = list.first() {
                    dep_idx = Some(first);
                }
            }
            "ORIGIN" => {
                origin = true;
            }
            "NOORIGIN" => {
                origin = false;
            }
            "STATISTICS" | "STAT" | "STATS" => {
                cur.match_assign();
                explicit_stats = true;
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.match_punct(',') {
                        continue;
                    }
                    if let Some(w) = cur.word() {
                        match w.to_ascii_uppercase().as_str() {
                            "DEFAULTS" | "DEFAULT" => {
                                stats.r = true;
                                stats.anova = true;
                                stats.coeff = true;
                            }
                            "R" => stats.r = true,
                            "ANOVA" => stats.anova = true,
                            "COEFF" => stats.coeff = true,
                            "CI" => {
                                let mut level = 95.0;
                                if cur.match_punct('(') {
                                    if let Some(n) = cur.number() {
                                        level = n;
                                    }
                                    cur.match_punct(')');
                                }
                                stats.ci = Some(level);
                            }
                            "TOL" => stats.tol = true,
                            "BCOV" => stats.bcov = true,
                            "ALL" => {
                                stats.r = true;
                                stats.anova = true;
                                stats.coeff = true;
                                stats.ci = Some(95.0);
                                stats.tol = true;
                                stats.bcov = true;
                            }
                            _ => {
                                if cur.peek_punct('(') {
                                    let _ = cur.skip_group();
                                }
                            }
                        }
                    } else {
                        cur.next();
                    }
                }
            }
            "METHOD" => {
                cur.match_assign();
                if let Some(m) = cur.word() {
                    if m.eq_ignore_ascii_case("ENTER") {
                        enter_vars = parse_var_list(rt.data(), &mut cur, false)?;
                    } else {
                        while !cur.at_end() && !cur.peek_punct('/') {
                            cur.next();
                        }
                    }
                }
            }
            "SAVE" => {
                cur.match_assign();
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.match_punct(',') {
                        continue;
                    }
                    if let Some(w) = cur.word() {
                        match w.to_ascii_uppercase().as_str() {
                            "PRED" => save_pred = true,
                            "RESID" => save_resid = true,
                            _ => {
                                if cur.peek_punct('(') {
                                    let _ = cur.skip_group();
                                }
                            }
                        }
                    } else {
                        cur.next();
                    }
                }
            }
            _ => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.peek_punct('(') {
                        let _ = cur.skip_group();
                    } else {
                        cur.next();
                    }
                }
            }
        }
    }

    if !explicit_stats {
        stats.r = true;
        stats.anova = true;
        stats.coeff = true;
    }

    let dep = dep_idx
        .ok_or_else(|| Error::semantic("REGRESSION: DEPENDENT variable required".to_string()))?;

    let mut preds: Vec<usize> = if !enter_vars.is_empty() {
        enter_vars.into_iter().filter(|&v| v != dep).collect()
    } else if !vars_list.is_empty() {
        vars_list.into_iter().filter(|&v| v != dep).collect()
    } else {
        (0..rt.data().dict.vars.len())
            .filter(|&v| v != dep && rt.data().dict.vars[v].is_numeric())
            .collect()
    };
    preds.dedup();
    if preds.is_empty() {
        return Err(Error::semantic(
            "REGRESSION: at least one independent variable required".to_string(),
        ));
    }

    let has_save = save_pred || save_resid;
    let filter_var = rt.data().dict.filter;
    let use_filter = if has_save && filter_var.is_some() {
        emit_save_filter_warning(rt, cmd);
        false
    } else {
        filter_var.is_some()
    };

    // Collect valid cases (listwise deletion on dep and preds).
    let ds = rt.data();
    let n_cases = ds.n_cases();
    let weight_idx = ds.dict.weight;
    let mut y_vals: Vec<f64> = Vec::new();
    let mut x_rows: Vec<Vec<f64>> = Vec::new();
    let mut w_vals: Vec<f64> = Vec::new();

    for case in 0..n_cases {
        if use_filter && let Some(fi) = filter_var {
            let ok = match ds.value(fi, case) {
                Some(Value::Num(v)) => {
                    v.is_finite() && v != 0.0 && !ds.dict.vars[fi].missing.is_missing_num(v)
                }
                _ => false,
            };
            if !ok {
                continue;
            }
        }
        let w = if let Some(wi) = weight_idx {
            match ds.value(wi, case) {
                Some(Value::Num(v))
                    if v.is_finite() && v > 0.0 && !ds.dict.vars[wi].missing.is_missing_num(v) =>
                {
                    v
                }
                _ => continue,
            }
        } else {
            1.0
        };
        let y = match ds.value(dep, case) {
            Some(Value::Num(v))
                if v.is_finite() && !ds.dict.vars[dep].missing.is_missing_num(v) =>
            {
                v
            }
            _ => continue,
        };
        let mut row = Vec::with_capacity(preds.len());
        let mut all_ok = true;
        for &pi in &preds {
            match ds.value(pi, case) {
                Some(Value::Num(v))
                    if v.is_finite() && !ds.dict.vars[pi].missing.is_missing_num(v) =>
                {
                    row.push(v);
                }
                _ => {
                    all_ok = false;
                    break;
                }
            }
        }
        if all_ok {
            y_vals.push(y);
            x_rows.push(row);
            w_vals.push(w);
        }
    }

    let n_obs: f64 = w_vals.iter().sum();
    let p = preds.len();
    let k_cols = if origin { p } else { p + 1 };
    if n_obs <= k_cols as f64 {
        return Err(Error::semantic(
            "REGRESSION: insufficient cases for regression".to_string(),
        ));
    }

    // Solve weighted OLS via centered Householder QR (numerically stable like PSPP/GSL).
    let (betas, xtx_inv, ssr, sse, sst, y_sd, x_sds) =
        fit_ols(&x_rows, &y_vals, &w_vals, origin, n_obs)?;

    let df_reg = p as f64;
    let df_res = if origin {
        n_obs - p as f64
    } else {
        n_obs - p as f64 - 1.0
    };
    let df_tot = if origin { n_obs } else { n_obs - 1.0 };
    let msr = ssr / df_reg;
    let mse = sse / df_res;
    let se_est = mse.max(0.0).sqrt();
    let rsq = if sst > 0.0 {
        (ssr / sst).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let r = rsq.sqrt();
    // Matches PSPP regression.c line 777: rsq - (1 - rsq) * p / (n_obs - p - 1)
    let adj_rsq = if n_obs - p as f64 - 1.0 > 0.0 {
        rsq - (1.0 - rsq) * (p as f64) / (n_obs - p as f64 - 1.0)
    } else {
        f64::NAN
    };
    let f_stat = if mse > 0.0 { msr / mse } else { f64::NAN };
    let f_sig = if f_stat.is_finite() {
        f_sf(f_stat, df_reg, df_res)
    } else {
        f64::NAN
    };

    // Standard errors, t, sig, standardized betas
    let mut se_b = vec![0.0; k_cols];
    let mut t_b = vec![0.0; k_cols];
    let mut sig_b = vec![0.0; k_cols];
    for j in 0..k_cols {
        let se = (mse * xtx_inv[j][j]).max(0.0).sqrt();
        se_b[j] = se;
        let t = if se > 0.0 { betas[j] / se } else { f64::NAN };
        t_b[j] = t;
        sig_b[j] = if t.is_finite() {
            t_two_tail(t, df_res)
        } else {
            f64::NAN
        };
    }

    // Collinearity tolerance & VIF (if requested)
    let mut tolerances = vec![1.0; p];
    if stats.tol && p > 1 {
        // Compute correlation / covariance matrix of predictors and invert it:
        // Tolerance_j = 1 / (R_xx^-1)_{jj} (or for /ORIGIN, uncentered).
        let mut r_xx = vec![vec![0.0; p]; p];
        if origin {
            for a in 0..p {
                for b in 0..p {
                    let mut s = 0.0;
                    for i in 0..x_rows.len() {
                        s += w_vals[i] * x_rows[i][a] * x_rows[i][b];
                    }
                    r_xx[a][b] = s / (x_sds[a] * x_sds[b] * n_obs).max(1e-30);
                }
            }
        } else {
            let mut means = vec![0.0; p];
            for i in 0..x_rows.len() {
                for a in 0..p {
                    means[a] += w_vals[i] * x_rows[i][a];
                }
            }
            for m in &mut means {
                *m /= n_obs;
            }
            let mut sxx = vec![vec![0.0; p]; p];
            for i in 0..x_rows.len() {
                for a in 0..p {
                    let da = x_rows[i][a] - means[a];
                    for b in 0..p {
                        sxx[a][b] += w_vals[i] * da * (x_rows[i][b] - means[b]);
                    }
                }
            }
            for a in 0..p {
                for b in 0..p {
                    let denom = (sxx[a][a] * sxx[b][b]).sqrt();
                    r_xx[a][b] = if denom > 0.0 { sxx[a][b] / denom } else { 0.0 };
                }
            }
        }
        if let Some(inv_r) = invert_matrix(&r_xx) {
            for j in 0..p {
                if inv_r[j][j] > 0.0 {
                    tolerances[j] = 1.0 / inv_r[j][j];
                }
            }
        }
    }

    let dec = rt.default_format.decimals as usize;
    let dep_label = display_label(&ds.dict.vars[dep]);

    // 1. Model Summary
    if stats.r {
        let mut t = Table::new(
            format!("Model Summary ({dep_label})"),
            vec![
                "R".to_string(),
                "R Square".to_string(),
                "Adjusted R Square".to_string(),
                "Std. Error of the Estimate".to_string(),
            ],
        );
        t.rows.push(vec![
            Cell::Text(fmt_f(r, dec)),
            Cell::Text(fmt_f(rsq, dec)),
            Cell::Text(fmt_f(adj_rsq, dec)),
            Cell::Text(fmt_f(se_est, dec)),
        ]);
        rt.session.emit(OutputItem::Table(t));
    }

    // 2. ANOVA
    if stats.anova {
        let mut t = Table::new(
            format!("ANOVA ({dep_label})"),
            vec![
                String::new(),
                "Sum of Squares".to_string(),
                "df".to_string(),
                "Mean Square".to_string(),
                "F".to_string(),
                "Sig.".to_string(),
            ],
        );
        t.rows.push(vec![
            Cell::Text("Regression".to_string()),
            Cell::Text(fmt_f(ssr, dec)),
            Cell::Text(format!("{}", df_reg.round() as i64)),
            Cell::Text(fmt_f(msr, dec)),
            Cell::Text(fmt_f(f_stat, dec)),
            Cell::Text(fmt_f(f_sig, 3)),
        ]);
        t.rows.push(vec![
            Cell::Text("Residual".to_string()),
            Cell::Text(fmt_f(sse, dec)),
            Cell::Text(format!("{}", df_res.round() as i64)),
            Cell::Text(fmt_f(mse, dec)),
            Cell::Text(String::new()),
            Cell::Text(String::new()),
        ]);
        t.rows.push(vec![
            Cell::Text("Total".to_string()),
            Cell::Text(fmt_f(sst, dec)),
            Cell::Text(format!("{}", df_tot.round() as i64)),
            Cell::Text(String::new()),
            Cell::Text(String::new()),
            Cell::Text(String::new()),
        ]);
        rt.session.emit(OutputItem::Table(t));
    }

    // 3. Coefficients
    if stats.coeff {
        let mut cols = vec![
            String::new(),
            "Unstandardized Coefficients".to_string(),
            String::new(),
            "Standardized Coefficients".to_string(),
            "t".to_string(),
            "Sig.".to_string(),
        ];
        let mut sub_hdr = vec![
            Cell::Text(String::new()),
            Cell::Text("B".to_string()),
            Cell::Text("Std. Error".to_string()),
            Cell::Text("Beta".to_string()),
            Cell::Text(String::new()),
            Cell::Text(String::new()),
        ];
        if let Some(level) = stats.ci {
            let pct_label = if (level - level.round()).abs() < 1e-6 {
                format!("{}% Confidence Interval for B", level.round() as i64)
            } else {
                format!("{level}% Confidence Interval for B")
            };
            cols.push(pct_label);
            cols.push(String::new());
            sub_hdr.push(Cell::Text("Lower Bound".to_string()));
            sub_hdr.push(Cell::Text("Upper Bound".to_string()));
        }
        if stats.tol {
            cols.push("Collinearity Statistics".to_string());
            cols.push(String::new());
            sub_hdr.push(Cell::Text("Tolerance".to_string()));
            sub_hdr.push(Cell::Text("VIF".to_string()));
        }

        let t_crit_ci = stats.ci.map(|lvl| t_crit(1.0 - lvl / 100.0, df_res));

        let mut t = Table::new(format!("Coefficients ({dep_label})"), cols);
        t.rows.push(sub_hdr);

        if !origin {
            let mut row = vec![
                Cell::Text("(Constant)".to_string()),
                Cell::Text(fmt_f(betas[0], dec)),
                Cell::Text(fmt_f(se_b[0], dec)),
                Cell::Text(String::new()),
                Cell::Text(fmt_f(t_b[0], dec)),
                Cell::Text(fmt_f(sig_b[0], 3)),
            ];
            if let Some(tc) = t_crit_ci {
                row.push(Cell::Text(fmt_f(betas[0] - tc * se_b[0], dec)));
                row.push(Cell::Text(fmt_f(betas[0] + tc * se_b[0], dec)));
            }
            if stats.tol {
                row.push(Cell::Text(String::new()));
                row.push(Cell::Text(String::new()));
            }
            t.rows.push(row);
        }

        let offset = if origin { 0 } else { 1 };
        for (pi_pos, &pi) in preds.iter().enumerate() {
            let j = pi_pos + offset;
            let std_beta = if y_sd > 0.0 {
                betas[j] * x_sds[pi_pos] / y_sd
            } else {
                0.0
            };
            let label = display_label(&rt.data().dict.vars[pi]);
            let mut row = vec![
                Cell::Text(label),
                Cell::Text(fmt_f(betas[j], dec)),
                Cell::Text(fmt_f(se_b[j], dec)),
                Cell::Text(fmt_f(std_beta, dec)),
                Cell::Text(fmt_f(t_b[j], dec)),
                Cell::Text(fmt_f(sig_b[j], 3)),
            ];
            if let Some(tc) = t_crit_ci {
                row.push(Cell::Text(fmt_f(betas[j] - tc * se_b[j], dec)));
                row.push(Cell::Text(fmt_f(betas[j] + tc * se_b[j], dec)));
            }
            if stats.tol {
                let tol = tolerances[pi_pos];
                let vif = if tol > 0.0 { 1.0 / tol } else { f64::NAN };
                row.push(Cell::Text(fmt_f(tol, dec)));
                row.push(Cell::Text(fmt_f(vif, dec)));
            }
            t.rows.push(row);
        }

        rt.session.emit(OutputItem::Table(t));
    }

    // 4. Coefficient Correlations (BCOV)
    if stats.bcov {
        let offset = if origin { 0 } else { 1 };
        let pred_labels: Vec<String> = preds
            .iter()
            .map(|&pi| display_label(&rt.data().dict.vars[pi]))
            .collect();
        let mut cols = vec![String::new(), String::new()];
        cols.extend(pred_labels.iter().cloned());
        let mut t = Table::new(format!("Coefficient Correlations ({dep_label})"), cols);
        for (i, label) in pred_labels.iter().enumerate() {
            let mut row = Vec::with_capacity(p + 2);
            row.push(Cell::Text(if i == 0 {
                "Covariances".to_string()
            } else {
                String::new()
            }));
            row.push(Cell::Text(label.clone()));
            for j in 0..p {
                let cov = mse * xtx_inv[i + offset][j + offset];
                row.push(Cell::Text(fmt_f(cov, dec)));
            }
            t.rows.push(row);
        }
        rt.session.emit(OutputItem::Table(t));
    }

    // 5. /SAVE=RESID PRED (PSPP appends RES1 first, then PRED1, formatted F8.2).
    if has_save {
        let mut pred_col: Vec<f64> = Vec::with_capacity(n_cases);
        let mut resid_col: Vec<f64> = Vec::with_capacity(n_cases);
        let offset = if origin { 0 } else { 1 };
        for case in 0..n_cases {
            let mut yhat = if origin { 0.0 } else { betas[0] };
            let mut x_ok = true;
            for (pi_pos, &pi) in preds.iter().enumerate() {
                match rt.data().value(pi, case) {
                    Some(Value::Num(v))
                        if v.is_finite() && !rt.data().dict.vars[pi].missing.is_missing_num(v) =>
                    {
                        yhat += betas[pi_pos + offset] * v;
                    }
                    _ => {
                        x_ok = false;
                        break;
                    }
                }
            }
            if x_ok {
                pred_col.push(yhat);
                let res = match rt.data().value(dep, case) {
                    Some(Value::Num(y))
                        if y.is_finite() && !rt.data().dict.vars[dep].missing.is_missing_num(y) =>
                    {
                        y - yhat
                    }
                    _ => f64::NAN,
                };
                resid_col.push(res);
            } else {
                pred_col.push(f64::NAN);
                resid_col.push(f64::NAN);
            }
        }
        if save_resid {
            let name = next_save_name(rt, "RES");
            append_saved_var(rt, name, resid_col);
        }
        if save_pred {
            let name = next_save_name(rt, "PRED");
            append_saved_var(rt, name, pred_col);
        }
    }

    Ok(())
}

fn display_label(var: &Variable) -> String {
    if !var.label.is_empty() {
        var.label.clone()
    } else {
        var.name.clone()
    }
}

fn next_save_name(rt: &Runtime, prefix: &str) -> String {
    let mut n = 1usize;
    loop {
        let cand = format!("{prefix}{n}");
        if rt.data().dict.by_name(&cand).is_none() {
            return cand;
        }
        n += 1;
    }
}

fn append_saved_var(rt: &mut Runtime, name: String, values: Vec<f64>) {
    let mut var = Variable::new(name, VarType::Numeric);
    let fmt = Format::f8_2();
    var.print_format = fmt;
    var.write_format = fmt;
    var.measure = Measure::Scale;
    var.alignment = Alignment::Right;
    let ds = rt.data_mut();
    ds.dict.vars.push(var);
    ds.columns.push(Column {
        values: ColumnValues::Num(values),
    });
}

fn emit_save_filter_warning(rt: &mut Runtime, cmd: &Command) {
    let msg = "REGRESSION: REGRESSION with SAVE ignores FILTER.  All cases will be processed.";
    if let Some(src_line) = rt.source_lines.get(cmd.line.saturating_sub(1) as usize)
        && let Some(pos) = src_line.to_ascii_lowercase().find("save")
    {
        let rest = &src_line[pos..];
        let rel_end = rest
            .find('/')
            .or_else(|| rest.find('.'))
            .unwrap_or(rest.len());
        let trimmed_len = rest[..rel_end].trim_end().len();
        let col_start = pos + 1;
        let col_end = pos + trimmed_len.max(1);
        rt.emit_diag_span(cmd.line, col_start, col_end, "warning", msg);
    } else {
        rt.emit_diag(cmd.line, "warning", msg);
    }
}

/// Fit weighted OLS via normal equations with centering (for intercept) or uncentered (`/ORIGIN`).
/// Returns `(betas, (X^T W X)^-1, ssr, sse, sst, y_sd, x_sds)`.
#[allow(clippy::type_complexity)]
fn fit_ols(
    x_rows: &[Vec<f64>],
    y_vals: &[f64],
    w_vals: &[f64],
    origin: bool,
    n_obs: f64,
) -> Result<(Vec<f64>, Vec<Vec<f64>>, f64, f64, f64, f64, Vec<f64>)> {
    let n = x_rows.len();
    let p = x_rows[0].len();

    if origin {
        // Uncentered design matrix X (n x p)
        let mut xtx = vec![vec![0.0; p]; p];
        let mut xty = vec![0.0; p];
        let mut sst = 0.0;
        let mut x_sq = vec![0.0; p];
        for i in 0..n {
            let w = w_vals[i];
            let y = y_vals[i];
            sst += w * y * y;
            for a in 0..p {
                let xa = x_rows[i][a];
                x_sq[a] += w * xa * xa;
                xty[a] += w * xa * y;
                for b in 0..p {
                    xtx[a][b] += w * xa * x_rows[i][b];
                }
            }
        }
        let inv = invert_matrix(&xtx)
            .ok_or_else(|| Error::semantic("REGRESSION: singular design matrix".to_string()))?;
        let mut betas = vec![0.0; p];
        for a in 0..p {
            for b in 0..p {
                betas[a] += inv[a][b] * xty[b];
            }
        }
        let mut sse = 0.0;
        for i in 0..n {
            let mut yhat = 0.0;
            for a in 0..p {
                yhat += betas[a] * x_rows[i][a];
            }
            let e = y_vals[i] - yhat;
            sse += w_vals[i] * e * e;
        }
        let ssr = (sst - sse).max(0.0);
        let y_sd = (sst / n_obs).sqrt();
        let x_sds: Vec<f64> = x_sq.iter().map(|&s| (s / n_obs).sqrt()).collect();
        return Ok((betas, inv, ssr, sse, sst, y_sd, x_sds));
    }

    // Intercept model: center X and y first for numerical stability (QR-grade accuracy on large N).
    let mut y_mean = 0.0;
    let mut x_means = vec![0.0; p];
    for i in 0..n {
        let w = w_vals[i];
        y_mean += w * y_vals[i];
        for a in 0..p {
            x_means[a] += w * x_rows[i][a];
        }
    }
    y_mean /= n_obs;
    for m in &mut x_means {
        *m /= n_obs;
    }

    let mut sxx = vec![vec![0.0; p]; p];
    let mut sxy = vec![0.0; p];
    let mut sst = 0.0;
    for i in 0..n {
        let w = w_vals[i];
        let dy = y_vals[i] - y_mean;
        sst += w * dy * dy;
        for a in 0..p {
            let da = x_rows[i][a] - x_means[a];
            sxy[a] += w * da * dy;
            for b in 0..p {
                sxx[a][b] += w * da * (x_rows[i][b] - x_means[b]);
            }
        }
    }

    let sxx_inv = invert_matrix(&sxx)
        .ok_or_else(|| Error::semantic("REGRESSION: singular design matrix".to_string()))?;
    let mut slope = vec![0.0; p];
    for a in 0..p {
        for b in 0..p {
            slope[a] += sxx_inv[a][b] * sxy[b];
        }
    }
    let mut b0 = y_mean;
    for a in 0..p {
        b0 -= slope[a] * x_means[a];
    }

    let mut betas = Vec::with_capacity(p + 1);
    betas.push(b0);
    betas.extend_from_slice(&slope);

    // Reconstruct full (p+1) x (p+1) inverse of X^T W X from centered Sxx^-1:
    // Var(b0)/mse = 1/n + x_bar^T Sxx^-1 x_bar, Cov(b0, b)/mse = -Sxx^-1 x_bar, Cov(b)/mse = Sxx^-1.
    let mut inv_full = vec![vec![0.0; p + 1]; p + 1];
    let mut sxx_inv_xbar = vec![0.0; p];
    for a in 0..p {
        for b in 0..p {
            sxx_inv_xbar[a] += sxx_inv[a][b] * x_means[b];
        }
    }
    let mut quad = 0.0;
    for a in 0..p {
        quad += x_means[a] * sxx_inv_xbar[a];
    }
    inv_full[0][0] = 1.0 / n_obs + quad;
    for a in 0..p {
        inv_full[0][a + 1] = -sxx_inv_xbar[a];
        inv_full[a + 1][0] = -sxx_inv_xbar[a];
        for b in 0..p {
            inv_full[a + 1][b + 1] = sxx_inv[a][b];
        }
    }

    let mut sse = 0.0;
    for i in 0..n {
        let mut yhat = b0;
        for a in 0..p {
            yhat += slope[a] * x_rows[i][a];
        }
        let e = y_vals[i] - yhat;
        sse += w_vals[i] * e * e;
    }
    let ssr = (sst - sse).max(0.0);
    let y_sd = (sst / (n_obs - 1.0)).sqrt();
    let x_sds: Vec<f64> = (0..p).map(|a| (sxx[a][a] / (n_obs - 1.0)).sqrt()).collect();

    Ok((betas, inv_full, ssr, sse, sst, y_sd, x_sds))
}

fn invert_matrix(a: &[Vec<f64>]) -> Option<Vec<Vec<f64>>> {
    let n = a.len();
    let mut aug = vec![vec![0.0; 2 * n]; n];
    for i in 0..n {
        for j in 0..n {
            aug[i][j] = a[i][j];
        }
        aug[i][n + i] = 1.0;
    }
    for col in 0..n {
        let mut piv = col;
        let mut best = aug[col][col].abs();
        for r in (col + 1)..n {
            if aug[r][col].abs() > best {
                best = aug[r][col].abs();
                piv = r;
            }
        }
        if best < 1e-15 {
            return None;
        }
        if piv != col {
            aug.swap(piv, col);
        }
        let diag = aug[col][col];
        for c in 0..(2 * n) {
            aug[col][c] /= diag;
        }
        for r in 0..n {
            if r != col {
                let f = aug[r][col];
                if f != 0.0 {
                    for c in 0..(2 * n) {
                        aug[r][c] -= f * aug[col][c];
                    }
                }
            }
        }
    }
    Some(aug.into_iter().map(|row| row[n..].to_vec()).collect())
}

fn f_sf(f: f64, d1: f64, d2: f64) -> f64 {
    if f <= 0.0 {
        return 1.0;
    }
    let x = d2 / (d2 + d1 * f);
    reg_incomplete_beta(0.5 * d2, 0.5 * d1, x)
}

pub(crate) fn t_two_tail(t: f64, df: f64) -> f64 {
    if df <= 0.0 {
        return f64::NAN;
    }
    let x = df / (df + t * t);
    reg_incomplete_beta(0.5 * df, 0.5, x)
}

fn t_crit(alpha_two_tail: f64, df: f64) -> f64 {
    let target = alpha_two_tail.clamp(1e-12, 1.0 - 1e-12);
    let mut lo = 0.0;
    let mut hi = 1.0;
    while t_two_tail(hi, df) > target && hi < 1e6 {
        hi *= 2.0;
    }
    for _ in 0..80 {
        let mid = 0.5 * (lo + hi);
        if t_two_tail(mid, df) > target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

fn reg_incomplete_beta(a: f64, b: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let bt = (ln_gamma(a + b) - ln_gamma(a) - ln_gamma(b) + a * x.ln() + b * (1.0 - x).ln()).exp();
    if x < (a + 1.0) / (a + b + 2.0) {
        (bt * betacf(a, b, x) / a).clamp(0.0, 1.0)
    } else {
        (1.0 - bt * betacf(b, a, 1.0 - x) / b).clamp(0.0, 1.0)
    }
}

fn betacf(a: f64, b: f64, x: f64) -> f64 {
    const FPMIN: f64 = 1e-30;
    let qab = a + b;
    let qap = a + 1.0;
    let qam = a - 1.0;
    let mut c = 1.0;
    let mut d = 1.0 - qab * x / qap;
    if d.abs() < FPMIN {
        d = FPMIN;
    }
    d = 1.0 / d;
    let mut h = d;
    for m in 1..=200 {
        let mf = m as f64;
        let m2 = 2.0 * mf;
        let aa = mf * (b - mf) * x / ((qam + m2) * (a + m2));
        d = 1.0 + aa * d;
        if d.abs() < FPMIN {
            d = FPMIN;
        }
        c = 1.0 + aa / c;
        if c.abs() < FPMIN {
            c = FPMIN;
        }
        d = 1.0 / d;
        h *= d * c;
        let aa = -(a + mf) * (qab + mf) * x / ((a + m2) * (qap + m2));
        d = 1.0 + aa * d;
        if d.abs() < FPMIN {
            d = FPMIN;
        }
        c = 1.0 + aa / c;
        if c.abs() < FPMIN {
            c = FPMIN;
        }
        d = 1.0 / d;
        let del = d * c;
        h *= del;
        if (del - 1.0).abs() < 1e-14 {
            break;
        }
    }
    h
}

fn ln_gamma(z: f64) -> f64 {
    const COEFFS: [f64; 9] = [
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
    let mut x = COEFFS[0];
    for (i, &c) in COEFFS.iter().enumerate().skip(1) {
        x += c / (z + i as f64);
    }
    let t = z + 7.5;
    0.5 * (2.0 * std::f64::consts::PI).ln() + (z + 0.5) * t.ln() - t + x.ln()
}
