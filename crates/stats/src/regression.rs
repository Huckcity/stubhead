//! REGRESSION: weighted OLS via Householder QR with Model Summary, ANOVA,
//! Coefficients (CI, Tolerance/VIF), Coefficient Covariances, Durbin-Watson,
//! and `/SAVE=RESID PRED`.

use stubhead_core::{
    Cell, Column, ColumnValues, Command, Dataset, Error, Format, FormatKind, Measure, OutputItem,
    Result, Session, Table, Token, TokenKind, VarType, Variable,
};

use crate::data::{
    self, case_usable, case_weight, count_cell, include_user_missing, num_cell, parse_subcommands,
    var_decimals, words_as_vars,
};
use crate::dist;

/// Weighted OLS via Householder QR decomposition.
/// Returns `(beta, (X'WX)^{-1})`.
fn solve_weighted_qr(
    rows: &[Vec<f64>],
    ys: &[f64],
    weights: &[f64],
) -> Option<(Vec<f64>, Vec<Vec<f64>>)> {
    let n = rows.len();
    let p = rows.first()?.len();
    if n < p || p == 0 {
        return None;
    }

    // Build scaled matrix A (column-major for cache locality) and scaled rhs b.
    let mut a = vec![vec![0.0; n]; p];
    let mut b = vec![0.0; n];
    for i in 0..n {
        let sw = weights[i].sqrt();
        b[i] = sw * ys[i];
        for j in 0..p {
            a[j][i] = sw * rows[i][j];
        }
    }

    // Householder reflections.
    for k in 0..p {
        let norm_sq: f64 = a[k][k..n].iter().map(|x| x * x).sum();
        let norm = norm_sq.sqrt();
        if norm == 0.0 || !norm.is_finite() {
            return None;
        }
        let sign = if a[k][k] >= 0.0 { 1.0 } else { -1.0 };
        let u0 = a[k][k] + sign * norm;
        let mut v = vec![0.0; n - k];
        v[0] = u0;
        v[1..(n - k)].copy_from_slice(&a[k][(k + 1)..n]);
        let v_norm_sq: f64 = v.iter().map(|x| x * x).sum();
        if v_norm_sq <= 0.0 {
            return None;
        }
        let tau = 2.0 / v_norm_sq;

        // Set column k directly.
        a[k][k] = -sign * norm;
        a[k][(k + 1)..n].fill(0.0);

        // Apply reflection to remaining columns.
        for col in a.iter_mut().skip(k + 1) {
            let dot: f64 = v.iter().zip(&col[k..n]).map(|(vi, ai)| vi * ai).sum();
            let scale = tau * dot;
            for (ai, vi) in col[k..n].iter_mut().zip(&v) {
                *ai -= scale * vi;
            }
        }

        // Apply reflection to b.
        let dot_b: f64 = v.iter().zip(&b[k..n]).map(|(vi, bi)| vi * bi).sum();
        let scale_b = tau * dot_b;
        for (bi, vi) in b[k..n].iter_mut().zip(&v) {
            *bi -= scale_b * vi;
        }
    }

    // Check numerical rank via diagonal of R.
    let max_diag = a
        .iter()
        .enumerate()
        .map(|(k, col)| col[k].abs())
        .fold(0.0f64, f64::max);
    if max_diag == 0.0 {
        return None;
    }
    for (k, col) in a.iter().enumerate() {
        if col[k].abs() <= 1e-12 * max_diag {
            return None;
        }
    }

    // Back-substitution for beta: R * beta = b[0..p].
    let mut beta = vec![0.0; p];
    for k in (0..p).rev() {
        let mut s = b[k];
        for j in (k + 1)..p {
            s -= a[j][k] * beta[j];
        }
        beta[k] = s / a[k][k];
    }

    // Compute R^{-1} (upper triangular) so (X'WX)^{-1} = R^{-1} (R^{-1})^T.
    let mut r_inv = vec![vec![0.0; p]; p];
    for j in 0..p {
        r_inv[j][j] = 1.0 / a[j][j];
        for i in (0..j).rev() {
            let mut s = 0.0;
            for k in (i + 1)..=j {
                s += a[k][i] * r_inv[k][j];
            }
            r_inv[i][j] = -s / a[i][i];
        }
    }
    let mut inv = vec![vec![0.0; p]; p];
    for i in 0..p {
        for j in i..p {
            let mut s = 0.0;
            for k in j..p {
                s += r_inv[i][k] * r_inv[j][k];
            }
            inv[i][j] = s;
            inv[j][i] = s;
        }
    }

    Some((beta, inv))
}

