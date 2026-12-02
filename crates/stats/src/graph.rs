//! GRAPH: structured chart generation (`BAR`, `LINE`, `HISTOGRAM`,
//! `SCATTERPLOT`) emitting `OutputItem::Chart` via `stubhead_core::{Chart,
//! ChartKind, ChartSeries}` plus a concise summary table.

use stubhead_core::{
    Cell, Chart, ChartKind, ChartSeries, ColumnValues, Command, Dataset, Error, Result, Session,
    Table, Token, TokenKind,
};

use crate::data::{
    WMoments, case_usable, case_weight, count_cell, include_user_missing, is_sysmiss, num_cell,
    num_column, numeric_label, parse_subcommands, string_label, var_display,
};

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
enum AggKind {
    Count,
    Pct,
    Mean(usize),
    Sum(usize),
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let (chart, summary_table) = {
        let ds = session.active();
        build(ds, command, include_missing)?
    };
    if let Some(table) = summary_table {
        session.table(table);
    }
    session.chart(chart);
    Ok(())
}

/// Build a histogram chart from a numeric variable's valid weighted values.
/// Shared with `FREQUENCIES /HISTOGRAM`.
pub(crate) fn build_histogram_chart(
    ds: &Dataset,
    var_idx: usize,
    include_missing: bool,
) -> Result<(Chart, Table)> {
    let col = num_column(ds, var_idx).ok_or_else(|| {
        Error::semantic(format!(
            "Histogram requires numeric variable '{}'",
            ds.dict.vars[var_idx].name
        ))
    })?;
    let mut vals: Vec<(f64, f64)> = Vec::new();
    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    let mut total_w = 0.0;
    for (c, &v) in col.iter().enumerate() {
        let w = case_weight(ds, c);
        if w > 0.0 && case_usable(ds, var_idx, c, include_missing) && !is_sysmiss(v) {
            vals.push((v, w));
            min_v = min_v.min(v);
            max_v = max_v.max(v);
            total_w += w;
        }
    }
    if vals.is_empty() {
        return Err(Error::semantic("Histogram: no valid cases"));
    }

    let n_bins = if (max_v - min_v).abs() < 1e-12 {
        1usize
    } else {
        ((1.0 + total_w.max(1.0).log2()).ceil() as usize).clamp(5, 20)
    };
    let width = if n_bins == 1 {
        1.0
    } else {
        (max_v - min_v) / n_bins as f64
    };

    let mut counts = vec![0.0; n_bins];
    let mut midpoints = Vec::with_capacity(n_bins);
    let mut labels = Vec::with_capacity(n_bins);
    for b in 0..n_bins {
        let lo = if n_bins == 1 {
            min_v - 0.5
        } else {
            min_v + b as f64 * width
        };
        let hi = lo + width;
        midpoints.push(0.5 * (lo + hi));
        labels.push(format!("{lo:.2} - {hi:.2}"));
    }
    for &(v, w) in &vals {
        let idx = if n_bins == 1 {
            0
        } else {
            (((v - min_v) / width).floor() as usize).min(n_bins - 1)
        };
        counts[idx] += w;
    }

    let x_label = var_display(ds, var_idx);
    let title = format!("Histogram of {x_label}");
    let chart = Chart::new(ChartKind::Histogram, title.clone(), x_label, "Frequency").with_series(
        ChartSeries {
            name: "Frequency".into(),
            categories: labels.clone(),
            x: midpoints.clone(),
            y: counts.clone(),
        },
    );

    let mut table = Table::new(
        title,
        vec!["Bin".into(), "Midpoint".into(), "Frequency".into()],
    );
    for i in 0..n_bins {
        table.push_row(vec![
            Cell::Text(labels[i].clone()),
            num_cell(midpoints[i], 2),
            count_cell(counts[i]),
        ]);
    }
    Ok((chart, table))
}

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<(Chart, Option<Table>)> {
    let subs = parse_subcommands(&command.tokens);

    if let Some(toks) = subs.get("BAR") {
        let (chart, table) = build_cat_chart(ds, toks, ChartKind::Bar, include_missing)?;
        return Ok((chart, Some(table)));
    }
    if let Some(toks) = subs.get("LINE") {
        let (chart, table) = build_cat_chart(ds, toks, ChartKind::Line, include_missing)?;
        return Ok((chart, Some(table)));
    }
    if let Some(toks) = subs.get("HISTOGRAM") {
        let var = first_var(ds, toks)
            .ok_or_else(|| Error::semantic("GRAPH /HISTOGRAM: variable required"))?;
        let (chart, table) = build_histogram_chart(ds, var, include_missing)?;
        return Ok((chart, Some(table)));
    }
    if let Some(toks) = subs.get("SCATTERPLOT") {
        let chart = build_scatter_chart(ds, toks, include_missing)?;
        return Ok((chart, None));
    }
    if let Some(toks) = subs.get("BOXPLOT") {
        let chart = build_boxplot_chart(ds, toks, include_missing)?;
        return Ok((chart, None));
    }
    if let Some(toks) = subs.get("QQPLOT").or_else(|| subs.get("NPPLOT")) {
        let chart = build_qqplot_chart(ds, toks, include_missing)?;
        return Ok((chart, None));
    }

    Err(Error::semantic(
        "GRAPH: expected /BAR, /LINE, /HISTOGRAM, /SCATTERPLOT, /BOXPLOT, or /QQPLOT",
    ))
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

fn parse_agg(ds: &Dataset, tokens: &[Token]) -> Result<(AggKind, usize)> {
    // Expect `[ (SIMPLE) ] [=] AGG [ (yvar) ] BY xvar`.
    let by_pos = tokens
        .iter()
        .position(|t| t.is_word("BY"))
        .ok_or_else(|| Error::semantic("GRAPH: expected `... BY catvar`"))?;
    let lhs = &tokens[..by_pos];
    let rhs = &tokens[by_pos + 1..];
    let x_var =
        first_var(ds, rhs).ok_or_else(|| Error::semantic("GRAPH: missing category variable"))?;

    // Skip up to and including `=` if present.
    let agg_slice = if let Some(eq) = lhs
        .iter()
        .position(|t| matches!(t.kind, TokenKind::Punct('=')))
    {
        &lhs[eq + 1..]
    } else {
        lhs
    };

    for (i, tok) in agg_slice.iter().enumerate() {
        if let TokenKind::Word(w) = &tok.kind {
            match w.to_ascii_uppercase().as_str() {
                "COUNT" => return Ok((AggKind::Count, x_var)),
                "PCT" | "PERCENT" => return Ok((AggKind::Pct, x_var)),
                "MEAN" => {
                    let y = first_var(ds, &agg_slice[i + 1..])
                        .ok_or_else(|| Error::semantic("GRAPH: MEAN(var) requires a variable"))?;
                    return Ok((AggKind::Mean(y), x_var));
                }
                "SUM" => {
                    let y = first_var(ds, &agg_slice[i + 1..])
                        .ok_or_else(|| Error::semantic("GRAPH: SUM(var) requires a variable"))?;
                    return Ok((AggKind::Sum(y), x_var));
                }
                _ => {}
            }
        }
    }
    Ok((AggKind::Count, x_var))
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

fn build_cat_chart(
    ds: &Dataset,
    tokens: &[Token],
    kind: ChartKind,
    include_missing: bool,
) -> Result<(Chart, Table)> {
    let (agg, x_var) = parse_agg(ds, tokens)?;

    let y_col = match agg {
        AggKind::Mean(y) | AggKind::Sum(y) => Some(
            num_column(ds, y)
                .ok_or_else(|| Error::semantic("GRAPH: summary variable must be numeric"))?,
        ),
        _ => None,
    };

    let mut keys: Vec<CatKey> = Vec::new();
    let mut valid_cases = Vec::new();
    for c in 0..ds.n_cases() {
        if case_weight(ds, c) <= 0.0 {
            continue;
        }
        let Some(k) = case_key(ds, x_var, c, include_missing) else {
            continue;
        };
        if let AggKind::Mean(y) | AggKind::Sum(y) = agg
            && !case_usable(ds, y, c, include_missing)
        {
            continue;
        }
        if !keys.contains(&k) {
            keys.push(k);
        }
        valid_cases.push(c);
    }
    keys.sort_by(|a, b| a.cmp_key(b));

    let total_w: f64 = valid_cases.iter().map(|&c| case_weight(ds, c)).sum();
    let mut categories = Vec::with_capacity(keys.len());
    let mut xs = Vec::with_capacity(keys.len());
    let mut ys = Vec::with_capacity(keys.len());

    for (idx, key) in keys.iter().enumerate() {
        let lbl = match key {
            CatKey::Num(x) => numeric_label(ds, x_var, *x),
            CatKey::Str(s) => string_label(ds, x_var, s),
        };
        let x_coord = match key {
            CatKey::Num(x) => *x,
            CatKey::Str(_) => idx as f64,
        };
        let val = match agg {
            AggKind::Count => valid_cases
                .iter()
                .filter(|&&c| case_key(ds, x_var, c, include_missing).as_ref() == Some(key))
                .map(|&c| case_weight(ds, c))
                .sum::<f64>(),
            AggKind::Pct => {
                let cnt: f64 = valid_cases
                    .iter()
                    .filter(|&&c| case_key(ds, x_var, c, include_missing).as_ref() == Some(key))
                    .map(|&c| case_weight(ds, c))
                    .sum();
                if total_w > 0.0 {
                    100.0 * cnt / total_w
                } else {
                    0.0
                }
            }
            AggKind::Mean(_) | AggKind::Sum(_) => {
                let col = y_col.expect("numeric");
                let mut m = WMoments::new();
                for &c in &valid_cases {
                    if case_key(ds, x_var, c, include_missing).as_ref() == Some(key) {
                        m.add(col[c], case_weight(ds, c));
                    }
                }
                if matches!(agg, AggKind::Mean(_)) {
                    m.mean()
                } else {
                    m.sum()
                }
            }
        };
        categories.push(lbl);
        xs.push(x_coord);
        ys.push(val);
    }

    let x_label = var_display(ds, x_var);
    let y_label = match agg {
        AggKind::Count => "Count".into(),
        AggKind::Pct => "Percent".into(),
        AggKind::Mean(y) => format!("Mean {}", var_display(ds, y)),
        AggKind::Sum(y) => format!("Sum {}", var_display(ds, y)),
    };
    let kind_name = match kind {
        ChartKind::Bar => "Bar Chart",
        ChartKind::Line => "Line Chart",
        _ => "Chart",
    };
    let title = format!("{kind_name}: {y_label} by {x_label}");
    let chart = Chart::new(kind, title.clone(), x_label.clone(), y_label.clone()).with_series(
        ChartSeries {
            name: y_label.clone(),
            categories: categories.clone(),
            x: xs,
            y: ys.clone(),
        },
    );

    let mut table = Table::new(title, vec![x_label, y_label]);
    for (cat, &val) in categories.iter().zip(&ys) {
        let cell = match agg {
            AggKind::Count => count_cell(val),
            _ => num_cell(val, 2),
        };
        table.push_row(vec![Cell::Text(cat.clone()), cell]);
    }
    Ok((chart, table))
}

fn build_scatter_chart(ds: &Dataset, tokens: &[Token], include_missing: bool) -> Result<Chart> {
    let with_pos = tokens
        .iter()
        .position(|t| t.is_word("WITH"))
        .ok_or_else(|| Error::semantic("GRAPH /SCATTERPLOT: expected `xvar WITH yvar`"))?;
    let x_var =
        first_var(ds, &tokens[..with_pos]).ok_or_else(|| Error::semantic("GRAPH: missing xvar"))?;
    let y_var = first_var(ds, &tokens[with_pos + 1..])
        .ok_or_else(|| Error::semantic("GRAPH: missing yvar"))?;
    let x_col = num_column(ds, x_var)
        .ok_or_else(|| Error::semantic("GRAPH /SCATTERPLOT: xvar must be numeric"))?;
    let y_col = num_column(ds, y_var)
        .ok_or_else(|| Error::semantic("GRAPH /SCATTERPLOT: yvar must be numeric"))?;

    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for c in 0..ds.n_cases() {
        if case_weight(ds, c) > 0.0
            && case_usable(ds, x_var, c, include_missing)
            && case_usable(ds, y_var, c, include_missing)
        {
            xs.push(x_col[c]);
            ys.push(y_col[c]);
        }
    }

    let xl = var_display(ds, x_var);
    let yl = var_display(ds, y_var);
    let title = format!("Scatterplot: {yl} vs {xl}");
    let chart = Chart::new(ChartKind::Scatter, title, xl, yl.clone()).with_series(ChartSeries {
        name: yl,
        categories: Vec::new(),
        x: xs,
        y: ys,
    });
    Ok(chart)
}

fn sorted_weighted_vals(
    ds: &Dataset,
    var: usize,
    cases: &[usize],
    include_missing: bool,
) -> Vec<(f64, f64)> {
    let Some(col) = num_column(ds, var) else {
        return Vec::new();
    };
    let mut pairs: Vec<(f64, f64)> = Vec::new();
    for &c in cases {
        let w = case_weight(ds, c);
        if w > 0.0 && case_usable(ds, var, c, include_missing) && !is_sysmiss(col[c]) {
            pairs.push((col[c], w));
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
    distinct
}

fn build_boxplot_chart(ds: &Dataset, tokens: &[Token], include_missing: bool) -> Result<Chart> {
    let (y_var, f_var) = if let Some(by_pos) = tokens.iter().position(|t| t.is_word("BY")) {
        let yv = first_var(ds, &tokens[..by_pos])
            .ok_or_else(|| Error::semantic("GRAPH /BOXPLOT: missing value variable"))?;
        let fv = first_var(ds, &tokens[by_pos + 1..])
            .ok_or_else(|| Error::semantic("GRAPH /BOXPLOT: missing grouping variable"))?;
        (yv, Some(fv))
    } else {
        let yv = first_var(ds, tokens)
            .ok_or_else(|| Error::semantic("GRAPH /BOXPLOT: variable required"))?;
        (yv, None)
    };
    if num_column(ds, y_var).is_none() {
        return Err(Error::semantic("GRAPH /BOXPLOT: variable must be numeric"));
    }

    let y_lbl = var_display(ds, y_var);
    match f_var {
        None => {
            let all_cases: Vec<usize> = (0..ds.n_cases()).collect();
            let sorted = sorted_weighted_vals(ds, y_var, &all_cases, include_missing);
            if sorted.is_empty() {
                return Err(Error::semantic("GRAPH /BOXPLOT: no valid cases"));
            }
            let series = crate::examine::boxplot_series(y_lbl.clone(), &sorted);
            Ok(
                Chart::new(ChartKind::Boxplot, format!("Boxplot of {y_lbl}"), "", y_lbl)
                    .with_series(series),
            )
        }
        Some(fv) => {
            let mut keys: Vec<CatKey> = Vec::new();
            for c in 0..ds.n_cases() {
                if case_weight(ds, c) > 0.0
                    && let Some(k) = case_key(ds, fv, c, include_missing)
                    && !keys.contains(&k)
                {
                    keys.push(k);
                }
            }
            keys.sort_by(|a, b| a.cmp_key(b));
            let f_lbl = var_display(ds, fv);
            let mut chart = Chart::new(
                ChartKind::Boxplot,
                format!("Boxplot of {y_lbl} by {f_lbl}"),
                f_lbl,
                y_lbl,
            );
            for key in &keys {
                let glbl = match key {
                    CatKey::Num(x) => numeric_label(ds, fv, *x),
                    CatKey::Str(s) => string_label(ds, fv, s),
                };
                let grp_cases: Vec<usize> = (0..ds.n_cases())
                    .filter(|&c| case_key(ds, fv, c, include_missing).as_ref() == Some(key))
                    .collect();
                let sorted = sorted_weighted_vals(ds, y_var, &grp_cases, include_missing);
                if !sorted.is_empty() {
                    chart = chart.with_series(crate::examine::boxplot_series(glbl, &sorted));
                }
            }
            if chart.series.is_empty() {
                return Err(Error::semantic("GRAPH /BOXPLOT: no valid cases"));
            }
            Ok(chart)
        }
    }
}

fn build_qqplot_chart(ds: &Dataset, tokens: &[Token], include_missing: bool) -> Result<Chart> {
    let var =
        first_var(ds, tokens).ok_or_else(|| Error::semantic("GRAPH /QQPLOT: variable required"))?;
    if num_column(ds, var).is_none() {
        return Err(Error::semantic("GRAPH /QQPLOT: variable must be numeric"));
    }
    let all_cases: Vec<usize> = (0..ds.n_cases()).collect();
    let sorted = sorted_weighted_vals(ds, var, &all_cases, include_missing);
    if sorted.is_empty() {
        return Err(Error::semantic("GRAPH /QQPLOT: no valid cases"));
    }
    let lbl = var_display(ds, var);
    let series = crate::examine::qqplot_series(lbl.clone(), &sorted);
    Ok(Chart::new(
        ChartKind::QqPlot,
        format!("Normal Q-Q Plot of {lbl}"),
        "Expected Normal",
        lbl,
    )
    .with_series(series))
}
