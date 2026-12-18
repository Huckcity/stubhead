//! T-TEST: one-sample, independent-samples (with Levene) and paired.

use stubhead_core::{Cell, Command, Error, OutputItem, Result, Session, Table, Token, TokenKind};

use crate::data::{
    self, WMoments, case_usable, case_weight, count_cell, include_user_missing, moments_for,
    num_cell, numbers, numeric_label, numeric_vars, parse_subcommands,
};
use crate::dist;

fn subset_moments(
    ds: &stubhead_core::Dataset,
    idx: usize,
    cases: &[usize],
    include_missing: bool,
) -> WMoments {
    let mut m = WMoments::new();
    for &case in cases {
        if case_usable(ds, idx, case, include_missing)
            && let Some(values) = data::num_column(ds, idx)
        {
            m.add(values[case], case_weight(ds, case));
        }
    }
    m
}

/// `/CRITERIA=CI(.90)` as a proportion. `CI(90)` and PSPP's `CIN(90)` are
/// read as percentages, so neither yields a meaningless interval.
fn ci_level(subs: &data::Subcommands) -> f64 {
    subs.get("CRITERIA")
        .and_then(|tokens| numbers(tokens).into_iter().next())
        .map(|v| if v > 1.0 && v < 100.0 { v / 100.0 } else { v })
        .filter(|v| *v > 0.0 && *v < 1.0)
        .unwrap_or(0.95)
}

/// The confidence level for a column header: `95%`, `90%`, `99.9%`.
fn ci_pct(alpha: f64) -> String {
    let pct = ((1.0 - alpha) * 1000.0).round() / 10.0;
    if pct.fract() == 0.0 {
        format!("{pct:.0}%")
    } else {
        format!("{pct}%")
    }
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let mut subs = parse_subcommands(&command.tokens);
    subs.promote_leading(&["GROUPS", "PAIRS", "TESTVAL"]);
    let listwise = subs
        .get("MISSING")
        .is_some_and(|t| t.iter().any(|x| x.is_word("LISTWISE")));
    let alpha = 1.0 - ci_level(&subs);

    let tables = {
        let ds = session.active();
        if let Some(tokens) = subs.get("PAIRS") {
            paired(ds, tokens, include_missing, listwise, alpha)?
        } else if let Some(tokens) = subs.get("GROUPS") {
            independent(ds, &subs, tokens, include_missing, listwise, alpha)?
        } else if let Some(tokens) = subs.get("TESTVAL") {
            let test_value = numbers(tokens).first().copied().unwrap_or(0.0);
            let mut vars = Vec::new();
            for key in ["VAR", "VARIABLES"] {
                if let Some(t) = subs.get(key) {
                    for idx in numeric_vars(ds, t) {
                        if !vars.contains(&idx) {
                            vars.push(idx);
                        }
                    }
                }
            }
            if vars.is_empty() {
                vars = numeric_vars(ds, &subs.body);
            }
            if vars.is_empty() {
                return Err(Error::semantic("T-TEST: no variables named"));
            }
            one_sample(ds, &vars, test_value, include_missing, alpha)?
        } else {
            return Err(Error::semantic(
                "T-TEST: expected /TESTVAL, /GROUPS or /PAIRS",
            ));
        }
    };
    for table in tables {
        session.emit(OutputItem::Table(table));
    }
    Ok(())
}

fn one_sample(
    ds: &stubhead_core::Dataset,
    vars: &[usize],
    test_value: f64,
    include_missing: bool,
    alpha: f64,
) -> Result<Vec<Table>> {
    let mut stats = Table::new(
        "One-Sample Statistics",
        vec![
            "".into(),
            "N".into(),
            "Mean".into(),
            "Std. Deviation".into(),
            "S.E. Mean".into(),
        ],
    );
    let mut test = Table::new(
        "One-Sample Test",
        vec![
            "".into(),
            "t".into(),
            "df".into(),
            "Sig. (2-tailed)".into(),
            "Mean Difference".into(),
            format!("{} Confidence Interval of the Difference", ci_pct(alpha)),
            "".into(),
        ],
    );
    for &idx in vars {
        let var = &ds.dict.vars[idx];
        let m = moments_for(ds, idx, include_missing);
        stats.push_row(vec![
            Cell::Text(var.name.clone()),
            count_cell(m.n()),
            num_cell(m.mean(), 2),
            num_cell(m.stddev(), 2),
            num_cell(m.se_mean(), 2),
        ]);
        let df = m.n() - 1.0;
        let t = if df > 0.0 && m.se_mean() > 0.0 {
            (m.mean() - test_value) / m.se_mean()
        } else {
            f64::NAN
        };
        let p = dist::t_two_tail(t, df);
        let crit = dist::t_quantile_two_tail(alpha, df);
        let diff = m.mean() - test_value;
        test.push_row(vec![
            Cell::Text(var.name.clone()),
            num_cell(t, 2),
            count_cell(df),
            num_cell(p, 3),
            num_cell(diff, 2),
            num_cell(diff - crit * m.se_mean(), 2),
            num_cell(diff + crit * m.se_mean(), 2),
        ]);
    }
    Ok(vec![stats, test])
}

