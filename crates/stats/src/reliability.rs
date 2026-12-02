//! RELIABILITY: internal consistency reliability analysis — Cronbach's alpha,
//! standardized alpha, Split-Half (Spearman-Brown Equal/Unequal Length and
//! Guttman Split-Half), Item Statistics, Inter-Item Correlation & Covariance
//! Matrices, Item-Total Statistics (including Squared Multiple Correlation),
//! Scale Statistics, Summary Item Statistics, and Intraclass Correlation
//! Coefficient (ICC One-Way Random, Two-Way Mixed/Random, Consistency &
//! Absolute Agreement with exact/Satterthwaite confidence intervals).

use stubhead_core::{
    Cell, Command, Dataset, Error, OutputItem, Result, Session, Table, Token, TokenKind,
};

use crate::data::{
    case_usable, case_weight, count_cell, expand_var_list, has_word, include_user_missing,
    num_cell, num_column, parse_subcommands, spss_pct_cell, var_display, words,
};
use crate::dist;
use crate::linalg::{PivotedQr, invert_matrix};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReliabilityModel {
    Alpha,
    Split(Option<usize>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IccModel {
    OneWay,
    Mixed,
    Random,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IccType {
    Consistency,
    Absolute,
}

#[derive(Clone, Copy, Debug)]
struct IccSpec {
    model: IccModel,
    kind: IccType,
    ci_pct: f64,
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

fn parse_scale_spec(ds: &Dataset, tokens: &[Token], all_vars: &[usize]) -> (String, Vec<usize>) {
    let mut label = "ANY".to_string();
    let mut idx = 0usize;
    if tokens
        .get(idx)
        .is_some_and(|t| matches!(t.kind, TokenKind::Punct('(')))
    {
        idx += 1;
        if let Some(tok) = tokens.get(idx) {
            match &tok.kind {
                TokenKind::Str(s) => {
                    label = s.clone();
                    idx += 1;
                }
                TokenKind::Word(w) => {
                    label = w.clone();
                    idx += 1;
                }
                _ => {}
            }
        }
        if tokens
            .get(idx)
            .is_some_and(|t| matches!(t.kind, TokenKind::Punct(')')))
        {
            idx += 1;
        }
    }
    if tokens
        .get(idx)
        .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
    {
        idx += 1;
    }
    let rest = &tokens[idx..];
    let vars = if rest.is_empty() || has_word(rest, "ALL") {
        all_vars.to_vec()
    } else {
        let expanded = expand_var_list(ds, rest);
        if expanded.is_empty() {
            all_vars.to_vec()
        } else {
            expanded
        }
    };
    (label, vars)
}

fn parse_model(tokens: &[Token]) -> ReliabilityModel {
    for (i, tok) in tokens.iter().enumerate() {
        if tok.is_word("SPLIT") {
            let mut split_n = None;
            for t in &tokens[i + 1..] {
                match t.kind {
                    TokenKind::Punct('(') => continue,
                    TokenKind::Number(v) if v >= 1.0 => {
                        split_n = Some(v.round() as usize);
                        break;
                    }
                    _ => break,
                }
            }
            return ReliabilityModel::Split(split_n);
        }
        if tok.is_word("ALPHA") {
            return ReliabilityModel::Alpha;
        }
    }
    ReliabilityModel::Alpha
}

fn parse_icc(tokens: &[Token]) -> IccSpec {
    let mut spec = IccSpec {
        model: IccModel::Mixed,
        kind: IccType::Consistency,
        ci_pct: 95.0,
    };
    let mut i = 0;
    while i < tokens.len() {
        if let TokenKind::Word(w) = &tokens[i].kind {
            let up = w.to_ascii_uppercase();
            match up.as_str() {
                "ONEWAY" => spec.model = IccModel::OneWay,
                "MIXED" => spec.model = IccModel::Mixed,
                "RANDOM" => spec.model = IccModel::Random,
                "CONSISTENCY" | "CONSIST" => spec.kind = IccType::Consistency,
                "ABSOLUTE" | "ABS" => spec.kind = IccType::Absolute,
                "CIN" | "CI" => {
                    for t in &tokens[i + 1..] {
                        match t.kind {
                            TokenKind::Punct('(') | TokenKind::Punct('=') => continue,
                            TokenKind::Number(v) => {
                                let pct = if v > 0.0 && v < 1.0 { v * 100.0 } else { v };
                                if pct > 0.0 && pct < 100.0 {
                                    spec.ci_pct = pct;
                                }
                                break;
                            }
                            _ => break,
                        }
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    if spec.model == IccModel::OneWay {
        spec.kind = IccType::Absolute;
    }
    spec
}

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<OutputItem>> {
    let subs = parse_subcommands(&command.tokens);

    // Variables can appear in `/VARIABLES=...`, `/VAR=...`, or leading body (`VARIABLES=...`).
    let mut var_tokens: Vec<Token> = if let Some(t) = subs.get("VARIABLES") {
        t.to_vec()
    } else if let Some(t) = subs.get("VAR") {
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
            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
        {
            var_tokens.remove(0);
        }
    }

    let all_vars = expand_var_list(ds, &var_tokens);
    if all_vars.is_empty() {
        return Err(Error::semantic("RELIABILITY: no variables specified"));
    }
    for &v in &all_vars {
        if num_column(ds, v).is_none() {
            return Err(Error::semantic(format!(
                "RELIABILITY: variable '{}' must be numeric",
                ds.dict.vars[v].name
            )));
        }
    }

    let scales: Vec<(String, Vec<usize>)> = {
        let scale_subs = subs.get_all("SCALE");
        if scale_subs.is_empty() {
            vec![("ANY".to_string(), all_vars.clone())]
        } else {
            scale_subs
                .into_iter()
                .map(|toks| parse_scale_spec(ds, toks, &all_vars))
                .collect()
        }
    };

    let model = subs
        .get("MODEL")
        .map(parse_model)
        .unwrap_or(ReliabilityModel::Alpha);

    let stat_words: Vec<String> = subs.get("STATISTICS").map(words).unwrap_or_default();
    let stat_all = stat_words.iter().any(|w| w == "ALL");
    let want_desc = stat_all
        || stat_words
            .iter()
            .any(|w| w == "DESCRIPTIVE" || w == "DESCRIPTIVES" || w == "DESC");
    let want_scale = stat_all || stat_words.iter().any(|w| w == "SCALE");
    let want_corr = stat_all
        || stat_words
            .iter()
            .any(|w| w == "CORR" || w == "CORRELATIONS" || w == "CORRELATION");
    let want_cov = stat_all
        || stat_words
            .iter()
            .any(|w| w == "COVARIANCE" || w == "COVARIANCES" || w == "COV");

    let sum_words: Vec<String> = subs.get("SUMMARY").map(words).unwrap_or_default();
    let sum_all = sum_words.iter().any(|w| w == "ALL");
    let want_total = sum_all || sum_words.iter().any(|w| w == "TOTAL");
    let want_sum_means = sum_all || sum_words.iter().any(|w| w == "MEANS");
    let want_sum_vars = sum_all || sum_words.iter().any(|w| w == "VARIANCES");
    let want_sum_corr = sum_all
        || sum_words
            .iter()
            .any(|w| w == "CORR" || w == "CORRELATIONS" || w == "CORRELATION");
    let want_sum_cov = sum_all
        || sum_words
            .iter()
            .any(|w| w == "COV" || w == "COVARIANCES" || w == "COVARIANCE");

    let icc_spec = subs.get("ICC").map(parse_icc);

    let mut out = Vec::new();
    for (scale_label, items) in scales {
        if items.len() < 2 {
            return Err(Error::semantic(
                "RELIABILITY: scale must contain at least 2 items",
            ));
        }
        for &v in &items {
            if num_column(ds, v).is_none() {
                return Err(Error::semantic(format!(
                    "RELIABILITY: variable '{}' must be numeric",
                    ds.dict.vars[v].name
                )));
            }
        }
        run_scale(
            ds,
            &scale_label,
            &all_vars,
            &items,
            model,
            include_missing,
            want_desc,
            want_scale,
            want_corr,
            want_cov,
            want_total,
            want_sum_means,
            want_sum_vars,
            want_sum_corr,
            want_sum_cov,
            icc_spec,
            &mut out,
        )?;
    }

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn run_scale(
    ds: &Dataset,
    scale_label: &str,
    listwise_vars: &[usize],
    items: &[usize],
    model: ReliabilityModel,
    include_missing: bool,
    want_desc: bool,
    want_scale: bool,
    want_corr: bool,
    want_cov: bool,
    want_total: bool,
    want_sum_means: bool,
    want_sum_vars: bool,
    want_sum_corr: bool,
    want_sum_cov: bool,
    icc_spec: Option<IccSpec>,
    out: &mut Vec<OutputItem>,
) -> Result<()> {
    let k = items.len();
    let cols: Vec<&[f64]> = items
        .iter()
        .map(|&v| num_column(ds, v).expect("verified numeric"))
        .collect();

    // Determine valid/excluded weighted counts (listwise across all scale/VARIABLES items).
    let mut valid_cases: Vec<(usize, f64)> = Vec::new();
    let mut valid_w = 0.0;
    let mut total_w = 0.0;
    for c in 0..ds.n_cases() {
        let w = case_weight(ds, c);
        if w <= 0.0 {
            continue;
        }
        total_w += w;
        let ok = listwise_vars
            .iter()
            .all(|&v| case_usable(ds, v, c, include_missing))
            && items
                .iter()
                .all(|&v| case_usable(ds, v, c, include_missing));
        if ok {
            valid_cases.push((c, w));
            valid_w += w;
        }
    }
    let excluded_w = (total_w - valid_w).max(0.0);

    out.push(OutputItem::Text(format!("Scale: {scale_label}")));

    // 1. Case Processing Summary
    let mut cps = Table::new(
        "Case Processing Summary",
        vec!["Cases".into(), "N".into(), "Percent".into()],
    );
    let pct = |n: f64| {
        if total_w > 0.0 {
            100.0 * n / total_w
        } else {
            0.0
        }
    };
    cps.push_row(vec![
        Cell::Text("Valid".into()),
        count_cell(valid_w),
        spss_pct_cell(pct(valid_w)),
    ]);
    cps.push_row(vec![
        Cell::Text("Excluded".into()),
        count_cell(excluded_w),
        spss_pct_cell(pct(excluded_w)),
    ]);
    cps.push_row(vec![
        Cell::Text("Total".into()),
        count_cell(total_w),
        spss_pct_cell(if total_w > 0.0 { 100.0 } else { 0.0 }),
    ]);
    out.push(OutputItem::Table(cps));

    // Compute item means and weighted sample covariance matrix (unbiased, denom = valid_w - 1).
    let mut means = vec![0.0; k];
    if valid_w > 0.0 {
        for &(c, w) in &valid_cases {
            for j in 0..k {
                means[j] += w * cols[j][c];
            }
        }
        for m in &mut means {
            *m /= valid_w;
        }
    } else {
        means.fill(f64::NAN);
    }

    let mut cov = vec![vec![f64::NAN; k]; k];
    let mut corr = vec![vec![f64::NAN; k]; k];
    if valid_w > 1.0 {
        let mut s = vec![vec![0.0; k]; k];
        for &(c, w) in &valid_cases {
            let d: Vec<f64> = (0..k).map(|j| cols[j][c] - means[j]).collect();
            for i in 0..k {
                for j in i..k {
                    s[i][j] += w * d[i] * d[j];
                }
            }
        }
        let denom = valid_w - 1.0;
        for i in 0..k {
            for j in i..k {
                let val = s[i][j] / denom;
                let val = if i == j { val.max(0.0) } else { val };
                cov[i][j] = val;
                cov[j][i] = val;
            }
        }
        for i in 0..k {
            let si = cov[i][i].sqrt();
            for j in 0..k {
                let sj = cov[j][j].sqrt();
                corr[i][j] = if i == j {
                    if si > 0.0 { 1.0 } else { f64::NAN }
                } else if si > 0.0 && sj > 0.0 {
                    (cov[i][j] / (si * sj)).clamp(-1.0, 1.0)
                } else {
                    f64::NAN
                };
            }
        }
    }

    let cov_ref = &cov;
    let cronbach_from_sub = |indices: &[usize]| -> f64 {
        let m = indices.len();
        if m < 2 || valid_w <= 1.0 {
            return f64::NAN;
        }
        let sum_var: f64 = indices.iter().map(|&i| cov_ref[i][i]).sum();
        let mut total_var = 0.0;
        for &i in indices {
            for &j in indices {
                total_var += cov_ref[i][j];
            }
        }
        if !total_var.is_finite() || total_var <= 0.0 {
            return f64::NAN;
        }
        (m as f64 / (m as f64 - 1.0)) * (1.0 - sum_var / total_var)
    };

    let all_idx: Vec<usize> = (0..k).collect();
    let alpha = cronbach_from_sub(&all_idx);
    let alpha_std = {
        if k < 2 || valid_w <= 1.0 || corr.iter().any(|r| r.iter().any(|v| !v.is_finite())) {
            f64::NAN
        } else {
            let total_r: f64 = corr.iter().flat_map(|r| r.iter().copied()).sum();
            if total_r > 0.0 {
                (k as f64 / (k as f64 - 1.0)) * (1.0 - k as f64 / total_r)
            } else {
                f64::NAN
            }
        }
    };

    // 2. Reliability Statistics
    match model {
        ReliabilityModel::Alpha => {
            let mut rel_t = Table::new(
                "Reliability Statistics",
                vec![
                    "Cronbach's Alpha".into(),
                    "Cronbach's Alpha Based on Standardized Items".into(),
                    "N of Items".into(),
                ],
            );
            rel_t.push_row(vec![
                num_cell(alpha, 3),
                num_cell(alpha_std, 3),
                count_cell(k as f64),
            ]);
            out.push(OutputItem::Table(rel_t));
        }
        ReliabilityModel::Split(split_opt) => {
            let n1 = match split_opt {
                Some(n) => {
                    if n == 0 || n >= k {
                        return Err(Error::semantic(format!(
                            "RELIABILITY: SPLIT({n}) must be between 1 and {}",
                            k - 1
                        )));
                    }
                    n
                }
                None => k.div_ceil(2),
            };
            let n2 = k - n1;
            let p1: Vec<usize> = (0..n1).collect();
            let p2: Vec<usize> = (n1..k).collect();
            let a1 = cronbach_from_sub(&p1);
            let a2 = cronbach_from_sub(&p2);

            let mut v1 = 0.0;
            for &i in &p1 {
                for &j in &p1 {
                    v1 += cov[i][j];
                }
            }
            let mut v2 = 0.0;
            for &i in &p2 {
                for &j in &p2 {
                    v2 += cov[i][j];
                }
            }
            let mut c12 = 0.0;
            for &i in &p1 {
                for &j in &p2 {
                    c12 += cov[i][j];
                }
            }
            let v_tot = v1 + v2 + 2.0 * c12;

            let r12 = if v1 > 0.0 && v2 > 0.0 {
                c12 / (v1 * v2).sqrt()
            } else {
                f64::NAN
            };
            let sb_eq = if r12.is_finite() && (1.0 + r12).abs() > 1e-15 {
                2.0 * r12 / (1.0 + r12)
            } else {
                f64::NAN
            };
            let sb_uneq = if !r12.is_finite() {
                f64::NAN
            } else if n1 == n2 {
                sb_eq
            } else {
                let p_prod = (n1 as f64 * n2 as f64) / ((k * k) as f64);
                let tmp = (1.0 - r12 * r12) * p_prod;
                if tmp.abs() < 1e-15 {
                    if r12 >= 0.0 { 1.0 } else { f64::NAN }
                } else {
                    let r2 = r12 * r12;
                    let r4 = r2 * r2;
                    let val = ((r4 + 4.0 * r2 * tmp).sqrt() - r2) / (2.0 * tmp);
                    if r12 < 0.0 { -val } else { val }
                }
            };
            let guttman = if v_tot.is_finite() && v_tot > 0.0 {
                4.0 * c12 / v_tot
            } else {
                f64::NAN
            };

            let mut rel_t = Table::new(
                "Reliability Statistics",
                vec!["".into(), "".into(), "".into(), "Value".into()],
            );
            rel_t.push_row(vec![
                Cell::Text("Cronbach's Alpha".into()),
                Cell::Text("Part 1".into()),
                Cell::Text("Value".into()),
                num_cell(a1, 3),
            ]);
            rel_t.push_row(vec![
                Cell::Empty,
                Cell::Empty,
                Cell::Text("N of Items".into()),
                count_cell(n1 as f64),
            ]);
            rel_t.push_row(vec![
                Cell::Empty,
                Cell::Text("Part 2".into()),
                Cell::Text("Value".into()),
                num_cell(a2, 3),
            ]);
            rel_t.push_row(vec![
                Cell::Empty,
                Cell::Empty,
                Cell::Text("N of Items".into()),
                count_cell(n2 as f64),
            ]);
            rel_t.push_row(vec![
                Cell::Empty,
                Cell::Text("Total N of Items".into()),
                Cell::Empty,
                count_cell(k as f64),
            ]);
            rel_t.push_row(vec![
                Cell::Text("Correlation Between Forms".into()),
                Cell::Empty,
                Cell::Empty,
                num_cell(r12, 3),
            ]);
            rel_t.push_row(vec![
                Cell::Text("Spearman-Brown Coefficient".into()),
                Cell::Text("Equal Length".into()),
                Cell::Empty,
                num_cell(sb_eq, 3),
            ]);
            rel_t.push_row(vec![
                Cell::Empty,
                Cell::Text("Unequal Length".into()),
                Cell::Empty,
                num_cell(sb_uneq, 3),
            ]);
            rel_t.push_row(vec![
                Cell::Text("Guttman Split-Half Coefficient".into()),
                Cell::Empty,
                Cell::Empty,
                num_cell(guttman, 3),
            ]);
            out.push(OutputItem::Table(rel_t));
        }
    }

    let names: Vec<String> = items.iter().map(|&v| var_display(ds, v)).collect();

    // 3. Item Statistics
    if want_desc {
        let mut t = Table::new(
            "Item Statistics",
            vec![
                "".into(),
                "Mean".into(),
                "Std. Deviation".into(),
                "N".into(),
            ],
        );
        for i in 0..k {
            t.push_row(vec![
                Cell::Text(names[i].clone()),
                num_cell(means[i], 3),
                num_cell(cov[i][i].sqrt(), 3),
                count_cell(valid_w),
            ]);
        }
        out.push(OutputItem::Table(t));
    }

    // 4. Inter-Item Correlation Matrix
    if want_corr {
        let mut hdr = vec!["".into()];
        hdr.extend(names.iter().cloned());
        let mut t = Table::new("Inter-Item Correlation Matrix", hdr);
        for (i, corr_row) in corr.iter().enumerate().take(k) {
            let mut row = vec![Cell::Text(names[i].clone())];
            for &val in corr_row.iter().take(k) {
                row.push(num_cell(val, 3));
            }
            t.push_row(row);
        }
        out.push(OutputItem::Table(t));
    }

    // 5. Inter-Item Covariance Matrix
    if want_cov {
        let mut hdr = vec!["".into()];
        hdr.extend(names.iter().cloned());
        let mut t = Table::new("Inter-Item Covariance Matrix", hdr);
        for (i, cov_row) in cov.iter().enumerate().take(k) {
            let mut row = vec![Cell::Text(names[i].clone())];
            for &val in cov_row.iter().take(k) {
                row.push(num_cell(val, 3));
            }
            t.push_row(row);
        }
        out.push(OutputItem::Table(t));
    }

    // 6. Summary Item Statistics
    if want_sum_means || want_sum_vars || want_sum_corr || want_sum_cov {
        let mut t = Table::new(
            "Summary Item Statistics",
            vec![
                "".into(),
                "Mean".into(),
                "Minimum".into(),
                "Maximum".into(),
                "Range".into(),
                "Maximum / Minimum".into(),
                "Variance".into(),
                "N of Items".into(),
            ],
        );
        let push_summary = |t: &mut Table, label: &str, vals: &[f64]| {
            let finite: Vec<f64> = vals.iter().copied().filter(|v| v.is_finite()).collect();
            if finite.is_empty() {
                t.push_row(vec![
                    Cell::Text(label.into()),
                    num_cell(f64::NAN, 3),
                    num_cell(f64::NAN, 3),
                    num_cell(f64::NAN, 3),
                    num_cell(f64::NAN, 3),
                    num_cell(f64::NAN, 3),
                    num_cell(f64::NAN, 3),
                    count_cell(k as f64),
                ]);
                return;
            }
            let n = finite.len() as f64;
            let mean = finite.iter().sum::<f64>() / n;
            let min = finite.iter().copied().fold(f64::INFINITY, f64::min);
            let max = finite.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let range = max - min;
            let ratio = if min.abs() > 1e-15 {
                max / min
            } else {
                f64::NAN
            };
            let var = if finite.len() > 1 {
                finite.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0)
            } else {
                0.0
            };
            t.push_row(vec![
                Cell::Text(label.into()),
                num_cell(mean, 3),
                num_cell(min, 3),
                num_cell(max, 3),
                num_cell(range, 3),
                num_cell(ratio, 3),
                num_cell(var, 3),
                count_cell(k as f64),
            ]);
        };
        if want_sum_means {
            push_summary(&mut t, "Item Means", &means);
        }
        if want_sum_vars {
            let vars: Vec<f64> = (0..k).map(|i| cov[i][i]).collect();
            push_summary(&mut t, "Item Variances", &vars);
        }
        if want_sum_cov {
            let mut off = Vec::with_capacity(k * (k - 1));
            for (i, row) in cov.iter().enumerate().take(k) {
                for (j, &val) in row.iter().enumerate().take(k) {
                    if i != j {
                        off.push(val);
                    }
                }
            }
            push_summary(&mut t, "Inter-Item Covariances", &off);
        }
        if want_sum_corr {
            let mut off = Vec::with_capacity(k * (k - 1));
            for (i, row) in corr.iter().enumerate().take(k) {
                for (j, &val) in row.iter().enumerate().take(k) {
                    if i != j {
                        off.push(val);
                    }
                }
            }
            push_summary(&mut t, "Inter-Item Correlations", &off);
        }
        out.push(OutputItem::Table(t));
    }

    // 7. Item-Total Statistics
    if want_total {
        let smc = compute_smc(&corr, &valid_cases, &cols, &means);
        let total_mean: f64 = means.iter().sum();
        let total_var: f64 = cov.iter().flat_map(|r| r.iter().copied()).sum();

        let mut t = Table::new(
            "Item-Total Statistics",
            vec![
                "".into(),
                "Scale Mean if Item Deleted".into(),
                "Scale Variance if Item Deleted".into(),
                "Corrected Item-Total Correlation".into(),
                "Squared Multiple Correlation".into(),
                "Cronbach's Alpha if Item Deleted".into(),
            ],
        );
        for i in 0..k {
            let mean_del = total_mean - means[i];
            let cov_i_tot: f64 = cov[i].iter().sum();
            let cov_i_rest = cov_i_tot - cov[i][i];
            let var_del = if valid_w > 1.0 {
                (total_var + cov[i][i] - 2.0 * cov_i_tot).max(0.0)
            } else {
                f64::NAN
            };
            let citc = if valid_w > 1.0 && cov[i][i] > 0.0 && var_del > 0.0 {
                cov_i_rest / (cov[i][i] * var_del).sqrt()
            } else {
                f64::NAN
            };
            let sub_idx: Vec<usize> = (0..k).filter(|&j| j != i).collect();
            let alpha_del = cronbach_from_sub(&sub_idx);
            t.push_row(vec![
                Cell::Text(names[i].clone()),
                num_cell(mean_del, 3),
                num_cell(var_del, 3),
                num_cell(citc, 3),
                num_cell(smc[i], 3),
                num_cell(alpha_del, 3),
            ]);
        }
        out.push(OutputItem::Table(t));
    }

    // 8. Scale Statistics
    if want_scale {
        let total_mean: f64 = means.iter().sum();
        let total_var: f64 = if valid_w > 1.0 {
            cov.iter()
                .flat_map(|r| r.iter().copied())
                .sum::<f64>()
                .max(0.0)
        } else {
            f64::NAN
        };
        let mut t = Table::new(
            "Scale Statistics",
            vec![
                "Mean".into(),
                "Variance".into(),
                "Std. Deviation".into(),
                "N of Items".into(),
            ],
        );
        t.push_row(vec![
            num_cell(total_mean, 3),
            num_cell(total_var, 3),
            num_cell(total_var.sqrt(), 3),
            count_cell(k as f64),
        ]);
        out.push(OutputItem::Table(t));
    }

    // 9. Intraclass Correlation Coefficient
    if let Some(spec) = icc_spec {
        let icc_table = build_icc_table(&valid_cases, &cols, spec);
        out.push(OutputItem::Table(icc_table));
    }

    Ok(())
}

/// Squared multiple correlation R_i^2 for each item regressed on all other items.
fn compute_smc(
    corr: &[Vec<f64>],
    valid_cases: &[(usize, f64)],
    cols: &[&[f64]],
    means: &[f64],
) -> Vec<f64> {
    let k = corr.len();
    if k < 2 || valid_cases.len() < 2 {
        return vec![f64::NAN; k];
    }
    if corr.iter().all(|r| r.iter().all(|v| v.is_finite()))
        && let Some(inv) = invert_matrix(corr)
    {
        return (0..k)
            .map(|i| {
                if inv[i][i].is_finite() && inv[i][i] > 0.0 {
                    (1.0 - 1.0 / inv[i][i]).clamp(0.0, 1.0)
                } else {
                    f64::NAN
                }
            })
            .collect();
    }
    // Fallback via weighted QR on centered items when R is singular.
    let n = valid_cases.len();
    let centered: Vec<Vec<f64>> = (0..k)
        .map(|j| {
            valid_cases
                .iter()
                .map(|&(c, w)| w.sqrt() * (cols[j][c] - means[j]))
                .collect()
        })
        .collect();
    let mut out = vec![f64::NAN; k];
    for i in 0..k {
        let tss: f64 = centered[i].iter().map(|v| v * v).sum();
        if tss <= 0.0 || !tss.is_finite() {
            continue;
        }
        let x_cols: Vec<Vec<f64>> = (0..k)
            .filter(|&j| j != i)
            .map(|j| centered[j].clone())
            .collect();
        let qr = PivotedQr::decompose(&x_cols, n);
        let (ssr, _) = qr.ssr_and_sse(&centered[i]);
        out[i] = (ssr / tss).clamp(0.0, 1.0);
    }
    out
}

fn build_icc_table(valid_cases: &[(usize, f64)], cols: &[&[f64]], spec: IccSpec) -> Table {
    let k = cols.len();
    let kf = k as f64;
    let n: f64 = valid_cases.iter().map(|&(_, w)| w).sum();
    let alpha = 1.0 - spec.ci_pct / 100.0;

    let ci_lbl = if (spec.ci_pct - spec.ci_pct.round()).abs() < 1e-6 {
        format!("{}% Confidence Interval", spec.ci_pct.round() as u32)
    } else {
        format!("{:.1}% Confidence Interval", spec.ci_pct)
    };

    let mut table = Table::new(
        "Intraclass Correlation Coefficient",
        vec![
            "".into(),
            "Intraclass Correlation".into(),
            format!("{ci_lbl} Lower Bound"),
            format!("{ci_lbl} Upper Bound"),
            "F".into(),
            "df1".into(),
            "df2".into(),
            "Sig.".into(),
        ],
    );

    if n <= 1.0 || k < 2 {
        for lbl in ["Single Measures", "Average Measures"] {
            table.push_row(vec![
                Cell::Text(lbl.into()),
                num_cell(f64::NAN, 3),
                num_cell(f64::NAN, 3),
                num_cell(f64::NAN, 3),
                num_cell(f64::NAN, 3),
                num_cell(f64::NAN, 0),
                num_cell(f64::NAN, 0),
                num_cell(f64::NAN, 3),
            ]);
        }
        return table;
    }

    // Two-way ANOVA sums of squares (between targets B, between items J, residual E, within W).
    let mut grand_sum = 0.0;
    let mut col_sums = vec![0.0; k];
    let mut row_means = Vec::with_capacity(valid_cases.len());
    for &(c, w) in valid_cases {
        let mut rs = 0.0;
        for j in 0..k {
            let x = cols[j][c];
            rs += x;
            col_sums[j] += w * x;
        }
        grand_sum += w * rs;
        row_means.push(rs / kf);
    }
    let grand_mean = grand_sum / (n * kf);
    let col_means: Vec<f64> = col_sums.iter().map(|&s| s / n).collect();

    let mut ss_b = 0.0;
    let mut ss_w = 0.0;
    for (idx, &(c, w)) in valid_cases.iter().enumerate() {
        let rm = row_means[idx];
        ss_b += w * kf * (rm - grand_mean).powi(2);
        for col in cols {
            ss_w += w * (col[c] - rm).powi(2);
        }
    }
    let ss_j: f64 = col_means
        .iter()
        .map(|&cm| n * (cm - grand_mean).powi(2))
        .sum();
    let ss_e = (ss_w - ss_j).max(0.0);

    let df_b = n - 1.0;
    let df_w = n * (kf - 1.0);
    let df_j = kf - 1.0;
    let df_e = (n - 1.0) * (kf - 1.0);

    let ms_b = ss_b / df_b;
    let ms_w = ss_w / df_w;
    let ms_j = ss_j / df_j;
    let ms_e = ss_e / df_e;

    let (icc_s, lo_s, hi_s, icc_a, lo_a, hi_a, f_val, df1, df2) = match (spec.model, spec.kind) {
        (IccModel::OneWay, _) => {
            let icc_s = (ms_b - ms_w) / (ms_b + (kf - 1.0) * ms_w);
            let icc_a = (ms_b - ms_w) / ms_b;
            let f_val = if ms_w > 0.0 { ms_b / ms_w } else { f64::NAN };
            let f_l = f_val / dist::f_quantile(alpha / 2.0, df_b, df_w);
            let f_u = f_val * dist::f_quantile(alpha / 2.0, df_w, df_b);
            let lo_s = (f_l - 1.0) / (f_l + kf - 1.0);
            let hi_s = (f_u - 1.0) / (f_u + kf - 1.0);
            let lo_a = (f_l - 1.0) / f_l;
            let hi_a = (f_u - 1.0) / f_u;
            (icc_s, lo_s, hi_s, icc_a, lo_a, hi_a, f_val, df_b, df_w)
        }
        (IccModel::Mixed | IccModel::Random, IccType::Consistency) => {
            let icc_s = (ms_b - ms_e) / (ms_b + (kf - 1.0) * ms_e);
            let icc_a = (ms_b - ms_e) / ms_b;
            let f_val = if ms_e > 0.0 { ms_b / ms_e } else { f64::NAN };
            let f_l = f_val / dist::f_quantile(alpha / 2.0, df_b, df_e);
            let f_u = f_val * dist::f_quantile(alpha / 2.0, df_e, df_b);
            let lo_s = (f_l - 1.0) / (f_l + kf - 1.0);
            let hi_s = (f_u - 1.0) / (f_u + kf - 1.0);
            let lo_a = (f_l - 1.0) / f_l;
            let hi_a = (f_u - 1.0) / f_u;
            (icc_s, lo_s, hi_s, icc_a, lo_a, hi_a, f_val, df_b, df_e)
        }
        (IccModel::Mixed | IccModel::Random, IccType::Absolute) => {
            let denom_s = ms_b + (kf - 1.0) * ms_e + (kf / n) * (ms_j - ms_e);
            let denom_a = ms_b + (ms_j - ms_e) / n;
            let icc_s = (ms_b - ms_e) / denom_s;
            let icc_a = (ms_b - ms_e) / denom_a;
            let f_val = if ms_e > 0.0 { ms_b / ms_e } else { f64::NAN };

            // Satterthwaite CI (McGraw & Wong 1996, Table 7 / SPSS Algorithms).
            let (lo_s, hi_s) = if icc_s.is_finite() && (1.0 - icc_s).abs() > 1e-12 {
                let a = (kf * icc_s) / (n * (1.0 - icc_s));
                let b = 1.0 + (kf * icc_s * (n - 1.0)) / (n * (1.0 - icc_s));
                let nu_num = (a * ms_j + b * ms_e).powi(2);
                let nu_den = (a * ms_j).powi(2) / df_j + (b * ms_e).powi(2) / df_e;
                let nu = if nu_den > 0.0 {
                    (nu_num / nu_den).max(1.0)
                } else {
                    df_e
                };
                let f_star = dist::f_quantile(alpha / 2.0, df_b, nu);
                let f_dstar = dist::f_quantile(alpha / 2.0, nu, df_b);
                let tail = kf * ms_j + (kf * n - kf - n) * ms_e;
                let lo = (n * (ms_b - f_star * ms_e)) / (f_star * tail + n * ms_b);
                let hi = (n * (f_dstar * ms_b - ms_e)) / (tail + n * f_dstar * ms_b);
                (lo, hi)
            } else {
                (f64::NAN, f64::NAN)
            };

            let (lo_a, hi_a) = if icc_a.is_finite() && (1.0 - icc_a).abs() > 1e-12 {
                let c = icc_a / (n * (1.0 - icc_a));
                let d = 1.0 + (icc_a * (n - 1.0)) / (n * (1.0 - icc_a));
                let nu_num = (c * ms_j + d * ms_e).powi(2);
                let nu_den = (c * ms_j).powi(2) / df_j + (d * ms_e).powi(2) / df_e;
                let nu = if nu_den > 0.0 {
                    (nu_num / nu_den).max(1.0)
                } else {
                    df_e
                };
                let f_star = dist::f_quantile(alpha / 2.0, df_b, nu);
                let f_dstar = dist::f_quantile(alpha / 2.0, nu, df_b);
                let lo = (n * (ms_b - f_star * ms_e)) / (f_star * (ms_j - ms_e) + n * ms_b);
                let hi = (n * (f_dstar * ms_b - ms_e)) / ((ms_j - ms_e) + n * f_dstar * ms_b);
                (lo, hi)
            } else {
                (f64::NAN, f64::NAN)
            };

            (icc_s, lo_s, hi_s, icc_a, lo_a, hi_a, f_val, df_b, df_e)
        }
    };

    let sig = if f_val.is_finite() {
        dist::f_sf(f_val, df1, df2)
    } else {
        f64::NAN
    };

    table.push_row(vec![
        Cell::Text("Single Measures".into()),
        num_cell(icc_s, 3),
        num_cell(lo_s, 3),
        num_cell(hi_s, 3),
        num_cell(f_val, 3),
        count_cell(df1),
        count_cell(df2),
        num_cell(sig, 3),
    ]);
    table.push_row(vec![
        Cell::Text("Average Measures".into()),
        num_cell(icc_a, 3),
        num_cell(lo_a, 3),
        num_cell(hi_a, 3),
        num_cell(f_val, 3),
        count_cell(df1),
        count_cell(df2),
        num_cell(sig, 3),
    ]);
    table
}