fn invert_square(mut a: Vec<Vec<f64>>) -> Option<Vec<Vec<f64>>> {
    let n = a.len();
    let mut inv = vec![vec![0.0; n]; n];
    for (i, row) in inv.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    for col in 0..n {
        let mut pivot = col;
        for row in (col + 1)..n {
            if a[row][col].abs() > a[pivot][col].abs() {
                pivot = row;
            }
        }
        if a[pivot][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, pivot);
        inv.swap(col, pivot);
        let scale = a[col][col];
        for j in 0..n {
            a[col][j] /= scale;
            inv[col][j] /= scale;
        }
        for row in 0..n {
            if row == col {
                continue;
            }
            let factor = a[row][col];
            if factor == 0.0 {
                continue;
            }
            for j in 0..n {
                a[row][j] -= factor * a[col][j];
                inv[row][j] -= factor * inv[col][j];
            }
        }
    }
    Some(inv)
}

#[derive(Clone, Debug)]
struct RegStats {
    r: bool,
    anova: bool,
    coeff: bool,
    ci: Option<f64>,
    tol: bool,
    bcov: bool,
}

impl RegStats {
    fn defaults() -> Self {
        RegStats {
            r: true,
            anova: true,
            coeff: true,
            ci: None,
            tol: false,
            bcov: false,
        }
    }

    fn none() -> Self {
        RegStats {
            r: false,
            anova: false,
            coeff: false,
            ci: None,
            tol: false,
            bcov: false,
        }
    }

    fn all() -> Self {
        RegStats {
            r: true,
            anova: true,
            coeff: true,
            ci: Some(95.0),
            tol: true,
            bcov: true,
        }
    }
}

fn parse_statistics(tokens: &[Token]) -> RegStats {
    let mut out = RegStats::none();
    let mut any = false;
    let mut i = 0;
    while i < tokens.len() {
        if let Some(w) = tokens[i].word() {
            let up = w.to_ascii_uppercase();
            match up.as_str() {
                "DEFAULTS" | "DEFAULT" => {
                    out.r = true;
                    out.anova = true;
                    out.coeff = true;
                    any = true;
                }
                "ALL" => {
                    out = RegStats::all();
                    any = true;
                }
                "R" => {
                    out.r = true;
                    any = true;
                }
                "ANOVA" => {
                    out.anova = true;
                    any = true;
                }
                "COEFF" | "COEF" => {
                    out.coeff = true;
                    any = true;
                }
                "CI" => {
                    let mut level = 95.0;
                    if tokens
                        .get(i + 1)
                        .is_some_and(|t| matches!(t.kind, TokenKind::Punct('(')))
                        && let Some(Token {
                            kind: TokenKind::Number(v),
                            ..
                        }) = tokens.get(i + 2)
                    {
                        level = *v;
                        i += 3;
                        if tokens
                            .get(i)
                            .is_some_and(|t| matches!(t.kind, TokenKind::Punct(')')))
                        {
                            i += 1;
                        }
                        out.ci = Some(level);
                        any = true;
                        continue;
                    }
                    out.ci = Some(level);
                    any = true;
                }
                "TOL" | "TOLERANCE" | "COLLIN" => {
                    out.tol = true;
                    any = true;
                }
                "BCOV" => {
                    out.bcov = true;
                    any = true;
                }
                _ => {}
            }
        }
        i += 1;
    }
    if !any { RegStats::defaults() } else { out }
}

#[derive(Default)]
struct SavedCols {
    resid: Option<Vec<f64>>,
    pred: Option<Vec<f64>>,
}

fn next_saved_name(ds: &Dataset, prefix: &str) -> String {
    let mut k = 1usize;
    loop {
        let name = format!("{prefix}{k}");
        if ds.dict.by_name(&name).is_none() {
            return name;
        }
        k += 1;
    }
}