struct GroupStats {
    n: f64,
    mean: f64,
    variance: f64,
    values: Vec<(f64, f64)>,
}

impl GroupStats {
    fn from_cases(
        ds: &stubhead_core::Dataset,
        idx: usize,
        cases: &[usize],
        include_missing: bool,
    ) -> Self {
        let mut values = Vec::new();
        for &case in cases {
            if case_usable(ds, idx, case, include_missing)
                && let Some(col) = data::num_column(ds, idx)
            {
                values.push((col[case], case_weight(ds, case)));
            }
        }
        let mut m = WMoments::new();
        for &(v, w) in &values {
            m.add(v, w);
        }
        GroupStats {
            n: m.n(),
            mean: m.mean(),
            variance: m.variance(),
            values,
        }
    }
}

fn independent(
    ds: &stubhead_core::Dataset,
    subs: &data::Subcommands,
    group_tokens: &[Token],
    include_missing: bool,
    listwise: bool,
    alpha: f64,
) -> Result<Vec<Table>> {
    let mut group_var = None;
    let mut group_values = Vec::new();
    let mut in_parens = false;
    for token in group_tokens {
        match &token.kind {
            TokenKind::Word(w) if group_var.is_none() => {
                group_var = ds.dict.by_name(w);
            }
            TokenKind::Punct('(') => in_parens = true,
            TokenKind::Punct(')') => in_parens = false,
            TokenKind::Number(v) if in_parens => group_values.push(*v),
            _ => {}
        }
    }
    let group_idx = group_var.ok_or_else(|| Error::semantic("T-TEST: bad /GROUPS variable"))?;
    if group_values.len() < 2 {
        return Err(Error::semantic(
            "T-TEST: /GROUPS needs two values, e.g. /GROUPS=g(1,2)",
        ));
    }
    let g1 = group_values[0];
    let g2 = group_values[1];
    let group_col = data::num_column(ds, group_idx)
        .ok_or_else(|| Error::semantic("T-TEST: grouping variable must be numeric"))?;
    let mut vars = Vec::new();
    for key in ["VAR", "VARIABLES"] {
        if let Some(t) = subs.get(key) {
            for idx in numeric_vars(ds, t) {
                if idx != group_idx && !vars.contains(&idx) {
                    vars.push(idx);
                }
            }
        }
    }
    if vars.is_empty() {
        for idx in numeric_vars(ds, &subs.body) {
            if idx != group_idx && !vars.contains(&idx) {
                vars.push(idx);
            }
        }
    }
    if vars.is_empty() {
        return Err(Error::semantic("T-TEST: no dependent variables"));
    }

    let listwise_cases: Vec<usize> = (0..ds.n_cases())
        .filter(|&c| {
            case_usable(ds, group_idx, c, include_missing)
                && vars.iter().all(|&v| case_usable(ds, v, c, include_missing))
        })
        .collect();

    let mut group_stats = Table::new(
        "Group Statistics",
        vec![
            "".into(),
            "Group".into(),
            "N".into(),
            "Mean".into(),
            "Std. Deviation".into(),
            "S.E. Mean".into(),
        ],
    );
    let mut test = Table::new(
        "Independent Samples Test",
        vec![
            "".into(),
            "Levene's F".into(),
            "Levene Sig.".into(),
            "t".into(),
            "df".into(),
            "Sig. (2-tailed)".into(),
            "Mean Difference".into(),
            "Std. Error Difference".into(),
            format!("{} CI Lower", ci_pct(alpha)),
            format!("{} CI Upper", ci_pct(alpha)),
        ],
    );

    for &idx in &vars {
        let var = &ds.dict.vars[idx];
        let candidates: Vec<usize> = if listwise {
            listwise_cases.clone()
        } else {
            (0..ds.n_cases()).collect()
        };
        let cases1: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|&c| {
                group_col[c] == g1
                    && case_usable(ds, group_idx, c, include_missing)
                    && case_usable(ds, idx, c, include_missing)
            })
            .collect();
        let cases2: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|&c| {
                group_col[c] == g2
                    && case_usable(ds, group_idx, c, include_missing)
                    && case_usable(ds, idx, c, include_missing)
            })
            .collect();
        let s1 = GroupStats::from_cases(ds, idx, &cases1, include_missing);
        let s2 = GroupStats::from_cases(ds, idx, &cases2, include_missing);

        let g1_label = numeric_label(ds, group_idx, g1);
        let g2_label = numeric_label(ds, group_idx, g2);
        let se1 = if s1.n > 0.0 {
            (s1.variance / s1.n).sqrt()
        } else {
            f64::NAN
        };
        let se2 = if s2.n > 0.0 {
            (s2.variance / s2.n).sqrt()
        } else {
            f64::NAN
        };
        group_stats.push_row(vec![
            Cell::Text(var.name.clone()),
            Cell::Text(g1_label),
            count_cell(s1.n),
            num_cell(s1.mean, 2),
            num_cell(s1.variance.sqrt(), 2),
            num_cell(se1, 2),
        ]);
        group_stats.push_row(vec![
            Cell::Empty,
            Cell::Text(g2_label),
            count_cell(s2.n),
            num_cell(s2.mean, 2),
            num_cell(s2.variance.sqrt(), 2),
            num_cell(se2, 2),
        ]);

        if s1.n < 2.0 || s2.n < 2.0 {
            continue;
        }
        // Levene's test, mean-centred.
        let mut z1 = Vec::new();
        let mut z2 = Vec::new();
        for &(v, w) in &s1.values {
            z1.push(((v - s1.mean).abs(), w));
        }
        for &(v, w) in &s2.values {
            z2.push(((v - s2.mean).abs(), w));
        }
        let mut zm = WMoments::new();
        let mut z1m = WMoments::new();
        let mut z2m = WMoments::new();
        for &(v, w) in &z1 {
            z1m.add(v, w);
            zm.add(v, w);
        }
        for &(v, w) in &z2 {
            z2m.add(v, w);
            zm.add(v, w);
        }
        let total_n = zm.n();
        let grand_z = zm.mean();
        let between = s1.n * (z1m.mean() - grand_z).powi(2) + s2.n * (z2m.mean() - grand_z).powi(2);
        let within: f64 = z1
            .iter()
            .map(|(v, w)| w * (v - z1m.mean()).powi(2))
            .sum::<f64>()
            + z2.iter()
                .map(|(v, w)| w * (v - z2m.mean()).powi(2))
                .sum::<f64>();
        let levene_f = if within > 0.0 && total_n > 2.0 {
            ((total_n - 2.0) / 1.0) * between / within
        } else if between == 0.0 {
            0.0
        } else {
            f64::NAN
        };
        let levene_p = if levene_f.is_finite() {
            dist::f_sf(levene_f, 1.0, total_n - 2.0)
        } else {
            f64::NAN
        };

        let mean_diff = s1.mean - s2.mean;
        // Equal variances assumed.
        let df_eq = s1.n + s2.n - 2.0;
        let pooled = ((s1.n - 1.0) * s1.variance + (s2.n - 1.0) * s2.variance) / df_eq;
        let se_eq = (pooled * (1.0 / s1.n + 1.0 / s2.n)).sqrt();
        let t_eq = mean_diff / se_eq;
        // Welch.
        let a = s1.variance / s1.n;
        let b = s2.variance / s2.n;
        let se_w = (a + b).sqrt();
        let df_w = (a + b).powi(2) / (a * a / (s1.n - 1.0) + b * b / (s2.n - 1.0));
        let t_w = mean_diff / se_w;

        let crit_eq = dist::t_quantile_two_tail(alpha, df_eq);
        let crit_w = dist::t_quantile_two_tail(alpha, df_w);
        test.push_row(vec![
            Cell::Text(var.name.clone()),
            num_cell(levene_f, 2),
            num_cell(levene_p, 3),
            num_cell(t_eq, 2),
            count_cell(df_eq),
            num_cell(dist::t_two_tail(t_eq, df_eq), 3),
            num_cell(mean_diff, 2),
            num_cell(se_eq, 2),
            num_cell(mean_diff - crit_eq * se_eq, 2),
            num_cell(mean_diff + crit_eq * se_eq, 2),
        ]);
        test.push_row(vec![
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            num_cell(t_w, 2),
            num_cell(df_w, 3),
            num_cell(dist::t_two_tail(t_w, df_w), 3),
            num_cell(mean_diff, 2),
            num_cell(se_w, 2),
            num_cell(mean_diff - crit_w * se_w, 2),
            num_cell(mean_diff + crit_w * se_w, 2),
        ]);
    }

    Ok(vec![group_stats, test])
}

