//! LOGISTIC REGRESSION: binary logistic regression via IRLS (Newton-Raphson
//! with step-halving), Omnibus Tests, Model Summary (-2LL, Cox & Snell R²,
//! Nagelkerke R²), Classification Table, and Variables in the Equation (with
//! optional Exp(B) confidence intervals and categorical predictors).

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, Error, OutputItem, Result, Session, Table, Token,
    TokenKind,
};

use crate::data::{
    case_usable, case_weight, count_cell, expand_var_list, include_user_missing, is_sysmiss,
    num_cell, num_column, numeric_label, parse_subcommands, spss_pct_cell, string_label,
    var_display,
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

fn has_print_ci(tokens: &[Token]) -> Option<f64> {
    for (i, tok) in tokens.iter().enumerate() {
        if tok.is_word("CI") {
            for t in &tokens[i + 1..] {
                match t.kind {
                    TokenKind::Punct('(') => continue,
                    TokenKind::Number(v) if v > 0.0 && v < 100.0 => return Some(v),
                    _ => break,
                }
            }
            return Some(95.0);
        }
    }
    None
}

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<Table>> {
    // Strip optional leading `REGRESSION` token (when dispatched from `"LOGISTIC"`).
    let raw_tokens: &[Token] = if command
        .tokens
        .first()
        .is_some_and(|t| t.is_word("REGRESSION"))
    {
        &command.tokens[1..]
    } else {
        &command.tokens
    };

    let subs = parse_subcommands(raw_tokens);

    // Parse dependent variable and optional `WITH covs` from body or `/VARIABLES=`.
    let mut var_spec: Vec<Token> = if !subs.body.is_empty() {
        subs.body.clone()
    } else if let Some(t) = subs.get("VARIABLES") {
        t.to_vec()
    } else if let Some(t) = subs.get("VAR") {
        t.to_vec()
    } else {
        Vec::new()
    };

    if var_spec
        .first()
        .is_some_and(|t| t.is_word("VARIABLES") || t.is_word("VAR"))
    {
        var_spec.remove(0);
        if var_spec
            .first()
            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
        {
            var_spec.remove(0);
        }
    }

    let (dep_tokens, with_tokens) =
        if let Some(wp) = var_spec.iter().position(|t| t.is_word("WITH")) {
            (&var_spec[..wp], &var_spec[wp + 1..])
        } else {
            (var_spec.as_slice(), &[][..])
        };

    let deps = expand_var_list(ds, dep_tokens);
    let dep = *deps
        .first()
        .ok_or_else(|| Error::semantic("LOGISTIC REGRESSION: dependent variable required"))?;

    let mut predictors = expand_var_list(ds, with_tokens);
    for toks in subs.get_all("METHOD") {
        for v in expand_var_list(ds, toks) {
            if v != dep && !predictors.contains(&v) {
                predictors.push(v);
            }
        }
    }
    predictors.retain(|&p| p != dep);

    let mut categorical: Vec<usize> = Vec::new();
    for toks in subs.get_all("CATEGORICAL") {
        for v in expand_var_list(ds, toks) {
            if !categorical.contains(&v) {
                categorical.push(v);
            }
        }
    }
    // String predictors are automatically categorical.
    for &p in &predictors {
        if num_column(ds, p).is_none() && !categorical.contains(&p) {
            categorical.push(p);
        }
    }

    let include_const = !(subs.has("NOCONST") || subs.has("ORIGIN"));

    let mut ci_level: Option<f64> = None;
    for toks in subs.get_all("PRINT") {
        if let Some(lvl) = has_print_ci(toks) {
            ci_level = Some(lvl);
        } else if toks.iter().any(|t| t.is_word("ALL")) && ci_level.is_none() {
            ci_level = Some(95.0);
        }
    }

    let mut bcon = 1e-9_f64;
    let mut max_iter = 50usize;
    let mut cutoff = 0.5_f64;
    if let Some(toks) = subs.get("CRITERIA") {
        if let Some(v) = parse_paren_number(toks, "BCON") {
            // Respect tighter user BCON while keeping high precision for default runs.
            bcon = v.clamp(1e-12, 1e-4);
        }
        if let Some(v) = parse_paren_number(toks, "ITERATE") {
            max_iter = (v.round() as usize).clamp(1, 500);
        }
        if let Some(v) = parse_paren_number(toks, "CUT")
            && (0.0..1.0).contains(&v)
        {
            cutoff = v;
        }
    }

    if predictors.is_empty() && !include_const {
        return Err(Error::semantic(
            "LOGISTIC REGRESSION: no predictors and no constant",
        ));
    }

    // Listwise case filtering.
    let total_cases = ds.n_cases();
    let mut valid_cases: Vec<usize> = Vec::new();
    for c in 0..total_cases {
        if case_weight(ds, c) <= 0.0 {
            continue;
        }
        if !case_usable(ds, dep, c, include_missing) {
            continue;
        }
        if !predictors
            .iter()
            .all(|&p| case_usable(ds, p, c, include_missing))
        {
            continue;
        }
        valid_cases.push(c);
    }
    if valid_cases.is_empty() {
        return Err(Error::semantic("LOGISTIC REGRESSION: no valid cases"));
    }

    // Verify dependent variable is strictly dichotomous (2 distinct values).
    let mut dep_keys: Vec<CatKey> = Vec::new();
    for &c in &valid_cases {
        if let Some(k) = case_key(ds, dep, c, include_missing)
            && !dep_keys.contains(&k)
        {
            dep_keys.push(k);
        }
    }
    dep_keys.sort_by(|a, b| a.cmp_key(b));
    if dep_keys.len() != 2 {
        return Err(Error::semantic(format!(
            "LOGISTIC REGRESSION: dependent variable '{}' must have exactly 2 values (found {})",
            ds.dict.vars[dep].name,
            dep_keys.len()
        )));
    }
    let dep_lbl0 = key_label(ds, dep, &dep_keys[0]);
    let dep_lbl1 = key_label(ds, dep, &dep_keys[1]);

    let ys: Vec<f64> = valid_cases
        .iter()
        .map(|&c| {
            if case_key(ds, dep, c, include_missing).as_ref() == Some(&dep_keys[1]) {
                1.0
            } else {
                0.0
            }
        })
        .collect();
    let ws: Vec<f64> = valid_cases.iter().map(|&c| case_weight(ds, c)).collect();
    let total_w: f64 = ws.iter().sum();

    type CatCodingGroup = (String, Vec<(String, f64, Vec<f64>)>);
    // Build design matrix rows: predictor columns first, Constant last (matching SPSS/PSPP).
    let mut col_names: Vec<String> = Vec::new();
    let mut cat_coding_rows: Vec<CatCodingGroup> = Vec::new();
    let mut x_cols: Vec<Vec<f64>> = Vec::new();

    for &pred in &predictors {
        if categorical.contains(&pred) {
            let mut keys: Vec<CatKey> = Vec::new();
            for &c in &valid_cases {
                if let Some(k) = case_key(ds, pred, c, include_missing)
                    && !keys.contains(&k)
                {
                    keys.push(k);
                }
            }
            keys.sort_by(|a, b| a.cmp_key(b));
            if keys.len() < 2 {
                continue;
            }
            let n_dummies = keys.len() - 1;
            let pname = var_display(ds, pred);
            let mut coding_info = Vec::new();
            for (ki, key) in keys.iter().enumerate() {
                let freq: f64 = valid_cases
                    .iter()
                    .filter(|&&c| case_key(ds, pred, c, include_missing).as_ref() == Some(key))
                    .map(|&c| case_weight(ds, c))
                    .sum();
                let mut code = vec![0.0; n_dummies];
                if ki < n_dummies {
                    code[ki] = 1.0;
                }
                coding_info.push((key_label(ds, pred, key), freq, code));
            }
            cat_coding_rows.push((pname.clone(), coding_info));

            for (d, key) in keys.iter().enumerate().take(n_dummies) {
                let col: Vec<f64> = valid_cases
                    .iter()
                    .map(|&c| {
                        if case_key(ds, pred, c, include_missing).as_ref() == Some(key) {
                            1.0
                        } else {
                            0.0
                        }
                    })
                    .collect();
                x_cols.push(col);
                col_names.push(format!("{pname}({})", d + 1));
            }
        } else {
            let num_col = num_column(ds, pred)
                .ok_or_else(|| Error::semantic("LOGISTIC REGRESSION: non-numeric predictor"))?;
            let col: Vec<f64> = valid_cases.iter().map(|&c| num_col[c]).collect();
            x_cols.push(col);
            col_names.push(var_display(ds, pred));
        }
    }

    let n_pred_params = x_cols.len();
    if include_const {
        x_cols.push(vec![1.0; valid_cases.len()]);
        col_names.push("Constant".into());
    }

    let p = x_cols.len();
    let n = valid_cases.len();
    if p == 0 {
        return Err(Error::semantic("LOGISTIC REGRESSION: no model parameters"));
    }

    // Transpose into row-major `x_rows[i][j]`.
    let mut x_rows = vec![vec![0.0; p]; n];
    for j in 0..p {
        for i in 0..n {
            x_rows[i][j] = x_cols[j][i];
        }
    }

    // Null log-likelihood.
    let ll0 = if include_const {
        let y_bar = ys.iter().zip(&ws).map(|(y, w)| y * w).sum::<f64>() / total_w;
        if y_bar <= 0.0 || y_bar >= 1.0 {
            0.0
        } else {
            total_w * (y_bar * y_bar.ln() + (1.0 - y_bar) * (1.0 - y_bar).ln())
        }
    } else {
        -total_w * 2.0_f64.ln()
    };

    // IRLS / Newton-Raphson with step-halving.
    let mut beta = vec![0.0; p];
    if include_const {
        let y_bar =
            (ys.iter().zip(&ws).map(|(y, w)| y * w).sum::<f64>() / total_w).clamp(1e-6, 1.0 - 1e-6);
        beta[p - 1] = (y_bar / (1.0 - y_bar)).ln();
    }

    let mut cur_ll = log_likelihood(&x_rows, &ys, &ws, &beta);
    for _iter in 0..max_iter {
        let (grad, hess) = grad_and_hessian(&x_rows, &ys, &ws, &beta);
        let Some(step) = solve_linear(&hess, &grad) else {
            break;
        };
        let mut scale = 1.0;
        let mut accepted = false;
        while scale >= 1.0 / (1u64 << 20) as f64 {
            let cand: Vec<f64> = beta.iter().zip(&step).map(|(b, s)| b + scale * s).collect();
            let cand_ll = log_likelihood(&x_rows, &ys, &ws, &cand);
            if cand_ll.is_finite() && cand_ll >= cur_ll - 1e-12 {
                let max_change = step
                    .iter()
                    .map(|s| (scale * s).abs())
                    .fold(0.0_f64, f64::max);
                beta = cand;
                cur_ll = cand_ll;
                accepted = true;
                if max_change < bcon {
                    break;
                }
                break;
            }
            scale *= 0.5;
        }
        if !accepted {
            break;
        }
        let max_step = step
            .iter()
            .map(|s| (scale * s).abs())
            .fold(0.0_f64, f64::max);
        if max_step < bcon {
            break;
        }
    }

    let (_, final_hess) = grad_and_hessian(&x_rows, &ys, &ws, &beta);
    let cov = invert_matrix(&final_hess);

    let neg2ll = -2.0 * cur_ll;
    let model_chi2 = (2.0 * (cur_ll - ll0)).max(0.0);
    let model_df = if include_const { n_pred_params } else { p };
    let model_sig = if model_df > 0 {
        dist::chi2_sf(model_chi2, model_df as f64)
    } else {
        f64::NAN
    };

    let cox_snell = (1.0 - (2.0 * (ll0 - cur_ll) / total_w).exp()).clamp(0.0, 1.0);
    let max_r2 = 1.0 - (2.0 * ll0 / total_w).exp();
    let nagelkerke = if max_r2 > 0.0 {
        (cox_snell / max_r2).clamp(0.0, 1.0)
    } else {
        f64::NAN
    };

    let mut out = Vec::new();

    // 1. Dependent Variable Encoding
    let mut enc = Table::new(
        "Dependent Variable Encoding",
        vec!["Original Value".into(), "Internal Value".into()],
    );
    enc.push_row(vec![Cell::Text(dep_lbl0.clone()), num_cell(0.0, 3)]);
    enc.push_row(vec![Cell::Text(dep_lbl1.clone()), num_cell(1.0, 3)]);
    out.push(enc);

    // 2. Case Processing Summary (unweighted counts, matching SPSS/PSPP)
    let inc_n = valid_cases.len() as f64;
    let tot_n = total_cases as f64;
    let mis_n = (tot_n - inc_n).max(0.0);
    let mut cps = Table::new(
        "Case Processing Summary",
        vec!["Unweighted Cases".into(), "N".into(), "Percent".into()],
    );
    cps.push_row(vec![
        Cell::Text("Included in Analysis".into()),
        count_cell(inc_n),
        spss_pct_cell(if tot_n > 0.0 {
            100.0 * inc_n / tot_n
        } else {
            0.0
        }),
    ]);
    cps.push_row(vec![
        Cell::Text("Missing Cases".into()),
        count_cell(mis_n),
        spss_pct_cell(if tot_n > 0.0 {
            100.0 * mis_n / tot_n
        } else {
            0.0
        }),
    ]);
    cps.push_row(vec![
        Cell::Text("Total".into()),
        count_cell(tot_n),
        spss_pct_cell(if tot_n > 0.0 { 100.0 } else { 0.0 }),
    ]);
    out.push(cps);

    // Optional Categorical Variables' Codings
    if !cat_coding_rows.is_empty() {
        let max_d = cat_coding_rows
            .iter()
            .flat_map(|(_, rows)| rows.iter().map(|(_, _, c)| c.len()))
            .max()
            .unwrap_or(1);
        let mut hdr = vec!["".into(), "".into(), "Frequency".into()];
        for d in 1..=max_d {
            hdr.push(format!("({d})"));
        }
        let mut cat_t = Table::new("Categorical Variables' Codings", hdr);
        for (pname, rows) in &cat_coding_rows {
            for (ri, (lvl_lbl, freq, code)) in rows.iter().enumerate() {
                let mut r = vec![
                    if ri == 0 {
                        Cell::Text(pname.clone())
                    } else {
                        Cell::Empty
                    },
                    Cell::Text(lvl_lbl.clone()),
                    count_cell(*freq),
                ];
                for d in 0..max_d {
                    if let Some(&v) = code.get(d) {
                        r.push(num_cell(v, 3));
                    } else {
                        r.push(Cell::Empty);
                    }
                }
                cat_t.push_row(r);
            }
        }
        out.push(cat_t);
    }

    // 3. Omnibus Tests of Model Coefficients
    let mut omni = Table::new(
        "Omnibus Tests of Model Coefficients",
        vec![
            "".into(),
            "".into(),
            "Chi-square".into(),
            "df".into(),
            "Sig.".into(),
        ],
    );
    omni.push_row(vec![
        Cell::Text("Step 1".into()),
        Cell::Text("Step".into()),
        num_cell(model_chi2, 3),
        count_cell(model_df as f64),
        num_cell(model_sig, 3),
    ]);
    omni.push_row(vec![
        Cell::Empty,
        Cell::Text("Block".into()),
        num_cell(model_chi2, 3),
        count_cell(model_df as f64),
        num_cell(model_sig, 3),
    ]);
    omni.push_row(vec![
        Cell::Empty,
        Cell::Text("Model".into()),
        num_cell(model_chi2, 3),
        count_cell(model_df as f64),
        num_cell(model_sig, 3),
    ]);
    out.push(omni);

    // 4. Model Summary
    let mut summary = Table::new(
        "Model Summary",
        vec![
            "Step".into(),
            "-2 Log likelihood".into(),
            "Cox & Snell R Square".into(),
            "Nagelkerke R Square".into(),
        ],
    );
    summary.push_row(vec![
        count_cell(1.0),
        num_cell(neg2ll, 3),
        num_cell(cox_snell, 3),
        num_cell(nagelkerke, 3),
    ]);
    out.push(summary);

    // 5. Classification Table
    let mut c00 = 0.0;
    let mut c01 = 0.0;
    let mut c10 = 0.0;
    let mut c11 = 0.0;
    for i in 0..n {
        let eta: f64 = x_rows[i].iter().zip(&beta).map(|(x, b)| x * b).sum();
        let prob = sigmoid(eta);
        let pred = if prob >= cutoff { 1 } else { 0 };
        let obs = if ys[i] >= 0.5 { 1 } else { 0 };
        match (obs, pred) {
            (0, 0) => c00 += ws[i],
            (0, 1) => c01 += ws[i],
            (1, 0) => c10 += ws[i],
            _ => c11 += ws[i],
        }
    }
    let pct0 = if c00 + c01 > 0.0 {
        100.0 * c00 / (c00 + c01)
    } else {
        f64::NAN
    };
    let pct1 = if c10 + c11 > 0.0 {
        100.0 * c11 / (c10 + c11)
    } else {
        f64::NAN
    };
    let pct_all = if total_w > 0.0 {
        100.0 * (c00 + c11) / total_w
    } else {
        f64::NAN
    };
    let dep_name = var_display(ds, dep);
    let mut class_t = Table::new(
        "Classification Table",
        vec![
            "".into(),
            "Observed".into(),
            "".into(),
            "Predicted".into(),
            "".into(),
            "".into(),
        ],
    );
    class_t.push_row(vec![
        Cell::Empty,
        Cell::Empty,
        Cell::Empty,
        Cell::Text(dep_name.clone()),
        Cell::Empty,
        Cell::Text("Percentage Correct".into()),
    ]);
    class_t.push_row(vec![
        Cell::Empty,
        Cell::Empty,
        Cell::Empty,
        Cell::Text(dep_lbl0.clone()),
        Cell::Text(dep_lbl1.clone()),
        Cell::Empty,
    ]);
    class_t.push_row(vec![
        Cell::Text("Step 1".into()),
        Cell::Text(dep_name),
        Cell::Text(dep_lbl0),
        count_cell(c00),
        count_cell(c01),
        spss_pct_cell(pct0),
    ]);
    class_t.push_row(vec![
        Cell::Empty,
        Cell::Empty,
        Cell::Text(dep_lbl1),
        count_cell(c10),
        count_cell(c11),
        spss_pct_cell(pct1),
    ]);
    class_t.push_row(vec![
        Cell::Empty,
        Cell::Text("Overall Percentage".into()),
        Cell::Empty,
        Cell::Empty,
        Cell::Empty,
        spss_pct_cell(pct_all),
    ]);
    out.push(class_t);

    // 6. Variables in the Equation
    let mut eq_hdr = vec![
        "".into(),
        "".into(),
        "B".into(),
        "S.E.".into(),
        "Wald".into(),
        "df".into(),
        "Sig.".into(),
        "Exp(B)".into(),
    ];
    let z_crit = ci_level.map(|lvl| {
        eq_hdr.push(format!("{:.0}% C.I. for EXP(B) Lower", lvl));
        eq_hdr.push(format!("{:.0}% C.I. for EXP(B) Upper", lvl));
        dist::norm_quantile_two_tail(1.0 - lvl / 100.0)
    });
    let mut eq = Table::new("Variables in the Equation", eq_hdr);
    for j in 0..p {
        let b = beta[j];
        let se = cov
            .as_ref()
            .map(|c| c[j][j].max(0.0).sqrt())
            .unwrap_or(f64::NAN);
        let wald = if se.is_finite() && se > 0.0 {
            (b / se).powi(2)
        } else {
            f64::NAN
        };
        let sig = if wald.is_finite() {
            dist::chi2_sf(wald, 1.0)
        } else {
            f64::NAN
        };
        let exp_b = b.exp();
        let mut row = vec![
            if j == 0 {
                Cell::Text("Step 1".into())
            } else {
                Cell::Empty
            },
            Cell::Text(col_names[j].clone()),
            num_cell(b, 3),
            num_cell(se, 3),
            num_cell(wald, 3),
            count_cell(1.0),
            num_cell(sig, 3),
            num_cell(exp_b, 3),
        ];
        if let Some(z) = z_crit {
            row.push(num_cell((b - z * se).exp(), 3));
            row.push(num_cell((b + z * se).exp(), 3));
        }
        eq.push_row(row);
    }
    out.push(eq);

    Ok(out)
}

fn sigmoid(eta: f64) -> f64 {
    if eta >= 0.0 {
        1.0 / (1.0 + (-eta).exp())
    } else {
        let e = eta.exp();
        e / (1.0 + e)
    }
}

fn log_likelihood(x_rows: &[Vec<f64>], ys: &[f64], ws: &[f64], beta: &[f64]) -> f64 {
    let mut ll = 0.0;
    for i in 0..x_rows.len() {
        let eta: f64 = x_rows[i].iter().zip(beta).map(|(x, b)| x * b).sum();
        // log(1 + exp(eta)) stably
        let log1p_exp = if eta > 0.0 {
            eta + (-eta).exp().ln_1p()
        } else {
            eta.exp().ln_1p()
        };
        ll += ws[i] * (ys[i] * eta - log1p_exp);
    }
    ll
}

fn grad_and_hessian(
    x_rows: &[Vec<f64>],
    ys: &[f64],
    ws: &[f64],
    beta: &[f64],
) -> (Vec<f64>, Vec<Vec<f64>>) {
    let p = beta.len();
    let mut grad = vec![0.0; p];
    let mut hess = vec![vec![0.0; p]; p];
    for i in 0..x_rows.len() {
        let row = &x_rows[i];
        let eta: f64 = row.iter().zip(beta).map(|(x, b)| x * b).sum();
        let prob = sigmoid(eta);
        let diff = ws[i] * (ys[i] - prob);
        let info = ws[i] * (prob * (1.0 - prob)).max(1e-12);
        for j in 0..p {
            grad[j] += diff * row[j];
            let ij = info * row[j];
            for k in j..p {
                hess[j][k] += ij * row[k];
            }
        }
    }
    for j in 0..p {
        for k in 0..j {
            hess[j][k] = hess[k][j];
        }
    }
    (grad, hess)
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
