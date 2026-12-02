//! EXAMINE: exploratory descriptives, 5% trimmed mean, IQR, skewness/kurtosis
//! (unbiased G1/G2 with SE), percentiles (HAVERAGE/WAVERAGE/ROUND/EMPIRICAL/
//! AEMPIRICAL + Tukey's Hinges), and extreme values with case numbers.

use stubhead_core::{
    Cell, Chart, ChartKind, ChartSeries, ColumnValues, Command, Dataset, Error, OutputItem, Result,
    Session, Table, Token, TokenKind,
};

use crate::data::{
    WMoments, case_usable, case_weight, count_cell, expand_var_list, has_word,
    include_user_missing, is_sysmiss, num_cell, num_column, numbers, numeric_label,
    parse_subcommands, spss_pct_cell, string_label, var_display, words,
};
use crate::dist;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PercentileMethod {
    Haverage,
    Waverage,
    Round,
    Empirical,
    Aempirical,
}

impl PercentileMethod {
    fn label(self) -> &'static str {
        match self {
            PercentileMethod::Haverage => "Weighted Average(Definition 1)",
            PercentileMethod::Waverage => "Weighted Average(Definition 2)",
            PercentileMethod::Round => "Weighted Average(Definition 3)",
            PercentileMethod::Empirical => "Empirical Distribution",
            PercentileMethod::Aempirical => "Empirical Distribution with Averaging",
        }
    }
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

fn parse_extreme_count(tokens: &[Token]) -> usize {
    for (i, tok) in tokens.iter().enumerate() {
        if tok.is_word("EXTREME") {
            for t in &tokens[i + 1..] {
                match t.kind {
                    TokenKind::Punct('(') => continue,
                    TokenKind::Number(v) if v >= 1.0 => return v.round() as usize,
                    _ => break,
                }
            }
            return 5;
        }
    }
    5
}

