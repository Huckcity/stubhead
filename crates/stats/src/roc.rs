//! ROC: Receiver Operating Characteristic curve & Area Under the Curve (AUC)
//! with exact Mann-Whitney/Wilcoxon AUC, nonparametric Bamber/DeLong (`FREE`)
//! and bi-negative exponential Hanley-McNeil (`NEGEXPO`) standard errors,
//! asymptotic significance against 0.5, confidence intervals, Coordinates of
//! the Curve table, and `ChartKind::Line` ROC curve emission.

use std::collections::BTreeMap;

use stubhead_core::{
    Cell, Chart, ChartKind, ChartSeries, ColumnValues, Command, Dataset, Error, OutputItem, Result,
    Session, Table, Token, TokenKind,
};

use crate::data::{
    case_usable, case_weight, count_cell, expand_var_list, include_user_missing, is_sysmiss,
    num_cell, num_column, parse_subcommands, signed_numbers, var_display, words,
};
use crate::dist;

#[derive(Clone, Debug)]
enum StateVal {
    Num(f64),
    Str(String),
}

impl StateVal {
    fn matches(&self, ds: &Dataset, var: usize, case: usize) -> bool {
        match (self, &ds.columns[var].values) {
            (StateVal::Num(target), ColumnValues::Num(col)) => (col[case] - target).abs() < 1e-9,
            (StateVal::Str(target), ColumnValues::Str(col)) => {
                col[case].as_deref().is_some_and(|s| s == target)
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RocDist {
    Free,
    NegExpo,
}

struct RocResult {
    var_idx: usize,
    auc: f64,
    se: f64,
    sig: f64,
    ci_lo: f64,
    ci_hi: f64,
    /// `(cutpoint, sensitivity, one_minus_specificity)`
    coords: Vec<(f64, f64, f64)>,
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let items = {
        let ds = session.active();
        build(ds, command, include_missing)?
    };
    for item in items {
        session.emit(item);
    }
    Ok(())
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

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<OutputItem>> {
    let subs = parse_subcommands(&command.tokens);

    // Body: `test_vars BY state (pos_val)`
    let by_pos = subs
        .body
        .iter()
        .position(|t| t.is_word("BY"))
        .ok_or_else(|| Error::semantic("ROC: expected `test_vars BY state_var (pos_val)`"))?;

    let test_vars = expand_var_list(ds, &subs.body[..by_pos]);
    if test_vars.is_empty() {
        return Err(Error::semantic("ROC: no test variables specified"));
    }
    for &v in &test_vars {
        if num_column(ds, v).is_none() {
            return Err(Error::semantic(format!(
                "ROC: test variable '{}' must be numeric",
                ds.dict.vars[v].name
            )));
        }
    }

    let state_tokens = &subs.body[by_pos + 1..];
    let mut state_var = None;
    let mut after_state = 0usize;
    for (i, tok) in state_tokens.iter().enumerate() {
        if let TokenKind::Word(w) = &tok.kind
            && let Some(idx) = ds.dict.by_name(w)
        {
            state_var = Some(idx);
            after_state = i + 1;
            break;
        }
    }
    let state_var = state_var.ok_or_else(|| Error::semantic("ROC: state variable not found"))?;
    let rest = &state_tokens[after_state..];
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

    let pos_val = match &ds.columns[state_var].values {
        ColumnValues::Num(_) => {
            let nums = signed_numbers(inner);
            let v = *nums
                .first()
                .ok_or_else(|| Error::semantic("ROC: expected positive state value in `(...)`"))?;
            StateVal::Num(v)
        }
        ColumnValues::Str(_) => {
            let s = inner
                .iter()
                .find_map(|t| match &t.kind {
                    TokenKind::Str(s) => Some(s.clone()),
                    TokenKind::Word(w) => Some(w.clone()),
                    _ => None,
                })
                .ok_or_else(|| {
                    Error::semantic("ROC: expected string positive state value in `(...)`")
                })?;
            StateVal::Str(s)
        }
    };

    // Parse /PRINT (default: SE; optionally COORDINATES).
    let print_words = subs.get("PRINT").map(words).unwrap_or_default();
    let print_se = print_words.is_empty() || print_words.iter().any(|w| w == "SE");
    let print_coords = print_words
        .iter()
        .any(|w| w == "COORDINATES" || w == "COORD");

    // Parse /PLOT (default: CURVE unless NONE).
    let (want_plot, want_reference) = match subs.get("PLOT") {
        Some(toks) => {
            let ws = words(toks);
            if ws.iter().any(|w| w == "NONE") {
                (false, false)
            } else {
                let curve = ws.iter().any(|w| w == "CURVE");
                let reference = ws.iter().any(|w| w == "REFERENCE");
                (curve, reference)
            }
        }
        None => (true, false),
    };

    // Parse /CRITERIA.
    let crit_toks = subs.get("CRITERIA").unwrap_or(&[]);
    let ci_pct = parse_paren_number(crit_toks, "CI")
        .or_else(|| parse_paren_number(crit_toks, "CIN"))
        .map(|v| if v > 0.0 && v < 1.0 { v * 100.0 } else { v })
        .filter(|&v| v > 0.0 && v < 100.0)
        .unwrap_or(95.0);
    let alpha = 1.0 - ci_pct / 100.0;

    let testpos_large = !matches!(
        parse_paren_word(crit_toks, "TESTPOS")
            .map(|s| s.to_ascii_uppercase())
            .as_deref(),
        Some("SMALL")
    );
    let roc_dist = match parse_paren_word(crit_toks, "DISTRIBUTION")
        .map(|s| s.to_ascii_uppercase())
        .as_deref()
    {
        Some("NEGEXPO") | Some("BI_NEG_EXP") => RocDist::NegExpo,
        _ => RocDist::Free,
    };

    // Listwise valid cases across state_var and all test_vars.
    let mut valid_cases: Vec<(usize, f64, bool)> = Vec::new();
    let mut pos_unw = 0usize;
    let mut neg_unw = 0usize;
    let mut pos_w = 0.0;
    let mut neg_w = 0.0;

    for c in 0..ds.n_cases() {
        let w = case_weight(ds, c);
        if w <= 0.0 {
            continue;
        }
        if !case_usable(ds, state_var, c, include_missing) {
            continue;
        }
        let all_ok = test_vars.iter().all(|&v| {
            case_usable(ds, v, c, include_missing)
                && !is_sysmiss(num_column(ds, v).expect("numeric")[c])
        });
        if !all_ok {
            continue;
        }
        let is_pos = pos_val.matches(ds, state_var, c);
        if is_pos {
            pos_unw += 1;
            pos_w += w;
        } else {
            neg_unw += 1;
            neg_w += w;
        }
        valid_cases.push((c, w, is_pos));
    }

    if pos_w <= 0.0 || neg_w <= 0.0 {
        return Err(Error::semantic(
            "ROC: both positive and negative state cases are required",
        ));
    }

    let z_crit = dist::norm_quantile_two_tail(alpha);
    let mut results = Vec::with_capacity(test_vars.len());
    for &v in &test_vars {
        let col = num_column(ds, v).expect("numeric");
        results.push(compute_roc_var(
            v,
            col,
            &valid_cases,
            pos_w,
            neg_w,
            testpos_large,
            roc_dist,
            z_crit,
        ));
    }

    let mut out = Vec::new();

    // 1. Case Summary
    let state_lbl = var_display(ds, state_var);
    let mut cs = Table::new(
        "Case Summary",
        vec![state_lbl, "Unweighted".into(), "Weighted".into()],
    );
    cs.push_row(vec![
        Cell::Text("Positive".into()),
        count_cell(pos_unw as f64),
        num_cell(pos_w, 3),
    ]);
    cs.push_row(vec![
        Cell::Text("Negative".into()),
        count_cell(neg_unw as f64),
        num_cell(neg_w, 3),
    ]);
    out.push(OutputItem::Table(cs));

    // 2. ROC Curve Chart (when /PLOT=CURVE)
    if want_plot {
        let mut chart = Chart::new(
            ChartKind::Line,
            "ROC Curve",
            "1 - Specificity",
            "Sensitivity",
        );
        for res in &results {
            // Order points from (0, 0) to (1, 1) along 1 - Specificity.
            let mut pts: Vec<(f64, f64)> = res
                .coords
                .iter()
                .map(|&(_, sens, fpr)| (fpr, sens))
                .collect();
            pts.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            let xs: Vec<f64> = pts.iter().map(|p| p.0).collect();
            let ys: Vec<f64> = pts.iter().map(|p| p.1).collect();
            chart = chart.with_series(ChartSeries {
                name: var_display(ds, res.var_idx),
                categories: Vec::new(),
                x: xs,
                y: ys,
            });
        }
        if want_reference {
            chart = chart.with_series(ChartSeries {
                name: "Reference Line".into(),
                categories: Vec::new(),
                x: vec![0.0, 1.0],
                y: vec![0.0, 1.0],
            });
        }
        out.push(OutputItem::Chart(chart));
    }

    // 3. Area Under the Curve
    let ci_lbl = if (ci_pct - ci_pct.round()).abs() < 1e-6 {
        format!("Asymp. {}% CI", ci_pct.round() as u32)
    } else {
        format!("Asymp. {ci_pct:.1}% CI")
    };
    let mut auc_cols = vec!["Variable under test".into(), "Area".into()];
    if print_se {
        auc_cols.extend([
            "Std. Error".into(),
            "Asymptotic Sig.".into(),
            format!("{ci_lbl} Lower Bound"),
            format!("{ci_lbl} Upper Bound"),
        ]);
    }
    let mut auc_t = Table::new("Area Under the Curve", auc_cols);
    for res in &results {
        let mut r = vec![
            Cell::Text(var_display(ds, res.var_idx)),
            num_cell(res.auc, 3),
        ];
        if print_se {
            r.extend([
                num_cell(res.se, 3),
                num_cell(res.sig, 3),
                num_cell(res.ci_lo, 3),
                num_cell(res.ci_hi, 3),
            ]);
        }
        auc_t.push_row(r);
    }
    out.push(OutputItem::Table(auc_t));

    // 4. Coordinates of the Curve
    if print_coords {
        let cut_hdr = if testpos_large {
            "Positive if Greater Than or Equal To"
        } else {
            "Positive if Less Than or Equal To"
        };
        let mut ct = Table::new(
            "Coordinates of the Curve",
            vec![
                "Test variable".into(),
                cut_hdr.into(),
                "Sensitivity".into(),
                "1 - Specificity".into(),
            ],
        );
        for res in &results {
            let v_lbl = var_display(ds, res.var_idx);
            let dec = ds.dict.vars[res.var_idx].print_format.decimals.max(3);
            for (idx, &(cp, sens, fpr)) in res.coords.iter().enumerate() {
                ct.push_row(vec![
                    if idx == 0 {
                        Cell::Text(v_lbl.clone())
                    } else {
                        Cell::Empty
                    },
                    num_cell(cp, dec),
                    num_cell(sens, 3),
                    num_cell(fpr, 3),
                ]);
            }
        }
        out.push(OutputItem::Table(ct));
    }

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn compute_roc_var(
    var_idx: usize,
    col: &[f64],
    valid_cases: &[(usize, f64, bool)],
    n1: f64,
    n2: f64,
    testpos_large: bool,
    roc_dist: RocDist,
    z_crit: f64,
) -> RocResult {
    // Group positive and negative weights by oriented value `s = sign * x`.
    // Larger `s` always means more positive.
    let sign = if testpos_large { 1.0 } else { -1.0 };
    let mut oriented: BTreeMap<u64, (f64, f64, f64)> = BTreeMap::new();
    let mut raw_distinct: BTreeMap<u64, (f64, f64, f64)> = BTreeMap::new();

    for &(c, w, is_pos) in valid_cases {
        let x = col[c];
        let x_clean = if x == 0.0 { 0.0 } else { x };
        let s = sign * x_clean;
        let s_clean = if s == 0.0 { 0.0 } else { s };

        let e1 = oriented
            .entry(s_clean.to_bits())
            .or_insert((s_clean, 0.0, 0.0));
        if is_pos {
            e1.1 += w;
        } else {
            e1.2 += w;
        }

        let e2 = raw_distinct
            .entry(x_clean.to_bits())
            .or_insert((x_clean, 0.0, 0.0));
        if is_pos {
            e2.1 += w;
        } else {
            e2.2 += w;
        }
    }

    let mut buckets: Vec<(f64, f64, f64)> = oriented.into_values().collect();
    buckets.sort_by(|a, b| a.0.total_cmp(&b.0));

    // Exact PSPP/Bamber/Hanley-McNeil AUC, Q1, Q2 sums.
    let m = buckets.len();
    let mut pos_gt = vec![0.0; m];
    let mut cum_pos = 0.0;
    for i in (0..m).rev() {
        pos_gt[i] = cum_pos;
        cum_pos += buckets[i].1;
    }

    let mut auc_num = 0.0;
    let mut q1_num = 0.0;
    let mut q2_num = 0.0;
    let mut neg_lt = 0.0;

    for i in 0..m {
        let n_pos_eq = buckets[i].1;
        let n_neg_eq = buckets[i].2;
        let n_pos_gt = pos_gt[i];

        auc_num += n_pos_gt * n_neg_eq + 0.5 * n_pos_eq * n_neg_eq;
        q1_num +=
            n_neg_eq * (n_pos_gt * n_pos_gt + n_pos_gt * n_pos_eq + (n_pos_eq * n_pos_eq) / 3.0);
        q2_num += n_pos_eq * (neg_lt * neg_lt + neg_lt * n_neg_eq + (n_neg_eq * n_neg_eq) / 3.0);
        neg_lt += n_neg_eq;
    }

    let auc = auc_num / (n1 * n2);
    let (q1, q2) = match roc_dist {
        RocDist::Free => (q1_num / (n2 * n1 * n1), q2_num / (n1 * n2 * n2)),
        RocDist::NegExpo => (auc / (2.0 - auc), 2.0 * auc * auc / (1.0 + auc)),
    };

    let var = (auc * (1.0 - auc) + (n1 - 1.0) * (q1 - auc * auc) + (n2 - 1.0) * (q2 - auc * auc))
        / (n1 * n2);
    let se = var.max(0.0).sqrt();

    let sd_null = ((n1 + n2 + 1.0) / (12.0 * n1 * n2)).sqrt();
    let sig = if sd_null > 0.0 {
        dist::norm_two_tail((auc - 0.5) / sd_null)
    } else {
        f64::NAN
    };
    let ci_lo = auc - z_crit * se;
    let ci_hi = auc + z_crit * se;

    // Coordinates of the Curve at midpoints between sorted distinct original values.
    let mut raw_vec: Vec<(f64, f64, f64)> = raw_distinct.into_values().collect();
    raw_vec.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut cutpoints = Vec::with_capacity(raw_vec.len() + 1);
    if !raw_vec.is_empty() {
        cutpoints.push(raw_vec[0].0 - 1.0);
        for w in raw_vec.windows(2) {
            cutpoints.push(0.5 * (w[0].0 + w[1].0));
        }
        cutpoints.push(raw_vec.last().unwrap().0 + 1.0);
    }

    let mut coords = Vec::with_capacity(cutpoints.len());
    for cp in cutpoints {
        let mut tp = 0.0;
        let mut fp = 0.0;
        for &(val, pw, nw) in &raw_vec {
            let pred_pos = if testpos_large { val >= cp } else { val <= cp };
            if pred_pos {
                tp += pw;
                fp += nw;
            }
        }
        coords.push((cp, tp / n1, fp / n2));
    }

    RocResult {
        var_idx,
        auc,
        se,
        sig,
        ci_lo,
        ci_hi,
        coords,
    }
}