fn append_saved_column(ds: &mut Dataset, prefix: &str, values: Vec<f64>) {
    let name = next_saved_name(ds, prefix);
    let mut var = Variable::new(name, VarType::Numeric);
    var.measure = Measure::Scale;
    var.print_format = Format {
        kind: FormatKind::F,
        width: 8,
        decimals: 2,
    };
    var.write_format = var.print_format;
    ds.dict.vars.push(var);
    ds.columns.push(Column {
        values: ColumnValues::Num(values),
    });
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let (tables, saved) = {
        let ds = session.active();
        build(ds, command, include_missing)?
    };
    for table in tables {
        session.emit(OutputItem::Table(table));
    }
    for s in saved {
        if let Some(vals) = s.resid {
            append_saved_column(session.active_mut(), "RES", vals);
        }
        if let Some(vals) = s.pred {
            append_saved_column(session.active_mut(), "PRED", vals);
        }
    }
    Ok(())
}

fn build(
    ds: &Dataset,
    command: &Command,
    include_missing: bool,
) -> Result<(Vec<Table>, Vec<SavedCols>)> {
    let subs = parse_subcommands(&command.tokens);

    let mut listed = words_as_vars(ds, &subs.body);
    if let Some(tokens) = subs.get("VARIABLES") {
        for idx in words_as_vars(ds, tokens) {
            if !listed.contains(&idx) {
                listed.push(idx);
            }
        }
    }
    let dependent_tokens = subs
        .get("DEPENDENT")
        .or_else(|| subs.get("DEP"))
        .map(|t| t.to_vec())
        .unwrap_or_default();
    let mut deps = words_as_vars(ds, &dependent_tokens);
    if deps.is_empty() {
        return Err(Error::semantic("REGRESSION: /DEPENDENT variable required"));
    }
    let mut predictors = subs
        .get("METHOD")
        .map(|t| words_as_vars(ds, t))
        .unwrap_or_default();
    predictors.retain(|p| !deps.contains(p));
    if predictors.is_empty() {
        predictors = listed
            .iter()
            .copied()
            .filter(|p| !deps.contains(p))
            .collect();
    }
    if predictors.is_empty() {
        return Err(Error::semantic("REGRESSION: no predictor variables"));
    }
    let origin = subs.has("ORIGIN");
    let stats = subs
        .get("STATISTICS")
        .map(parse_statistics)
        .unwrap_or_else(RegStats::defaults);
    let want_durbin = subs
        .get("RESIDUALS")
        .is_some_and(|t| data::has_word(t, "DURBIN"));
    let save_resid = subs.get("SAVE").is_some_and(|t| data::has_word(t, "RESID"));
    let save_pred = subs.get("SAVE").is_some_and(|t| data::has_word(t, "PRED"));

    let mut out = Vec::new();
    let mut saved = Vec::new();
    for dep in deps.drain(..) {
        let s = regression(
            &mut out,
            ds,
            dep,
            &predictors,
            include_missing,
            origin,
            &stats,
            want_durbin,
            save_resid,
            save_pred,
        )?;
        saved.push(s);
    }
    Ok((out, saved))
}

