//! REGRESSION: OLS with ANOVA, model summary and Durbin-Watson.

use stubhead_core::{Cell, Command, Error, OutputItem, Result, Session, Table};

use crate::data::{
    self, case_usable, case_weight, count_cell, include_user_missing, num_cell, parse_subcommands,
    words_as_vars,
};
use crate::dist;

fn invert(mut a: Vec<Vec<f64>>) -> Option<Vec<Vec<f64>>> {
    let n = a.len();
    let mut inv = vec![vec![0.0; n]; n];
    for (i, row) in inv.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    for col in 0..n {
        let mut pivot = col;
        for row in col + 1..n {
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

fn build(
    ds: &stubhead_core::Dataset,
    command: &Command,
    include_missing: bool,
) -> Result<Vec<Table>> {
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

    let mut out = Vec::new();
    for dep in deps.drain(..) {
        regression(&mut out, ds, dep, &predictors, include_missing, origin)?;
    }
    Ok(out)
}

fn regression(
    out: &mut Vec<Table>,
    ds: &stubhead_core::Dataset,
    dep: usize,
    predictors: &[usize],
    include_missing: bool,
    origin: bool,
) -> Result<()> {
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

    // Weighted normal equations.
    let p = predictors.len() + if origin { 0 } else { 1 };
    let mut xtx = vec![vec![0.0; p]; p];
    let mut xty = vec![0.0; p];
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
        for i in 0..p {
            for j in 0..p {
                xtx[i][j] += w * x[i] * x[j];
            }
            xty[i] += w * x[i] * y;
        }
        rows.push(x);
        weights.push(w);
        ys.push(y);
    }
    let inv = invert(xtx)
        .ok_or_else(|| Error::semantic("REGRESSION: predictors are collinear or constant"))?;
    let beta: Vec<f64> = (0..p)
        .map(|i| (0..p).map(|j| inv[i][j] * xty[j]).sum())
        .collect();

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
    let adj = if df_resid > 0.0 {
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

    let dep_name = ds.dict.vars[dep].name.clone();
    let mut summary = Table::new(
        format!("Model Summary ({dep_name})"),
        vec![
            "R".into(),
            "R Square".into(),
            "Adjusted R Square".into(),
            "Std. Error of the Estimate".into(),
            "Durbin-Watson".into(),
        ],
    );
    summary.push_row(vec![
        num_cell(r2.max(0.0).sqrt(), 3),
        num_cell(r2, 3),
        num_cell(adj, 3),
        num_cell(mse.sqrt(), 3),
        num_cell(dw, 3),
    ]);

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
        num_cell(ssr, 3),
        count_cell(df_model),
        num_cell(
            if df_model > 0.0 {
                ssr / df_model
            } else {
                f64::NAN
            },
            3,
        ),
        num_cell(f, 3),
        num_cell(dist::f_sf(f, df_model, df_resid), 3),
    ]);
    anova.push_row(vec![
        Cell::Text("Residual".into()),
        num_cell(sse, 3),
        count_cell(df_resid),
        num_cell(mse, 3),
        Cell::Empty,
        Cell::Empty,
    ]);
    anova.push_row(vec![
        Cell::Text("Total".into()),
        num_cell(sst, 3),
        count_cell(df_total),
        Cell::Empty,
        Cell::Empty,
        Cell::Empty,
    ]);

    let mut coefficients = Table::new(
        format!("Coefficients ({dep_name})"),
        vec![
            "".into(),
            "B".into(),
            "Std. Error".into(),
            "Beta".into(),
            "t".into(),
            "Sig.".into(),
        ],
    );
    let sd_y = (sst / df_total).sqrt();
    if !origin {
        let se = (inv[0][0] * mse).max(0.0).sqrt();
        let t = beta[0] / se;
        coefficients.push_row(vec![
            Cell::Text("(Constant)".into()),
            num_cell(beta[0], 3),
            num_cell(se, 3),
            Cell::Empty,
            num_cell(t, 3),
            num_cell(dist::t_two_tail(t, df_resid), 3),
        ]);
    }
    for (k, &pred) in predictors.iter().enumerate() {
        let x_idx = if origin { k } else { k + 1 };
        // Standardised beta uses the predictor's sample SD.
        let xcol = &pred_cols[k];
        let mean_x: f64 = cases
            .iter()
            .zip(&weights)
            .map(|(&c, &w)| w * xcol[c])
            .sum::<f64>()
            / n;
        let var_x: f64 = cases
            .iter()
            .zip(&weights)
            .map(|(&c, &w)| w * (xcol[c] - mean_x).powi(2))
            .sum::<f64>()
            / df_total;
        let beta_std = beta[x_idx] * var_x.sqrt() / sd_y;
        let se = (inv[x_idx][x_idx] * mse).max(0.0).sqrt();
        let t = beta[x_idx] / se;
        coefficients.push_row(vec![
            Cell::Text(ds.dict.vars[pred].name.clone()),
            num_cell(beta[x_idx], 3),
            num_cell(se, 3),
            num_cell(beta_std, 3),
            num_cell(t, 3),
            num_cell(dist::t_two_tail(t, df_resid), 3),
        ]);
    }

    out.push(summary);
    out.push(anova);
    out.push(coefficients);
    Ok(())
}