fn parse_percentiles_spec(tokens: &[Token]) -> (Vec<f64>, PercentileMethod) {
    let mut pcts: Vec<f64> = Vec::new();
    let mut in_parens = false;
    for t in tokens {
        match t.kind {
            TokenKind::Punct('(') => in_parens = true,
            TokenKind::Punct(')') => in_parens = false,
            TokenKind::Number(v) if in_parens && v > 0.0 && v < 100.0 => pcts.push(v),
            _ => {}
        }
    }
    if pcts.is_empty() {
        pcts = vec![5.0, 10.0, 25.0, 50.0, 75.0, 90.0, 95.0];
    }
    let mut method = PercentileMethod::Haverage;
    for w in words(tokens) {
        match w.as_str() {
            "HAVERAGE" => method = PercentileMethod::Haverage,
            "WAVERAGE" => method = PercentileMethod::Waverage,
            "ROUND" => method = PercentileMethod::Round,
            "EMPIRICAL" => method = PercentileMethod::Empirical,
            "AEMPIRICAL" => method = PercentileMethod::Aempirical,
            _ => {}
        }
    }
    (pcts, method)
}

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<OutputItem>> {
    let subs = parse_subcommands(&command.tokens);

    // Variable spec may be in body, `/VARIABLES=...`, or bare `/x ...` (PSPP allows `EXAMINE /x`).
    let mut var_tokens: Vec<Token> = if !subs.body.is_empty() {
        subs.body.clone()
    } else if let Some(t) = subs.get("VARIABLES") {
        t.to_vec()
    } else {
        let known = [
            "STATISTICS",
            "PERCENTILES",
            "CINTERVAL",
            "MISSING",
            "PLOT",
            "TOTAL",
            "NOTOTAL",
            "COMPARE",
            "ID",
        ];
        let mut found = Vec::new();
        for (k, t) in &subs.subs {
            if !known.iter().any(|kw| k.eq_ignore_ascii_case(kw)) && ds.dict.by_name(k).is_some() {
                found.push(Token {
                    kind: TokenKind::Word(k.clone()),
                    line: command.line,
                });
                found.extend_from_slice(t);
                break;
            }
        }
        found
    };

    // Strip optional leading `VARIABLES =`.
    if var_tokens
        .first()
        .is_some_and(|t| t.is_word("VARIABLES") || t.is_word("VARIABLE"))
    {
        var_tokens.remove(0);
        if var_tokens
            .first()
            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
        {
            var_tokens.remove(0);
        }
    }

    let (deps, factor) = if let Some(by_pos) = var_tokens.iter().position(|t| t.is_word("BY")) {
        let d = expand_var_list(ds, &var_tokens[..by_pos]);
        let f = expand_var_list(ds, &var_tokens[by_pos + 1..]);
        (d, f.into_iter().next())
    } else {
        (expand_var_list(ds, &var_tokens), None)
    };

    if deps.is_empty() {
        return Err(Error::semantic("EXAMINE: no dependent variables named"));
    }
    for &dep in &deps {
        if num_column(ds, dep).is_none() {
            return Err(Error::semantic(format!(
                "EXAMINE: variable '{}' must be numeric",
                ds.dict.vars[dep].name
            )));
        }
    }

    let has_stats_sub = subs.has("STATISTICS");
    let has_pct_sub = subs.has("PERCENTILES");
    let _ = (has_stats_sub, has_pct_sub);
    let mut want_desc = false;
    let mut want_extreme = false;
    let mut extreme_n = 5usize;
    if let Some(toks) = subs.get("STATISTICS") {
        let ws = words(toks);
        if ws.is_empty() {
            want_desc = true;
        }
        for w in &ws {
            match w.as_str() {
                "DESCRIPTIVES" | "DESC" => want_desc = true,
                "EXTREME" => {
                    want_extreme = true;
                    extreme_n = parse_extreme_count(toks);
                }
                "ALL" => {
                    want_desc = true;
                    want_extreme = true;
                    extreme_n = 5;
                }
                "NONE" => {
                    want_desc = false;
                    want_extreme = false;
                }
                _ => {}
            }
        }
    }

    let (pct_list, pct_method, want_pct) = if let Some(toks) = subs.get("PERCENTILES") {
        if has_word(toks, "NONE") {
            (Vec::new(), PercentileMethod::Haverage, false)
        } else {
            let (p, m) = parse_percentiles_spec(toks);
            (p, m, true)
        }
    } else {
        (Vec::new(), PercentileMethod::Haverage, false)
    };

    let ci_pct = subs
        .get("CINTERVAL")
        .and_then(|t| numbers(t).into_iter().next())
        .map(|v| if v <= 1.0 { v * 100.0 } else { v })
        .filter(|&v| v > 0.0 && v < 100.0)
        .unwrap_or(95.0);
    let alpha = 1.0 - ci_pct / 100.0;

    let listwise = !subs
        .get("MISSING")
        .is_some_and(|t| has_word(t, "PAIRWISE") || has_word(t, "REPORT"));

    let plot_words = subs.get("PLOT").map(words).unwrap_or_default();
    let plot_none = plot_words.iter().any(|w| w == "NONE");
    let plot_all = !plot_none && plot_words.iter().any(|w| w == "ALL");
    let want_boxplot = !plot_none && (plot_all || plot_words.iter().any(|w| w == "BOXPLOT"));
    let want_qq = !plot_none
        && (plot_all
            || plot_words
                .iter()
                .any(|w| w == "NPPLOT" || w == "QQPLOT" || w == "NORMAL"));

    let mut tables = Vec::new();
    let mut charts = Vec::new();
    match factor {
        None => {
            emit_ungrouped(
                &mut tables,
                &mut charts,
                ds,
                &deps,
                include_missing,
                listwise,
                want_desc,
                want_extreme,
                extreme_n,
                want_pct,
                &pct_list,
                pct_method,
                ci_pct,
                alpha,
                want_boxplot,
                want_qq,
            );
        }
        Some(fvar) => {
            emit_grouped(
                &mut tables,
                &mut charts,
                ds,
                &deps,
                fvar,
                include_missing,
                listwise,
                want_desc,
                want_extreme,
                extreme_n,
                want_pct,
                &pct_list,
                pct_method,
                ci_pct,
                alpha,
                want_boxplot,
                want_qq,
            );
        }
    }
    let mut out: Vec<OutputItem> = tables.into_iter().map(OutputItem::Table).collect();
    out.extend(charts.into_iter().map(OutputItem::Chart));
    Ok(out)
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

fn exam_count_cell(ds: &Dataset, value: f64) -> Cell {
    if let Some(w_idx) = ds.dict.weight {
        let dec = ds.dict.vars[w_idx].print_format.decimals;
        if dec > 0 {
            return num_cell(value, dec);
        }
    }
    count_cell(value)
}

#[allow(clippy::too_many_arguments)]
fn emit_ungrouped(
    out: &mut Vec<Table>,
    charts: &mut Vec<Chart>,
    ds: &Dataset,
    deps: &[usize],
    include_missing: bool,
    listwise: bool,
    want_desc: bool,
    want_extreme: bool,
    extreme_n: usize,
    want_pct: bool,
    pct_list: &[f64],
    pct_method: PercentileMethod,
    ci_pct: f64,
    alpha: f64,
    want_boxplot: bool,
    want_qq: bool,
) {
    let total_w: f64 = (0..ds.n_cases()).map(|c| case_weight(ds, c)).sum();

    let listwise_ok: Vec<bool> = (0..ds.n_cases())
        .map(|c| deps.iter().all(|&d| case_usable(ds, d, c, include_missing)))
        .collect();

    // Case Processing Summary
    let mut cps = Table::new(
        "Case Processing Summary",
        vec![
            "".into(),
            "Cases".into(),
            "".into(),
            "".into(),
            "".into(),
            "".into(),
            "".into(),
        ],
    );
    cps.push_row(vec![
        Cell::Empty,
        Cell::Text("Valid".into()),
        Cell::Empty,
        Cell::Text("Missing".into()),
        Cell::Empty,
        Cell::Text("Total".into()),
        Cell::Empty,
    ]);
    cps.push_row(vec![
        Cell::Empty,
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
    ]);

    let mut per_dep_cases: Vec<Vec<usize>> = Vec::with_capacity(deps.len());
    for &dep in deps {
        let valid: Vec<usize> = (0..ds.n_cases())
            .filter(|&c| {
                case_weight(ds, c) > 0.0
                    && case_usable(ds, dep, c, include_missing)
                    && (!listwise || listwise_ok[c])
            })
            .collect();
        let vw: f64 = valid.iter().map(|&c| case_weight(ds, c)).sum();
        let mw = (total_w - vw).max(0.0);
        cps.push_row(vec![
            Cell::Text(var_display(ds, dep)),
            exam_count_cell(ds, vw),
            spss_pct_cell(if total_w > 0.0 {
                100.0 * vw / total_w
            } else {
                0.0
            }),
            exam_count_cell(ds, mw),
            spss_pct_cell(if total_w > 0.0 {
                100.0 * mw / total_w
            } else {
                0.0
            }),
            exam_count_cell(ds, total_w),
            spss_pct_cell(if total_w > 0.0 { 100.0 } else { 0.0 }),
        ]);
        per_dep_cases.push(valid);
    }
    out.push(cps);

    if want_extreme {
        let mut t = Table::new(
            "Extreme Values",
            vec![
                "".into(),
                "".into(),
                "".into(),
                "Case Number".into(),
                "Value".into(),
            ],
        );
        for (i, &dep) in deps.iter().enumerate() {
            push_extreme_rows(
                &mut t,
                ds,
                dep,
                var_display(ds, dep),
                None,
                &per_dep_cases[i],
                extreme_n,
            );
        }
        out.push(t);
    }

    if want_desc {
        let mut t = Table::new(
            "Descriptives",
            vec![
                "".into(),
                "".into(),
                "".into(),
                "Statistic".into(),
                "Std. Error".into(),
            ],
        );
        for (i, &dep) in deps.iter().enumerate() {
            let dec = ds.dict.vars[dep].print_format.decimals;
            let (m, sorted) = collect_moments_and_sorted(ds, dep, &per_dep_cases[i]);
            push_desc_rows(
                &mut t,
                var_display(ds, dep),
                None,
                &m,
                &sorted,
                ci_pct,
                alpha,
                dec,
            );
        }
        out.push(t);
    }

    if want_pct && !pct_list.is_empty() {
        let mut hdr = vec!["".into(), "".into(), "Percentiles".into()];
        for _ in 1..pct_list.len() {
            hdr.push(String::new());
        }
        let mut t = Table::new("Percentiles", hdr);
        let mut sub = vec![Cell::Empty, Cell::Empty];
        for &p in pct_list {
            sub.push(if (p - p.round()).abs() < 1e-9 {
                count_cell(p)
            } else {
                num_cell(p, 1)
            });
        }
        t.push_row(sub);
        for (i, &dep) in deps.iter().enumerate() {
            let (_, sorted) = collect_moments_and_sorted(ds, dep, &per_dep_cases[i]);
            push_percentile_rows(
                &mut t,
                var_display(ds, dep),
                None,
                &sorted,
                pct_list,
                pct_method,
            );
        }
        out.push(t);
    }

    if want_boxplot {
        for (i, &dep) in deps.iter().enumerate() {
            let (_, sorted) = collect_moments_and_sorted(ds, dep, &per_dep_cases[i]);
            if !sorted.is_empty() {
                let lbl = var_display(ds, dep);
                let series = boxplot_series(lbl.clone(), &sorted);
                let chart = Chart::new(ChartKind::Boxplot, format!("Boxplot of {lbl}"), "", lbl)
                    .with_series(series);
                charts.push(chart);
            }
        }
    }

    if want_qq {
        for (i, &dep) in deps.iter().enumerate() {
            let (_, sorted) = collect_moments_and_sorted(ds, dep, &per_dep_cases[i]);
            if !sorted.is_empty() {
                let lbl = var_display(ds, dep);
                let series = qqplot_series(lbl.clone(), &sorted);
                let chart = Chart::new(
                    ChartKind::QqPlot,
                    format!("Normal Q-Q Plot of {lbl}"),
                    "Expected Normal",
                    lbl,
                )
                .with_series(series);
                charts.push(chart);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_grouped(
    out: &mut Vec<Table>,
    charts: &mut Vec<Chart>,
    ds: &Dataset,
    deps: &[usize],
    fvar: usize,
    include_missing: bool,
    listwise: bool,
    want_desc: bool,
    want_extreme: bool,
    extreme_n: usize,
    want_pct: bool,
    pct_list: &[f64],
    pct_method: PercentileMethod,
    ci_pct: f64,
    alpha: f64,
    want_boxplot: bool,
    want_qq: bool,
) {
    let mut keys: Vec<CatKey> = Vec::new();
    for c in 0..ds.n_cases() {
        if case_weight(ds, c) > 0.0
            && let Some(k) = case_key(ds, fvar, c, include_missing)
            && !keys.contains(&k)
        {
            keys.push(k);
        }
    }
    keys.sort_by(|a, b| a.cmp_key(b));

    let factor_lbl = var_display(ds, fvar);
    let listwise_ok: Vec<bool> = (0..ds.n_cases())
        .map(|c| deps.iter().all(|&d| case_usable(ds, d, c, include_missing)))
        .collect();

    // Case Processing Summary
    let mut cps = Table::new(
        "Case Processing Summary",
        vec![
            "".into(),
            factor_lbl.clone(),
            "Cases".into(),
            "".into(),
            "".into(),
            "".into(),
            "".into(),
            "".into(),
        ],
    );
    cps.push_row(vec![
        Cell::Empty,
        Cell::Empty,
        Cell::Text("Valid".into()),
        Cell::Empty,
        Cell::Text("Missing".into()),
        Cell::Empty,
        Cell::Text("Total".into()),
        Cell::Empty,
    ]);
    cps.push_row(vec![
        Cell::Empty,
        Cell::Empty,
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
    ]);

    // Store (dep_idx, group_label, valid_cases)
    let mut grouped_cases: Vec<(usize, String, Vec<usize>)> = Vec::new();
    for &dep in deps {
        let dep_lbl = var_display(ds, dep);
        for (gi, key) in keys.iter().enumerate() {
            let glbl = key_label(ds, fvar, key);
            let group_all: Vec<usize> = (0..ds.n_cases())
                .filter(|&c| {
                    case_weight(ds, c) > 0.0
                        && case_key(ds, fvar, c, include_missing).as_ref() == Some(key)
                })
                .collect();
            let valid: Vec<usize> = group_all
                .iter()
                .copied()
                .filter(|&c| {
                    case_usable(ds, dep, c, include_missing) && (!listwise || listwise_ok[c])
                })
                .collect();
            let tot_w: f64 = group_all.iter().map(|&c| case_weight(ds, c)).sum();
            let val_w: f64 = valid.iter().map(|&c| case_weight(ds, c)).sum();
            let mis_w = (tot_w - val_w).max(0.0);
            cps.push_row(vec![
                if gi == 0 {
                    Cell::Text(dep_lbl.clone())
                } else {
                    Cell::Empty
                },
                Cell::Text(glbl.clone()),
                count_cell(val_w),
                spss_pct_cell(if tot_w > 0.0 {
                    100.0 * val_w / tot_w
                } else {
                    0.0
                }),
                count_cell(mis_w),
                spss_pct_cell(if tot_w > 0.0 {
                    100.0 * mis_w / tot_w
                } else {
                    0.0
                }),
                count_cell(tot_w),
                spss_pct_cell(if tot_w > 0.0 { 100.0 } else { 0.0 }),
            ]);
            grouped_cases.push((dep, glbl, valid));
        }
    }
    out.push(cps);

    if want_desc {
        let mut t = Table::new(
            "Descriptives",
            vec![
                "".into(),
                factor_lbl.clone(),
                "".into(),
                "".into(),
                "Statistic".into(),
                "Std. Error".into(),
            ],
        );
        let mut prev_dep: Option<usize> = None;
        for (dep, glbl, cases) in &grouped_cases {
            let dep_lbl = if prev_dep == Some(*dep) {
                String::new()
            } else {
                prev_dep = Some(*dep);
                var_display(ds, *dep)
            };
            let dec = ds.dict.vars[*dep].print_format.decimals;
            let (m, sorted) = collect_moments_and_sorted(ds, *dep, cases);
            push_desc_rows(
                &mut t,
                dep_lbl,
                Some(glbl.clone()),
                &m,
                &sorted,
                ci_pct,
                alpha,
                dec,
            );
        }
        out.push(t);
    }

    if want_pct && !pct_list.is_empty() {
        let mut hdr = vec![
            "".into(),
            factor_lbl.clone(),
            "".into(),
            "Percentiles".into(),
        ];
        for _ in 1..pct_list.len() {
            hdr.push(String::new());
        }
        let mut t = Table::new("Percentiles", hdr);
        let mut sub = vec![Cell::Empty, Cell::Empty, Cell::Empty];
        for &p in pct_list {
            sub.push(if (p - p.round()).abs() < 1e-9 {
                count_cell(p)
            } else {
                num_cell(p, 1)
            });
        }
        t.push_row(sub);
        let mut prev_dep: Option<usize> = None;
        for (dep, glbl, cases) in &grouped_cases {
            let dep_lbl = if prev_dep == Some(*dep) {
                String::new()
            } else {
                prev_dep = Some(*dep);
                var_display(ds, *dep)
            };
            let (_, sorted) = collect_moments_and_sorted(ds, *dep, cases);
            push_percentile_rows(
                &mut t,
                dep_lbl,
                Some(glbl.clone()),
                &sorted,
                pct_list,
                pct_method,
            );
        }
        out.push(t);
    }

    if want_extreme {
        let mut t = Table::new(
            "Extreme Values",
            vec![
                "".into(),
                factor_lbl,
                "".into(),
                "".into(),
                "Case Number".into(),
                "Value".into(),
            ],
        );
        let mut prev_dep: Option<usize> = None;
        for (dep, glbl, cases) in &grouped_cases {
            let dep_lbl = if prev_dep == Some(*dep) {
                String::new()
            } else {
                prev_dep = Some(*dep);
                var_display(ds, *dep)
            };
            push_extreme_rows(
                &mut t,
                ds,
                *dep,
                dep_lbl,
                Some(glbl.clone()),
                cases,
                extreme_n,
            );
        }
        out.push(t);
    }

    let factor_lbl_chart = var_display(ds, fvar);
    if want_boxplot {
        for &dep in deps {
            let dep_lbl = var_display(ds, dep);
            let mut chart = Chart::new(
                ChartKind::Boxplot,
                format!("Boxplot of {dep_lbl} by {factor_lbl_chart}"),
                factor_lbl_chart.clone(),
                dep_lbl,
            );
            for (d, glbl, cases) in &grouped_cases {
                if *d == dep {
                    let (_, sorted) = collect_moments_and_sorted(ds, dep, cases);
                    if !sorted.is_empty() {
                        chart = chart.with_series(boxplot_series(glbl.clone(), &sorted));
                    }
                }
            }
            if !chart.series.is_empty() {
                charts.push(chart);
            }
        }
    }

    if want_qq {
        for (dep, glbl, cases) in &grouped_cases {
            let (_, sorted) = collect_moments_and_sorted(ds, *dep, cases);
            if !sorted.is_empty() {
                let dep_lbl = var_display(ds, *dep);
                let series = qqplot_series(glbl.clone(), &sorted);
                let chart = Chart::new(
                    ChartKind::QqPlot,
                    format!("Normal Q-Q Plot of {dep_lbl} ({glbl})"),
                    "Expected Normal",
                    dep_lbl,
                )
                .with_series(series);
                charts.push(chart);
            }
        }
    }
}

/// Consolidated sorted distinct values `(value, total_weight)` along with `WMoments`.
fn collect_moments_and_sorted(
    ds: &Dataset,
    dep: usize,
    cases: &[usize],
) -> (WMoments, Vec<(f64, f64)>) {
    let col = num_column(ds, dep).unwrap_or(&[]);
    let mut m = WMoments::new();
    let mut pairs: Vec<(f64, f64)> = Vec::with_capacity(cases.len());
    for &c in cases {
        let w = case_weight(ds, c);
        let x = col[c];
        if w > 0.0 && !is_sysmiss(x) {
            m.add(x, w);
            pairs.push((x, w));
        }
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut distinct: Vec<(f64, f64)> = Vec::new();
    for (x, w) in pairs {
        if let Some(last) = distinct.last_mut()
            && (last.0 - x).abs() == 0.0
        {
            last.1 += w;
        } else {
            distinct.push((x, w));
        }
    }
    (m, distinct)
}

#[allow(clippy::too_many_arguments)]
fn push_desc_rows(
    table: &mut Table,
    dep_lbl: String,
    group_lbl: Option<String>,
    m: &WMoments,
    sorted: &[(f64, f64)],
    ci_pct: f64,
    alpha: f64,
    dec: u8,
) {
    let df = m.n() - 1.0;
    let crit = if df > 0.0 {
        dist::t_quantile_two_tail(alpha, df)
    } else {
        f64::NAN
    };
    let hw = crit * m.se_mean();
    let ci_lo = m.mean() - hw;
    let ci_hi = m.mean() + hw;
    let trimmed = trimmed_mean_5pct(sorted);
    let q25 = spss_percentile(sorted, 0.25, PercentileMethod::Haverage);
    let median = spss_percentile(sorted, 0.50, PercentileMethod::Haverage);
    let q75 = spss_percentile(sorted, 0.75, PercentileMethod::Haverage);
    let iqr = q75 - q25;
    let ci_label = if (ci_pct - ci_pct.round()).abs() < 1e-6 {
        format!("{}% Confidence Interval for Mean", ci_pct.round() as u32)
    } else {
        format!("{ci_pct:.1}% Confidence Interval for Mean")
    };

    let make_row = |first: bool, c1: &str, c2: &str, stat: Cell, se: Cell| -> Vec<Cell> {
        let mut r = Vec::new();
        if first && !dep_lbl.is_empty() {
            r.push(Cell::Text(dep_lbl.clone()));
        } else {
            r.push(Cell::Empty);
        }
        if let Some(ref g) = group_lbl {
            if first {
                r.push(Cell::Text(g.clone()));
            } else {
                r.push(Cell::Empty);
            }
        }
        r.push(if c1.is_empty() {
            Cell::Empty
        } else {
            Cell::Text(c1.into())
        });
        r.push(if c2.is_empty() {
            Cell::Empty
        } else {
            Cell::Text(c2.into())
        });
        r.push(stat);
        r.push(se);
        r
    };

    table.push_row(make_row(
        true,
        "Mean",
        "",
        num_cell(m.mean(), dec),
        num_cell(m.se_mean(), dec),
    ));
    table.push_row(make_row(
        false,
        &ci_label,
        "Lower Bound",
        num_cell(ci_lo, dec),
        Cell::Empty,
    ));
    table.push_row(make_row(
        false,
        "",
        "Upper Bound",
        num_cell(ci_hi, dec),
        Cell::Empty,
    ));
    table.push_row(make_row(
        false,
        "5% Trimmed Mean",
        "",
        num_cell(trimmed, dec),
        Cell::Empty,
    ));
    table.push_row(make_row(
        false,
        "Median",
        "",
        num_cell(median, dec),
        Cell::Empty,
    ));
    table.push_row(make_row(
        false,
        "Variance",
        "",
        num_cell(m.variance(), dec),
        Cell::Empty,
    ));
    table.push_row(make_row(
        false,
        "Std. Deviation",
        "",
        num_cell(m.stddev(), dec),
        Cell::Empty,
    ));
    table.push_row(make_row(
        false,
        "Minimum",
        "",
        num_cell(if m.n() > 0.0 { m.min } else { f64::NAN }, dec),
        Cell::Empty,
    ));
    table.push_row(make_row(
        false,
        "Maximum",
        "",
        num_cell(if m.n() > 0.0 { m.max } else { f64::NAN }, dec),
        Cell::Empty,
    ));
    table.push_row(make_row(
        false,
        "Range",
        "",
        num_cell(if m.n() > 0.0 { m.range() } else { f64::NAN }, dec),
        Cell::Empty,
    ));
    table.push_row(make_row(
        false,
        "Interquartile Range",
        "",
        num_cell(iqr, dec),
        Cell::Empty,
    ));
    table.push_row(make_row(
        false,
        "Skewness",
        "",
        num_cell(m.skewness_unbiased(), dec),
        num_cell(m.se_skewness(), dec),
    ));
    table.push_row(make_row(
        false,
        "Kurtosis",
        "",
        num_cell(m.kurtosis_unbiased(), dec),
        num_cell(m.se_kurtosis(), dec),
    ));
}

fn push_percentile_rows(
    table: &mut Table,
    dep_lbl: String,
    group_lbl: Option<String>,
    sorted: &[(f64, f64)],
    pct_list: &[f64],
    method: PercentileMethod,
) {
    let mut r1 = Vec::new();
    r1.push(if dep_lbl.is_empty() {
        Cell::Empty
    } else {
        Cell::Text(dep_lbl)
    });
    if let Some(g) = group_lbl {
        r1.push(Cell::Text(g));
    }
    r1.push(Cell::Text(method.label().into()));
    for &p in pct_list {
        r1.push(num_cell(spss_percentile(sorted, p / 100.0, method), 4));
    }
    table.push_row(r1);

    // Tukey's Hinges row (25%, 50%, 75% populated where present in pct_list).
    let (h25, h50, h75) = tukey_hinges(sorted);
    let mut r2 = Vec::new();
    r2.push(Cell::Empty);
    if table.column_titles.len() == pct_list.len() + 3 {
        r2.push(Cell::Empty);
    }
    r2.push(Cell::Text("Tukey's Hinges".into()));
    for &p in pct_list {
        if (p - 25.0).abs() < 1e-6 {
            r2.push(num_cell(h25, 4));
        } else if (p - 50.0).abs() < 1e-6 {
            r2.push(num_cell(h50, 4));
        } else if (p - 75.0).abs() < 1e-6 {
            r2.push(num_cell(h75, 4));
        } else {
            r2.push(Cell::Empty);
        }
    }
    table.push_row(r2);
}

fn push_extreme_rows(
    table: &mut Table,
    ds: &Dataset,
    dep: usize,
    dep_lbl: String,
    group_lbl: Option<String>,
    cases: &[usize],
    extreme_n: usize,
) {
    let col = num_column(ds, dep).unwrap_or(&[]);
    let mut items: Vec<(usize, f64)> = cases
        .iter()
        .copied()
        .filter(|&c| case_weight(ds, c) > 0.0 && !is_sysmiss(col[c]))
        .map(|c| (c + 1, col[c]))
        .collect();
    if items.is_empty() {
        return;
    }

    // Highest: descending value, then descending case number (PSPP order) or ascending?
    // Check examine.at: Highest for Aspeger: (6, 4.00), (5, 4.00), (1, 3.00).
    let mut hi = items.clone();
    hi.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    hi.truncate(extreme_n);

    // Lowest: ascending value, then ascending case number.
    items.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    items.truncate(extreme_n);

    let dec = ds.dict.vars[dep].print_format.decimals;
    let has_group = group_lbl.is_some();
    for (idx, &(case_no, val)) in hi.iter().enumerate() {
        let mut r = Vec::new();
        r.push(if idx == 0 && !dep_lbl.is_empty() {
            Cell::Text(dep_lbl.clone())
        } else {
            Cell::Empty
        });
        if has_group {
            r.push(if idx == 0 {
                Cell::Text(group_lbl.clone().unwrap_or_default())
            } else {
                Cell::Empty
            });
        }
        r.push(if idx == 0 {
            Cell::Text("Highest".into())
        } else {
            Cell::Empty
        });
        r.push(count_cell((idx + 1) as f64));
        r.push(count_cell(case_no as f64));
        r.push(num_cell(val, dec));
        table.push_row(r);
    }
    for (idx, &(case_no, val)) in items.iter().enumerate() {
        let mut r = Vec::new();
        r.push(Cell::Empty);
        if has_group {
            r.push(Cell::Empty);
        }
        r.push(if idx == 0 {
            Cell::Text("Lowest".into())
        } else {
            Cell::Empty
        });
        r.push(count_cell((idx + 1) as f64));
        r.push(count_cell(case_no as f64));
        r.push(num_cell(val, dec));
        table.push_row(r);
    }
}

/// Exact SPSS 5% trimmed mean for weighted/unweighted distinct sorted `(value, weight)` pairs.
fn trimmed_mean_5pct(sorted: &[(f64, f64)]) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let w_total: f64 = sorted.iter().map(|(_, w)| *w).sum();
    if w_total <= 0.0 {
        return f64::NAN;
    }
    if sorted.len() == 1 {
        return sorted[0].0;
    }
    let tc = 0.05 * w_total;
    let hi_cut = w_total - tc;

    let mut cum = 0.0;
    let mut trimmed_sum = 0.0;
    for &(val, w) in sorted {
        let start = cum;
        let end = cum + w;
        cum = end;
        let kept_lo = start.max(tc);
        let kept_hi = end.min(hi_cut);
        if kept_hi > kept_lo {
            trimmed_sum += (kept_hi - kept_lo) * val;
        }
    }
    trimmed_sum / (0.90 * w_total)
}

/// Evaluate SPSS percentile Definitions 1-5 at cumulative target weight `tc`.
fn eval_weighted_order_stat(sorted: &[(f64, f64)], tc: f64, method: PercentileMethod) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    if sorted.len() == 1 {
        return sorted[0].0;
    }
    let w_total: f64 = sorted.iter().map(|(_, w)| *w).sum();
    if tc <= 0.0 {
        return sorted[0].0;
    }
    if tc >= w_total {
        return sorted.last().expect("non-empty").0;
    }

    // Find k such that C_k <= tc < C_{k+1}, where C_0 = 0 and C_{i+1} = sum_{j<=i} w_j.
    let mut cum = 0.0;
    let mut k = 0usize; // number of items strictly before index k
    for (i, &(_, w)) in sorted.iter().enumerate() {
        if cum + w > tc {
            k = i;
            break;
        }
        cum += w;
        k = i + 1;
    }
    if k == 0 {
        return sorted[0].0;
    }
    if k >= sorted.len() {
        return sorted.last().expect("non-empty").0;
    }
    let y_prev = sorted[k - 1].0;
    let y_curr = sorted[k].0;
    let w_curr = sorted[k].1;
    let g = tc - cum;

    match method {
        PercentileMethod::Haverage | PercentileMethod::Waverage => {
            if w_curr >= 1.0 {
                if g >= 1.0 {
                    y_curr
                } else {
                    (1.0 - g) * y_prev + g * y_curr
                }
            } else {
                let g_star = (g / w_curr).clamp(0.0, 1.0);
                (1.0 - g_star) * y_prev + g_star * y_curr
            }
        }
        PercentileMethod::Round => {
            let thresh = if w_curr >= 1.0 { 0.5 } else { 0.5 * w_curr };
            if g < thresh { y_prev } else { y_curr }
        }
        PercentileMethod::Empirical => {
            if g.abs() < 1e-12 {
                y_prev
            } else {
                y_curr
            }
        }
        PercentileMethod::Aempirical => {
            if g.abs() < 1e-12 {
                0.5 * (y_prev + y_curr)
            } else {
                y_curr
            }
        }
    }
}

fn spss_percentile(sorted: &[(f64, f64)], p: f64, method: PercentileMethod) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let w_total: f64 = sorted.iter().map(|(_, w)| *w).sum();
    let tc = match method {
        PercentileMethod::Haverage => (w_total + 1.0) * p,
        _ => w_total * p,
    };
    eval_weighted_order_stat(sorted, tc, method)
}

/// Tukey's Hinges (25th, 50th, 75th) per SPSS EXAMINE algorithms.
fn tukey_hinges(sorted: &[(f64, f64)]) -> (f64, f64, f64) {
    if sorted.is_empty() {
        return (f64::NAN, f64::NAN, f64::NAN);
    }
    let w: f64 = sorted.iter().map(|(_, wt)| *wt).sum();
    if w <= 0.0 {
        return (f64::NAN, f64::NAN, f64::NAN);
    }
    let d_med = 0.5 * (w + 1.0);
    let d_lo = 0.5 * (d_med.floor() + 1.0);
    let d_hi = w + 1.0 - d_lo;
    (
        eval_weighted_order_stat(sorted, d_lo, PercentileMethod::Haverage),
        eval_weighted_order_stat(sorted, d_med, PercentileMethod::Haverage),
        eval_weighted_order_stat(sorted, d_hi, PercentileMethod::Haverage),
    )
}

/// Build a `ChartSeries` for `ChartKind::Boxplot`:
/// `y = [whisker_lo, q1, median, q3, whisker_hi]`, `x = outliers`.
pub(crate) fn boxplot_series(name: String, sorted: &[(f64, f64)]) -> ChartSeries {
    let q1 = spss_percentile(sorted, 0.25, PercentileMethod::Haverage);
    let median = spss_percentile(sorted, 0.50, PercentileMethod::Haverage);
    let q3 = spss_percentile(sorted, 0.75, PercentileMethod::Haverage);
    let iqr = (q3 - q1).max(0.0);
    let lo_fence = q1 - 1.5 * iqr;
    let hi_fence = q3 + 1.5 * iqr;

    let whisker_lo = sorted
        .iter()
        .find(|&&(v, _)| v >= lo_fence - 1e-12)
        .map(|&(v, _)| v)
        .unwrap_or_else(|| sorted[0].0);
    let whisker_hi = sorted
        .iter()
        .rev()
        .find(|&&(v, _)| v <= hi_fence + 1e-12)
        .map(|&(v, _)| v)
        .unwrap_or_else(|| sorted.last().unwrap().0);

    let mut outliers = Vec::new();
    for &(v, _) in sorted {
        if v < lo_fence - 1e-12 || v > hi_fence + 1e-12 {
            outliers.push(v);
        }
    }

    ChartSeries {
        name,
        categories: Vec::new(),
        x: outliers,
        y: vec![whisker_lo, q1, median, q3, whisker_hi],
    }
}

/// Inverse standard normal CDF `Phi^{-1}(p)` for `0 < p < 1`.
fn norm_ppf(p: f64) -> f64 {
    let p = p.clamp(1e-12, 1.0 - 1e-12);
    if (p - 0.5).abs() < 1e-15 {
        0.0
    } else if p > 0.5 {
        dist::norm_quantile_two_tail(2.0 * (1.0 - p))
    } else {
        -dist::norm_quantile_two_tail(2.0 * p)
    }
}

/// Build a `ChartSeries` for `ChartKind::QqPlot`:
/// `x = theoretical normal quantiles` (Blom's plotting positions), `y = observed sorted values`.
pub(crate) fn qqplot_series(name: String, sorted: &[(f64, f64)]) -> ChartSeries {
    let total_w: f64 = sorted.iter().map(|(_, w)| *w).sum();
    let mut xs = Vec::with_capacity(sorted.len());
    let mut ys = Vec::with_capacity(sorted.len());
    if total_w <= 0.0 {
        return ChartSeries {
            name,
            categories: Vec::new(),
            x: xs,
            y: ys,
        };
    }

    let mut cum = 0.0;
    for &(val, w) in sorted {
        let rank_mid = cum + 0.5 * w + 0.5;
        let p = (rank_mid - 0.375) / (total_w + 0.25);
        xs.push(norm_ppf(p));
        ys.push(val);
        cum += w;
    }

    ChartSeries {
        name,
        categories: Vec::new(),
        x: xs,
        y: ys,
    }
}
