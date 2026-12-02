//! PARTIAL CORR: partial correlation matrix controlling for one or more
//! covariates, with two-tailed/one-tailed significance, degrees of freedom,
//! optional zero-order correlations, and optional descriptive statistics.

use stubhead_core::{Cell, Command, Dataset, Error, OutputItem, Result, Session, Table, Token};

use crate::data::{
    WMoments, case_usable, case_weight, count_cell, expand_var_list, has_word,
    include_user_missing, num_cell, num_column, parse_subcommands, var_display, words,
};
use crate::dist;
use crate::linalg::invert_matrix;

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

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<Table>> {
    // Strip optional leading `CORR` / `CORRELATIONS` token when dispatched via `"PARTIAL"`.
    let raw_tokens: &[Token] = if command
        .tokens
        .first()
        .is_some_and(|t| t.is_word("CORR") || t.is_word("CORRELATIONS"))
    {
        &command.tokens[1..]
    } else {
        &command.tokens
    };

    let subs = parse_subcommands(raw_tokens);

    let mut var_tokens: Vec<Token> =
        if let Some(t) = subs.get("VARIABLES").or_else(|| subs.get("VAR")) {
            t.to_vec()
        } else {
            subs.body.clone()
        };

    if var_tokens
        .first()
        .is_some_and(|t| t.is_word("VARIABLES") || t.is_word("VAR"))
    {
        var_tokens.remove(0);
        if var_tokens
            .first()
            .is_some_and(|t| matches!(t.kind, stubhead_core::TokenKind::Punct('=')))
        {
            var_tokens.remove(0);
        }
    }

    let by_pos = var_tokens
        .iter()
        .position(|t| t.is_word("BY"))
        .ok_or_else(|| {
            Error::semantic("PARTIAL CORR: expected 'VARIABLES = <vars> BY <control vars>'")
        })?;
    let lhs_tokens = &var_tokens[..by_pos];
    let ctrl_tokens = &var_tokens[by_pos + 1..];

    // Optional `v1 v2 WITH v3 v4` rectangular form on LHS.
    let (row_vars, col_vars) = if let Some(wp) = lhs_tokens.iter().position(|t| t.is_word("WITH")) {
        let r = expand_var_list(ds, &lhs_tokens[..wp]);
        let c = expand_var_list(ds, &lhs_tokens[wp + 1..]);
        (r, c)
    } else {
        let v = expand_var_list(ds, lhs_tokens);
        (v.clone(), v)
    };
    let controls = expand_var_list(ds, ctrl_tokens);

    if row_vars.is_empty() || col_vars.is_empty() {
        return Err(Error::semantic("PARTIAL CORR: no analysis variables named"));
    }
    if controls.is_empty() {
        return Err(Error::semantic(
            "PARTIAL CORR: at least one control variable required",
        ));
    }

    // Collect unique numeric variables: analysis union first, then controls.
    let mut analysis_all: Vec<usize> = Vec::new();
    for &v in row_vars.iter().chain(col_vars.iter()) {
        if num_column(ds, v).is_none() {
            return Err(Error::semantic(format!(
                "PARTIAL CORR: variable '{}' must be numeric",
                ds.dict.vars[v].name
            )));
        }
        if !analysis_all.contains(&v) {
            analysis_all.push(v);
        }
    }
    for &v in &controls {
        if num_column(ds, v).is_none() {
            return Err(Error::semantic(format!(
                "PARTIAL CORR: control variable '{}' must be numeric",
                ds.dict.vars[v].name
            )));
        }
    }

    let mut all_vars = analysis_all.clone();
    for &v in &controls {
        if !all_vars.contains(&v) {
            all_vars.push(v);
        }
    }

    let one_tailed = subs
        .get("SIGNIFICANCE")
        .or_else(|| subs.get("SIG"))
        .is_some_and(|t| has_word(t, "ONETAIL"));

    let mut want_desc = false;
    let mut want_zero_order = false;
    if let Some(toks) = subs.get("STATISTICS") {
        for w in words(toks) {
            match w.as_str() {
                "DESCRIPTIVES" | "DESC" => want_desc = true,
                "CORR" | "CORRELATIONS" => want_zero_order = true,
                "ALL" => {
                    want_desc = true;
                    want_zero_order = true;
                }
                _ => {}
            }
        }
    }

    // Listwise complete cases across all analysis + control variables.
    let cases: Vec<usize> = (0..ds.n_cases())
        .filter(|&c| {
            case_weight(ds, c) > 0.0
                && all_vars
                    .iter()
                    .all(|&v| case_usable(ds, v, c, include_missing))
        })
        .collect();
    if cases.len() < controls.len() + 2 {
        return Err(Error::semantic("PARTIAL CORR: insufficient valid cases"));
    }

    let m_total = all_vars.len();
    let cols: Vec<&[f64]> = all_vars
        .iter()
        .map(|&v| num_column(ds, v).expect("numeric"))
        .collect();
    let ws: Vec<f64> = cases.iter().map(|&c| case_weight(ds, c)).collect();
    let total_w: f64 = ws.iter().sum();

    let mut moments: Vec<WMoments> = Vec::with_capacity(m_total);
    for col in &cols {
        let mut m = WMoments::new();
        for (&c, &w) in cases.iter().zip(&ws) {
            m.add(col[c], w);
        }
        moments.push(m);
    }

    let means: Vec<f64> = moments.iter().map(|m| m.mean()).collect();
    let sds: Vec<f64> = moments.iter().map(|m| m.stddev()).collect();

    // Full zero-order correlation matrix over `all_vars`.
    let mut corr = vec![vec![0.0; m_total]; m_total];
    for i in 0..m_total {
        corr[i][i] = 1.0;
        for j in (i + 1)..m_total {
            let mut sxy = 0.0;
            for (&c, &w) in cases.iter().zip(&ws) {
                sxy += w * (cols[i][c] - means[i]) * (cols[j][c] - means[j]);
            }
            let denom = (total_w - 1.0) * sds[i] * sds[j];
            let r = if denom > 0.0 {
                (sxy / denom).clamp(-1.0, 1.0)
            } else {
                f64::NAN
            };
            corr[i][j] = r;
            corr[j][i] = r;
        }
    }

    // Partition indices into X (analysis_all) and Z (controls).
    let nx = analysis_all.len();
    let nz = controls.len();
    let x_pos: Vec<usize> = analysis_all
        .iter()
        .map(|v| all_vars.iter().position(|a| a == v).expect("in all_vars"))
        .collect();
    let z_pos: Vec<usize> = controls
        .iter()
        .map(|v| all_vars.iter().position(|a| a == v).expect("in all_vars"))
        .collect();

    let r_zz: Vec<Vec<f64>> = (0..nz)
        .map(|i| (0..nz).map(|j| corr[z_pos[i]][z_pos[j]]).collect())
        .collect();
    let r_zz_inv = invert_matrix(&r_zz)
        .ok_or_else(|| Error::semantic("PARTIAL CORR: control variables are collinear"))?;

    // Conditional covariance: S_{xx.z} = R_{xx} - R_{xz} R_{zz}^{-1} R_{zx}
    let mut r_xz_inv = vec![vec![0.0; nz]; nx];
    for i in 0..nx {
        for j in 0..nz {
            let mut s = 0.0;
            for k in 0..nz {
                s += corr[x_pos[i]][z_pos[k]] * r_zz_inv[k][j];
            }
            r_xz_inv[i][j] = s;
        }
    }
    let mut cond_cov = vec![vec![0.0; nx]; nx];
    for i in 0..nx {
        for j in 0..nx {
            let mut adj = 0.0;
            for k in 0..nz {
                adj += r_xz_inv[i][k] * corr[z_pos[k]][x_pos[j]];
            }
            cond_cov[i][j] = corr[x_pos[i]][x_pos[j]] - adj;
        }
    }

    let mut partial = vec![vec![f64::NAN; nx]; nx];
    for i in 0..nx {
        partial[i][i] = 1.0;
        for j in (i + 1)..nx {
            let denom = (cond_cov[i][i] * cond_cov[j][j]).max(0.0).sqrt();
            let r = if denom > 0.0 {
                (cond_cov[i][j] / denom).clamp(-1.0, 1.0)
            } else {
                f64::NAN
            };
            partial[i][j] = r;
            partial[j][i] = r;
        }
    }

    let mut out = Vec::new();

    if want_desc {
        let mut t = Table::new(
            "Descriptive Statistics",
            vec![
                "".into(),
                "Mean".into(),
                "Std. Deviation".into(),
                "N".into(),
            ],
        );
        for (i, &v) in all_vars.iter().enumerate() {
            t.push_row(vec![
                Cell::Text(var_display(ds, v)),
                num_cell(moments[i].mean(), 4),
                num_cell(moments[i].stddev(), 5),
                count_cell(moments[i].n()),
            ]);
        }
        out.push(t);
    }

    let sig_label = if one_tailed {
        "Significance (1-tailed)"
    } else {
        "Significance (2-tailed)"
    };
    let ctrl_label: String = controls
        .iter()
        .map(|&v| var_display(ds, v))
        .collect::<Vec<_>>()
        .join(" & ");

    let mut hdr = vec!["Control Variables".into(), "".into(), "".into()];
    for &cv in &col_vars {
        hdr.push(var_display(ds, cv));
    }
    let mut table = Table::new("Correlations", hdr);

    let push_block = |table: &mut Table,
                      block_label: &str,
                      mat_fn: &dyn Fn(usize, usize) -> f64,
                      df_val: f64| {
        let mut first_block = true;
        for &rv in &row_vars {
            let mut r_row = vec![
                if first_block {
                    Cell::Text(block_label.to_string())
                } else {
                    Cell::Empty
                },
                Cell::Text(var_display(ds, rv)),
                Cell::Text("Correlation".into()),
            ];
            let mut p_row = vec![Cell::Empty, Cell::Empty, Cell::Text(sig_label.into())];
            let mut df_row = vec![Cell::Empty, Cell::Empty, Cell::Text("df".into())];
            first_block = false;

            for &cv in &col_vars {
                if rv == cv {
                    r_row.push(num_cell(1.0, 3));
                    p_row.push(Cell::Empty);
                    df_row.push(count_cell(0.0));
                } else {
                    let r = mat_fn(rv, cv);
                    let pval = if r.is_finite() && df_val > 0.0 {
                        if r.abs() >= 1.0 {
                            0.0
                        } else {
                            let t_stat = r * (df_val / (1.0 - r * r)).sqrt();
                            let p2 = dist::t_two_tail(t_stat, df_val);
                            if one_tailed { 0.5 * p2 } else { p2 }
                        }
                    } else {
                        f64::NAN
                    };
                    r_row.push(num_cell(r, 3));
                    p_row.push(num_cell(pval, 3));
                    df_row.push(count_cell(df_val));
                }
            }
            table.push_row(r_row);
            table.push_row(p_row);
            table.push_row(df_row);
        }
    };

    if want_zero_order {
        let df_zero = (total_w - 2.0).max(0.0);
        push_block(
            &mut table,
            "-none-",
            &|rv, cv| {
                let i = all_vars.iter().position(|&v| v == rv).unwrap();
                let j = all_vars.iter().position(|&v| v == cv).unwrap();
                corr[i][j]
            },
            df_zero,
        );
    }

    let df_partial = (total_w - nz as f64 - 2.0).max(0.0);
    push_block(
        &mut table,
        &ctrl_label,
        &|rv, cv| {
            let i = analysis_all.iter().position(|&v| v == rv).unwrap();
            let j = analysis_all.iter().position(|&v| v == cv).unwrap();
            partial[i][j]
        },
        df_partial,
    );

    out.push(table);
    Ok(out)
}