fn paired(
    ds: &stubhead_core::Dataset,
    tokens: &[Token],
    include_missing: bool,
    listwise: bool,
    alpha: f64,
) -> Result<Vec<Table>> {
    let mut left_tokens: Vec<Token> = Vec::new();
    let mut right_tokens: Vec<Token> = Vec::new();
    let mut seen_with = false;
    for token in tokens {
        if token.is_word("WITH") {
            seen_with = true;
            continue;
        }
        if seen_with {
            right_tokens.push(token.clone());
        } else {
            left_tokens.push(token.clone());
        }
    }
    let left = numeric_vars(ds, &left_tokens);
    let right = numeric_vars(ds, &right_tokens);
    let pairs: Vec<(usize, usize)> = if right.is_empty() {
        // `PAIRS=a b c d` pairs consecutive variables.
        if !left.len().is_multiple_of(2) {
            return Err(Error::semantic(
                "T-TEST: /PAIRS needs an even variable list",
            ));
        }
        left.chunks(2).map(|pair| (pair[0], pair[1])).collect()
    } else if left.len() == right.len() {
        left.iter().copied().zip(right.iter().copied()).collect()
    } else if left.len() == 1 {
        right.iter().map(|&r| (left[0], r)).collect()
    } else if right.len() == 1 {
        left.iter().map(|&l| (l, right[0])).collect()
    } else {
        return Err(Error::semantic("T-TEST: /PAIRS variables do not pair up"));
    };
    if pairs.is_empty() {
        return Err(Error::semantic("T-TEST: no pairs named"));
    }

    let listwise_usable: Vec<bool> = (0..ds.n_cases())
        .map(|c| {
            pairs.iter().all(|&(a, b)| {
                case_usable(ds, a, c, include_missing) && case_usable(ds, b, c, include_missing)
            })
        })
        .collect();

    let mut stats = Table::new(
        "Paired Sample Statistics",
        vec![
            "".into(),
            "".into(),
            "N".into(),
            "Mean".into(),
            "Std. Deviation".into(),
            "S.E. Mean".into(),
        ],
    );
    let mut corr = Table::new(
        "Paired Samples Correlations",
        vec![
            "".into(),
            "".into(),
            "N".into(),
            "Correlation".into(),
            "Sig.".into(),
        ],
    );
    let mut test = Table::new(
        "Paired Samples Test",
        vec![
            "".into(),
            "".into(),
            "Mean".into(),
            "Std. Deviation".into(),
            "S.E. Mean".into(),
            format!("{} CI Lower", ci_pct(alpha)),
            format!("{} CI Upper", ci_pct(alpha)),
            "t".into(),
            "df".into(),
            "Sig. (2-tailed)".into(),
        ],
    );

    for (pair_no, &(a, b)) in pairs.iter().enumerate() {
        let pair_label = format!("Pair {}", pair_no + 1);
        let uses: Vec<usize> = (0..ds.n_cases())
            .filter(|&c| {
                case_usable(ds, a, c, include_missing)
                    && case_usable(ds, b, c, include_missing)
                    && (!listwise || listwise_usable[c])
            })
            .collect();
        let ma = subset_moments(ds, a, &uses, include_missing);
        let mb = subset_moments(ds, b, &uses, include_missing);
        let va = &ds.dict.vars[a].name;
        let vb = &ds.dict.vars[b].name;
        stats.push_row(vec![
            Cell::Text(pair_label.clone()),
            Cell::Text(va.clone()),
            count_cell(ma.n()),
            num_cell(ma.mean(), 2),
            num_cell(ma.stddev(), 2),
            num_cell(ma.se_mean(), 2),
        ]);
        stats.push_row(vec![
            Cell::Empty,
            Cell::Text(vb.clone()),
            count_cell(mb.n()),
            num_cell(mb.mean(), 2),
            num_cell(mb.stddev(), 2),
            num_cell(mb.se_mean(), 2),
        ]);

        // Difference moments.
        let mut diff = WMoments::new();
        let acol = data::num_column(ds, a).unwrap_or(&[]);
        let bcol = data::num_column(ds, b).unwrap_or(&[]);
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        let mut ws = Vec::new();
        for &c in &uses {
            if case_usable(ds, a, c, include_missing) && case_usable(ds, b, c, include_missing) {
                let w = case_weight(ds, c);
                diff.add(acol[c] - bcol[c], w);
                xs.push(acol[c]);
                ys.push(bcol[c]);
                ws.push(w);
            }
        }
        let n = diff.n();
        let r = weighted_pearson(&xs, &ys, &ws);
        let t_r = if n > 2.0 && r.is_finite() && (1.0 - r * r) > 1e-15 {
            r * ((n - 2.0) / (1.0 - r * r)).sqrt()
        } else {
            f64::NAN
        };
        corr.push_row(vec![
            Cell::Text(pair_label.clone()),
            Cell::Text(format!("{va} & {vb}")),
            count_cell(n),
            num_cell(r, 3),
            num_cell(
                if t_r.is_nan() && r.is_finite() {
                    0.0
                } else {
                    dist::t_two_tail(t_r, n - 2.0)
                },
                3,
            ),
        ]);

        let df = n - 1.0;
        let t = diff.mean() / diff.se_mean();
        let crit = dist::t_quantile_two_tail(alpha, df);
        test.push_row(vec![
            Cell::Text(pair_label),
            Cell::Text(format!("{va} - {vb}")),
            num_cell(diff.mean(), 2),
            num_cell(diff.stddev(), 2),
            num_cell(diff.se_mean(), 2),
            num_cell(diff.mean() - crit * diff.se_mean(), 2),
            num_cell(diff.mean() + crit * diff.se_mean(), 2),
            num_cell(t, 2),
            count_cell(df),
            num_cell(dist::t_two_tail(t, df), 3),
        ]);
    }

    Ok(vec![stats, corr, test])
}