#[allow(clippy::too_many_arguments)]
fn regression(
    out: &mut Vec<Table>,
    ds: &Dataset,
    dep: usize,
    predictors: &[usize],
    include_missing: bool,
    origin: bool,
    stats: &RegStats,
    want_durbin: bool,
    save_resid: bool,
    save_pred: bool,
) -> Result<SavedCols> {
    let dep_col = data::num_column(ds, dep)
        .ok_or_else(|| Error::semantic("REGRESSION: dependent variable must be numeric"))?
        .to_vec();
    let pred_cols: Vec<Vec<f64>> = predictors
        .iter()
        .map(|&p| {
            data::num_column(ds, p)
                .map(|c| c.to_vec())
                .ok_or_else(|| Error::semantic("REGRESSION: predictors must be numeric"))
        })
        .collect::<Result<Vec<_>>>()?;

    let cases: Vec<usize> = (0..ds.n_cases())
        .filter(|&c| {
            case_usable(ds, dep, c, include_missing)
                && predictors
                    .iter()
                    .all(|&p| case_usable(ds, p, c, include_missing))
                && case_weight(ds, c) > 0.0
        })
        .collect();
    if cases.is_empty() {
        return Err(Error::semantic("REGRESSION: no valid cases"));
    }

    let p = predictors.len() + if origin { 0 } else { 1 };
    let mut weights = Vec::with_capacity(cases.len());
    let mut ys = Vec::with_capacity(cases.len());
    let mut rows: Vec<Vec<f64>> = Vec::with_capacity(cases.len());
    for &case in &cases {
        let w = case_weight(ds, case);
        let y = dep_col[case];
        let mut x = Vec::with_capacity(p);
        if !origin {
            x.push(1.0);
        }
        for col in &pred_cols {
            x.push(col[case]);
        }
        rows.push(x);
        weights.push(w);
        ys.push(y);
    }

    let (beta, inv) = solve_weighted_qr(&rows, &ys, &weights)
        .ok_or_else(|| Error::semantic("REGRESSION: predictors are collinear or constant"))?;

    let n: f64 = weights.iter().sum();
    let df_resid = n - p as f64;
    let df_model = if origin { p as f64 } else { (p - 1) as f64 };
    let df_total = if origin { n } else { n - 1.0 };

    let fitted: Vec<f64> = rows
        .iter()
        .map(|x| x.iter().zip(&beta).map(|(a, b)| a * b).sum())
        .collect();
    let residuals: Vec<f64> = ys.iter().zip(&fitted).map(|(y, f)| y - f).collect();
    let sse: f64 = residuals.iter().zip(&weights).map(|(r, w)| w * r * r).sum();
    let ybar = if origin {
        0.0
    } else {
        ys.iter().zip(&weights).map(|(y, w)| y * w).sum::<f64>() / n
    };
    let sst: f64 = ys
        .iter()
        .zip(&weights)
        .map(|(y, w)| w * (y - ybar) * (y - ybar))
        .sum();
    let ssr = (sst - sse).max(0.0);
    let mse = if df_resid > 0.0 {
        sse / df_resid
    } else {
        f64::NAN
    };
    let r2 = if sst > 0.0 { 1.0 - sse / sst } else { f64::NAN };
    let adj = if origin {
        if df_resid > 1.0 {
            1.0 - (1.0 - r2) * (n - 1.0) / (df_resid - 1.0)
        } else {
            f64::NAN
        }
    } else if df_resid > 0.0 {
        1.0 - (1.0 - r2) * df_total / df_resid
    } else {
        f64::NAN
    };
    let f = if df_model > 0.0 && mse > 0.0 {
        (ssr / df_model) / mse
    } else {
        f64::NAN
    };
    let dw = {
        let mut num = 0.0;
        let mut den = 0.0;
        for (i, r) in residuals.iter().enumerate() {
            den += r * r;
            if i > 0 {
                num += (r - residuals[i - 1]).powi(2);
            }
        }
        if den > 0.0 { num / den } else { f64::NAN }
    };

    // Display precision: follow dependent variable's format decimals when >= 2
    // (so F8.2 -> 2, F10.3/F22.3/F8.3 -> 3, F10.4 -> 4), defaulting to 3 for F*.0/F*.1.
    let raw_dec = var_decimals(ds, dep);
    let dec = if raw_dec >= 2 { raw_dec } else { 3 };
    let dep_name = ds.dict.vars[dep].name.clone();

    if stats.r {
        let mut headers = vec![
            "R".into(),
            "R Square".into(),
            "Adjusted R Square".into(),
            "Std. Error of the Estimate".into(),
        ];
        let mut row = vec![
            num_cell(r2.max(0.0).sqrt(), dec),
            num_cell(r2, dec),
            num_cell(adj, dec),
            num_cell(mse.sqrt(), dec),
        ];
        if want_durbin {
            headers.push("Durbin-Watson".into());
            row.push(num_cell(dw, dec));
        }
        let mut summary = Table::new(format!("Model Summary ({dep_name})"), headers);
        summary.push_row(row);
        out.push(summary);
    }

    if stats.anova {
        let mut anova = Table::new(
            format!("ANOVA ({dep_name})"),
            vec![
                "".into(),
                "Sum of Squares".into(),
                "df".into(),
                "Mean Square".into(),
                "F".into(),
                "Sig.".into(),
            ],
        );
        anova.push_row(vec![
            Cell::Text("Regression".into()),
            num_cell(ssr, dec),
            count_cell(df_model),
            num_cell(
                if df_model > 0.0 {
                    ssr / df_model
                } else {
                    f64::NAN
                },
                dec,
            ),
            num_cell(f, dec),
            num_cell(dist::f_sf(f, df_model, df_resid), 3),
        ]);
        anova.push_row(vec![
            Cell::Text("Residual".into()),
            num_cell(sse, dec),
            count_cell(df_resid),
            num_cell(mse, dec),
            Cell::Empty,
            Cell::Empty,
        ]);
        anova.push_row(vec![
            Cell::Text("Total".into()),
            num_cell(sst, dec),
            count_cell(df_total),
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
        ]);
        out.push(anova);
    }

    if stats.coeff {
        // Compute Tolerance and VIF if requested.
        let tolerances: Vec<f64> = if stats.tol {
            let k_pred = predictors.len();
            if k_pred == 1 {
                vec![1.0]
            } else {
                let mut means = vec![0.0; k_pred];
                if !origin {
                    for (k, col) in pred_cols.iter().enumerate() {
                        means[k] = cases
                            .iter()
                            .zip(&weights)
                            .map(|(&c, &w)| w * col[c])
                            .sum::<f64>()
                            / n;
                    }
                }
                let mut sds = vec![0.0; k_pred];
                for (k, col) in pred_cols.iter().enumerate() {
                    let s2: f64 = cases
                        .iter()
                        .zip(&weights)
                        .map(|(&c, &w)| w * (col[c] - means[k]).powi(2))
                        .sum();
                    sds[k] = s2.sqrt();
                }
                let mut r_xx = vec![vec![0.0; k_pred]; k_pred];
                for i in 0..k_pred {
                    r_xx[i][i] = 1.0;
                    for j in (i + 1)..k_pred {
                        let cov: f64 = cases
                            .iter()
                            .zip(&weights)
                            .map(|(&c, &w)| {
                                w * (pred_cols[i][c] - means[i]) * (pred_cols[j][c] - means[j])
                            })
                            .sum();
                        let rij = if sds[i] > 0.0 && sds[j] > 0.0 {
                            cov / (sds[i] * sds[j])
                        } else {
                            0.0
                        };
                        r_xx[i][j] = rij;
                        r_xx[j][i] = rij;
                    }
                }
                if let Some(r_inv) = invert_square(r_xx) {
                    (0..k_pred)
                        .map(|k| {
                            if r_inv[k][k] > 0.0 {
                                1.0 / r_inv[k][k]
                            } else {
                                f64::NAN
                            }
                        })
                        .collect()
                } else {
                    vec![f64::NAN; k_pred]
                }
            }
        } else {
            Vec::new()
        };

        let mut col_titles = vec![
            "".into(),
            "Unstandardized Coefficients".into(),
            "".into(),
            "Standardized Coefficients".into(),
            "t".into(),
            "Sig.".into(),
        ];
        let mut sub_row = vec![
            Cell::Empty,
            Cell::Text("B".into()),
            Cell::Text("Std. Error".into()),
            Cell::Text("Beta".into()),
            Cell::Empty,
            Cell::Empty,
        ];
        if let Some(level) = stats.ci {
            let lbl = if (level - level.round()).abs() < 1e-9 {
                format!("{}% Confidence Interval for B", level.round() as i64)
            } else {
                format!("{level}% Confidence Interval for B")
            };
            col_titles.push(lbl);
            col_titles.push(String::new());
            sub_row.push(Cell::Text("Lower Bound".into()));
            sub_row.push(Cell::Text("Upper Bound".into()));
        }
        if stats.tol {
            col_titles.push("Collinearity Statistics".into());
            col_titles.push(String::new());
            sub_row.push(Cell::Text("Tolerance".into()));
            sub_row.push(Cell::Text("VIF".into()));
        }

        let mut coefficients = Table::new(format!("Coefficients ({dep_name})"), col_titles);
        coefficients.push_row(sub_row);

        let t_crit = stats.ci.map(|level| {
            let alpha = (1.0 - level / 100.0).clamp(1e-12, 1.0 - 1e-12);
            dist::t_quantile_two_tail(alpha, df_resid)
        });

        let sd_y = (sst / df_total).sqrt();
        if !origin {
            let se = (inv[0][0] * mse).max(0.0).sqrt();
            let t = beta[0] / se;
            let mut row = vec![
                Cell::Text("(Constant)".into()),
                num_cell(beta[0], dec),
                num_cell(se, dec),
                Cell::Empty,
                num_cell(t, dec),
                num_cell(dist::t_two_tail(t, df_resid), 3),
            ];
            if let Some(tc) = t_crit {
                row.push(num_cell(beta[0] - tc * se, dec));
                row.push(num_cell(beta[0] + tc * se, dec));
            }
            if stats.tol {
                row.push(Cell::Empty);
                row.push(Cell::Empty);
            }
            coefficients.push_row(row);
        }
        for (k, &pred) in predictors.iter().enumerate() {
            let x_idx = if origin { k } else { k + 1 };
            let xcol = &pred_cols[k];
            let mean_x: f64 = if origin {
                0.0
            } else {
                cases
                    .iter()
                    .zip(&weights)
                    .map(|(&c, &w)| w * xcol[c])
                    .sum::<f64>()
                    / n
            };
            let var_x: f64 = cases
                .iter()
                .zip(&weights)
                .map(|(&c, &w)| w * (xcol[c] - mean_x).powi(2))
                .sum::<f64>()
                / df_total;
            let beta_std = beta[x_idx] * var_x.sqrt() / sd_y;
            let se = (inv[x_idx][x_idx] * mse).max(0.0).sqrt();
            let t = beta[x_idx] / se;
            let mut row = vec![
                Cell::Text(ds.dict.vars[pred].name.clone()),
                num_cell(beta[x_idx], dec),
                num_cell(se, dec),
                num_cell(beta_std, dec),
                num_cell(t, dec),
                num_cell(dist::t_two_tail(t, df_resid), 3),
            ];
            if let Some(tc) = t_crit {
                row.push(num_cell(beta[x_idx] - tc * se, dec));
                row.push(num_cell(beta[x_idx] + tc * se, dec));
            }
            if stats.tol {
                let tol = tolerances[k];
                let vif = if tol > 0.0 { 1.0 / tol } else { f64::NAN };
                row.push(num_cell(tol, dec));
                row.push(num_cell(vif, dec));
            }
            coefficients.push_row(row);
        }
        out.push(coefficients);
    }

    if stats.bcov {
        let mut headers = vec!["".into(), "".into()];
        for &pred in predictors {
            headers.push(ds.dict.vars[pred].name.clone());
        }
        let mut bcov = Table::new(format!("Coefficient Correlations ({dep_name})"), headers);
        for (i, &pred_i) in predictors.iter().enumerate() {
            let xi = if origin { i } else { i + 1 };
            let mut row = vec![
                if i == 0 {
                    Cell::Text("Covariances".into())
                } else {
                    Cell::Empty
                },
                Cell::Text(ds.dict.vars[pred_i].name.clone()),
            ];
            for j in 0..predictors.len() {
                let xj = if origin { j } else { j + 1 };
                row.push(num_cell(inv[xi][xj] * mse, dec));
            }
            bcov.push_row(row);
        }
        out.push(bcov);
    }

    let mut saved = SavedCols::default();
    if save_resid || save_pred {
        let mut pred_vec = vec![f64::NAN; ds.n_cases()];
        let mut resid_vec = vec![f64::NAN; ds.n_cases()];
        for c in 0..ds.n_cases() {
            if predictors
                .iter()
                .all(|&p_idx| case_usable(ds, p_idx, c, include_missing))
            {
                let mut yhat = if origin { 0.0 } else { beta[0] };
                for (k, col) in pred_cols.iter().enumerate() {
                    let x_idx = if origin { k } else { k + 1 };
                    yhat += beta[x_idx] * col[c];
                }
                pred_vec[c] = yhat;
                if case_usable(ds, dep, c, include_missing) {
                    resid_vec[c] = dep_col[c] - yhat;
                }
            }
        }
        if save_resid {
            saved.resid = Some(resid_vec);
        }
        if save_pred {
            saved.pred = Some(pred_vec);
        }
    }

    Ok(saved)
}