/// Two-tailed p for a correlation coefficient, treating a perfect
/// correlation as p = 0 rather than dividing by zero.
pub(crate) fn corr_sig(r: f64, n: f64) -> f64 {
    if !r.is_finite() || n <= 2.0 {
        return f64::NAN;
    }
    let denom = 1.0 - r * r;
    if denom <= 1e-15 {
        return 0.0;
    }
    let t = r * ((n - 2.0) / denom).sqrt();
    dist::t_two_tail(t, n - 2.0)
}

pub(crate) fn weighted_pearson(xs: &[f64], ys: &[f64], ws: &[f64]) -> f64 {
    let sw: f64 = ws.iter().sum();
    if sw <= 0.0 {
        return f64::NAN;
    }
    let mx: f64 = xs.iter().zip(ws).map(|(x, w)| x * w).sum::<f64>() / sw;
    let my: f64 = ys.iter().zip(ws).map(|(y, w)| y * w).sum::<f64>() / sw;
    let mut sxy = 0.0;
    let mut sxx = 0.0;
    let mut syy = 0.0;
    for i in 0..xs.len() {
        sxy += ws[i] * (xs[i] - mx) * (ys[i] - my);
        sxx += ws[i] * (xs[i] - mx) * (xs[i] - mx);
        syy += ws[i] * (ys[i] - my) * (ys[i] - my);
    }
    if sxx <= 0.0 || syy <= 0.0 {
        return f64::NAN;
    }
    sxy / (sxx * syy).sqrt()
}
