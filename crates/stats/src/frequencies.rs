//! FREQUENCIES: frequency tables, percentages and summary statistics.

use stubhead_core::{
    Cell, Chart, ChartKind, ChartSeries, ColumnValues, Command, OutputItem, Result, Session, Table,
};

use crate::data::{
    self, case_usable, case_weight, count_cell, include_user_missing, is_sysmiss, moments_for,
    num_cell, numeric_label, parse_subcommands, spss_pct_cell as pct_cell, string_label,
    var_display, words, words_as_vars,
};
use crate::graph;

#[derive(Default)]
struct StatSel {
    mean: bool,
    se_mean: bool,
    median: bool,
    mode: bool,
    stddev: bool,
    variance: bool,
    range: bool,
    min: bool,
    max: bool,
    sum: bool,
    skewness: bool,
    se_skew: bool,
    kurtosis: bool,
    se_kurt: bool,
}

impl StatSel {
    fn all() -> Self {
        StatSel {
            mean: true,
            se_mean: true,
            median: true,
            mode: true,
            stddev: true,
            variance: true,
            range: true,
            min: true,
            max: true,
            sum: true,
            skewness: true,
            se_skew: true,
            kurtosis: true,
            se_kurt: true,
        }
    }
    fn set(&mut self, word: &str) {
        match word {
            "ALL" => *self = StatSel::all(),
            "MEAN" => self.mean = true,
            "SEMEAN" | "SE" => self.se_mean = true,
            "MEDIAN" => self.median = true,
            "MODE" => self.mode = true,
            "STDDEV" | "STD" => self.stddev = true,
            "VARIANCE" | "VAR" => self.variance = true,
            "RANGE" => self.range = true,
            "MINIMUM" | "MIN" => self.min = true,
            "MAXIMUM" | "MAX" => self.max = true,
            "SUM" => self.sum = true,
            "SKEWNESS" | "SKEW" => self.skewness = true,
            "SESKEW" => self.se_skew = true,
            "KURTOSIS" | "KURT" => self.kurtosis = true,
            "SEKURT" => self.se_kurt = true,
            _ => {}
        }
    }
    fn any(&self) -> bool {
        self.mean
            || self.se_mean
            || self.median
            || self.mode
            || self.stddev
            || self.variance
            || self.range
            || self.min
            || self.max
            || self.sum
            || self.skewness
            || self.se_skew
            || self.kurtosis
            || self.se_kurt
    }
}

fn weighted_median(mut values: Vec<(f64, f64)>) -> f64 {
    values.retain(|(v, w)| *w > 0.0 && !is_sysmiss(*v));
    values.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let total: f64 = values.iter().map(|(_, w)| *w).sum();
    if total <= 0.0 {
        return f64::NAN;
    }
    let half = total / 2.0;
    let mut cum = 0.0;
    for (i, (value, weight)) in values.iter().enumerate() {
        cum += weight;
        if (cum - half).abs() < 1e-12 {
            if let Some((next, _)) = values.get(i + 1) {
                return (value + next) / 2.0;
            }
            return *value;
        }
        if cum > half {
            return *value;
        }
    }
    values.last().map(|(v, _)| *v).unwrap_or(f64::NAN)
}

fn weighted_mode(values: &[(f64, f64)]) -> f64 {
    let mut buckets: Vec<(f64, f64)> = Vec::new();
    for &(value, weight) in values {
        if weight <= 0.0 || is_sysmiss(value) {
            continue;
        }
        if let Some(entry) = buckets.iter_mut().find(|(v, _)| *v == value) {
            entry.1 += weight;
        } else {
            buckets.push((value, weight));
        }
    }
    buckets
        .into_iter()
        .max_by(|a, b| {
            a.1.partial_cmp(&b.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal))
        })
        .map(|(v, _)| v)
        .unwrap_or(f64::NAN)
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let items = {
        let data = session.active();
        build(data, command, include_missing)?
    };
    for item in items {
        session.emit(item);
    }
    Ok(())
}

fn weighted_percentile(pairs: &[(f64, f64)], p: f64, compatible: bool) -> f64 {
    let mut vals: Vec<(f64, f64)> = pairs
        .iter()
        .copied()
        .filter(|(v, w)| *w > 0.0 && !is_sysmiss(*v))
        .collect();
    if vals.is_empty() {
        return f64::NAN;
    }
    vals.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Collapse identical values.
    let mut agg: Vec<(f64, f64)> = Vec::new();
    for (v, w) in vals {
        if let Some(last) = agg.last_mut()
            && last.0 == v
        {
            last.1 += w;
        } else {
            agg.push((v, w));
        }
    }
    let total: f64 = agg.iter().map(|(_, w)| *w).sum();
    if total <= 0.0 {
        return f64::NAN;
    }
    if p <= 0.0 {
        return agg[0].0;
    }
    if p >= 100.0 {
        return agg[agg.len() - 1].0;
    }
    let q = p / 100.0;
    let tp = if compatible {
        (total + 1.0) * q
    } else {
        (total - 1.0) * q + 1.0
    };
    if tp <= 1.0 {
        return agg[0].0;
    }
    if tp >= total {
        return agg[agg.len() - 1].0;
    }
    let mut cum = 0.0;
    for i in 0..agg.len() {
        let prev_cum = cum;
        cum += agg[i].1;
        if tp <= cum {
            if i > 0 && tp < prev_cum + 1.0 {
                let frac = tp - prev_cum;
                return agg[i - 1].0 + frac * (agg[i].0 - agg[i - 1].0);
            }
            return agg[i].0;
        }
    }
    agg[agg.len() - 1].0
}

fn parse_limit(tokens: &[stubhead_core::Token]) -> Option<usize> {
    for (i, tok) in tokens.iter().enumerate() {
        if tok.is_word("LIMIT") {
            for t in &tokens[i + 1..] {
                match t.kind {
                    stubhead_core::TokenKind::Number(n) if n >= 0.0 => return Some(n as usize),
                    stubhead_core::TokenKind::Punct('(') | stubhead_core::TokenKind::Punct('=') => {
                        continue;
                    }
                    _ => break,
                }
            }
        }
    }
    None
}

fn freq_count_cell(data: &stubhead_core::Dataset, value: f64) -> Cell {
    if let Some(w_idx) = data.dict.weight {
        let dec = data.dict.vars[w_idx].print_format.decimals;
        if dec > 0 {
            return num_cell(value, dec);
        }
    }
    count_cell(value)
}

fn build(
    data: &stubhead_core::Dataset,
    command: &Command,
    include_missing: bool,
) -> Result<Vec<OutputItem>> {
    let subs = parse_subcommands(&command.tokens);

    let mut vars = words_as_vars(data, &subs.body);
    for key in ["VARIABLES", "VARIABLE", "VAR"] {
        if let Some(tokens) = subs.get(key) {
            for idx in words_as_vars(data, tokens) {
                if !vars.contains(&idx) {
                    vars.push(idx);
                }
            }
        }
    }
    if vars.is_empty() {
        return Err(stubhead_core::Error::semantic(
            "FREQUENCIES: no variables named",
        ));
    }

    let mut stats = StatSel::default();
    let has_stats_sub = subs.has("STATISTICS");
    let mut stats_none = false;
    if let Some(tokens) = subs.get("STATISTICS") {
        let ws = words(tokens);
        if ws.is_empty() {
            stats.mean = true;
            stats.stddev = true;
            stats.min = true;
            stats.max = true;
        }
        for word in ws {
            if word == "NONE" {
                stats_none = true;
                stats = StatSel::default();
            } else if word == "DEFAULT" {
                stats.mean = true;
                stats.stddev = true;
                stats.min = true;
                stats.max = true;
            } else {
                stats.set(&word);
            }
        }
    }

    let mut percentiles: Vec<f64> = Vec::new();
    for tokens in subs.get_all("PERCENTILES") {
        for tok in tokens {
            if let stubhead_core::TokenKind::Number(p) = tok.kind
                && (0.0..=100.0).contains(&p)
            {
                percentiles.push(p);
            }
        }
    }
    for tokens in subs.get_all("NTILES") {
        for tok in tokens {
            if let stubhead_core::TokenKind::Number(n) = tok.kind {
                let k = n.round() as usize;
                if k >= 2 {
                    for i in 0..=k {
                        percentiles.push(100.0 * (i as f64) / (k as f64));
                    }
                }
            }
        }
    }
    percentiles.sort_by(|a, b| a.total_cmp(b));
    percentiles.dedup_by(|a, b| (*a - *b).abs() < 1e-3);

    if !percentiles.is_empty() && !has_stats_sub && !stats_none {
        stats.mean = true;
        stats.stddev = true;
        stats.min = true;
        stats.max = true;
    }

    let compatible_pct = subs
        .get("ALGORITHM")
        .is_some_and(|t| t.iter().any(|x| x.is_word("COMPATIBLE")));

    let notable = subs
        .get("FORMAT")
        .is_some_and(|t| t.iter().any(|x| x.is_word("NOTABLE")));
    let limit = subs.get("FORMAT").and_then(parse_limit);
    let want_barchart = subs.has("BARCHART");
    let bar_pct = subs
        .get("BARCHART")
        .is_some_and(|t| t.iter().any(|x| x.is_word("PERCENT") || x.is_word("PCT")));
    let want_histogram = subs.has("HISTOGRAM");

    let mut out: Vec<OutputItem> = Vec::new();

    if stats.any() || !percentiles.is_empty() {
        let mut header = vec!["".into(), "".into()];
        for &idx in &vars {
            header.push(data.dict.vars[idx].name.clone());
        }
        let mut table = Table::new("Statistics", header);
        let total: f64 = (0..data.n_cases()).map(|c| case_weight(data, c)).sum();
        let all_moments: Vec<_> = vars
            .iter()
            .map(|&idx| moments_for(data, idx, include_missing))
            .collect();
        let all_pairs: Vec<Vec<(f64, f64)>> = vars
            .iter()
            .map(|&idx| {
                let mut pairs = Vec::new();
                if let Some(values) = data::num_column(data, idx) {
                    for (case, &value) in values.iter().enumerate() {
                        if case_usable(data, idx, case, include_missing) {
                            pairs.push((value, case_weight(data, case)));
                        }
                    }
                }
                pairs
            })
            .collect();

        let mut valid_row = vec![Cell::Text("N".into()), Cell::Text("Valid".into())];
        let mut miss_row = vec![Cell::Empty, Cell::Text("Missing".into())];
        for m in &all_moments {
            valid_row.push(freq_count_cell(data, m.n()));
            miss_row.push(freq_count_cell(data, (total - m.n()).max(0.0)));
        }
        table.push_row(valid_row);
        table.push_row(miss_row);

        let mut push_stat = |label: &str, f: &dyn Fn(usize) -> f64| {
            let mut row = vec![Cell::Text(label.into()), Cell::Empty];
            for vi in 0..vars.len() {
                row.push(num_cell(f(vi), 2));
            }
            table.push_row(row);
        };

        if stats.mean {
            push_stat("Mean", &|i| all_moments[i].mean());
        }
        if stats.se_mean {
            push_stat("S.E. Mean", &|i| all_moments[i].se_mean());
        }
        if stats.median {
            push_stat("Median", &|i| weighted_median(all_pairs[i].clone()));
        }
        if stats.mode {
            push_stat("Mode", &|i| weighted_mode(&all_pairs[i]));
        }
        if stats.stddev {
            push_stat("Std Dev", &|i| all_moments[i].stddev());
        }
        if stats.variance {
            push_stat("Variance", &|i| all_moments[i].variance());
        }
        if stats.kurtosis {
            push_stat("Kurtosis", &|i| all_moments[i].kurtosis_unbiased());
        }
        if stats.se_kurt {
            push_stat("S.E. Kurt", &|i| all_moments[i].se_kurtosis());
        }
        if stats.skewness {
            push_stat("Skewness", &|i| all_moments[i].skewness_unbiased());
        }
        if stats.se_skew {
            push_stat("S.E. Skew", &|i| all_moments[i].se_skewness());
        }
        if stats.range {
            push_stat("Range", &|i| {
                if all_moments[i].n() > 0.0 {
                    all_moments[i].range()
                } else {
                    f64::NAN
                }
            });
        }
        if stats.min {
            push_stat("Minimum", &|i| {
                if all_moments[i].n() > 0.0 {
                    all_moments[i].min
                } else {
                    f64::NAN
                }
            });
        }
        if stats.max {
            push_stat("Maximum", &|i| {
                if all_moments[i].n() > 0.0 {
                    all_moments[i].max
                } else {
                    f64::NAN
                }
            });
        }
        if stats.sum {
            push_stat("Sum", &|i| {
                if all_moments[i].n() > 0.0 {
                    all_moments[i].sum()
                } else {
                    f64::NAN
                }
            });
        }
        for (pi, &p) in percentiles.iter().enumerate() {
            let mut row = vec![
                if pi == 0 {
                    Cell::Text("Percentiles".into())
                } else {
                    Cell::Empty
                },
                count_cell(p.round()),
            ];
            for pairs in &all_pairs {
                row.push(num_cell(weighted_percentile(pairs, p, compatible_pct), 2));
            }
            table.push_row(row);
        }
        out.push(OutputItem::Table(table));
    }

    for &idx in &vars {
        let var = &data.dict.vars[idx];
        let total: f64 = (0..data.n_cases()).map(|c| case_weight(data, c)).sum();
        let mut counts: Vec<(f64, String, f64)> = Vec::new();
        let mut missing: Vec<(String, f64)> = Vec::new();
        let mut valid_total = 0.0f64;
        let mut system_missing = 0.0f64;

        match &data.columns[idx].values {
            ColumnValues::Num(values) => {
                for (case, &value) in values.iter().enumerate() {
                    let weight = case_weight(data, case);
                    if weight <= 0.0 {
                        continue;
                    }
                    if is_sysmiss(value) {
                        system_missing += weight;
                        continue;
                    }
                    if !include_missing && var.missing.is_missing_num(value) {
                        let label = numeric_label(data, idx, value);
                        if let Some(entry) = missing.iter_mut().find(|(l, _)| *l == label) {
                            entry.1 += weight;
                        } else {
                            missing.push((label, weight));
                        }
                        continue;
                    }
                    valid_total += weight;
                    let label = numeric_label(data, idx, value);
                    if let Some(entry) = counts.iter_mut().find(|(v, _, _)| *v == value) {
                        entry.2 += weight;
                    } else {
                        counts.push((value, label, weight));
                    }
                }
                counts.sort_by(|a, b| a.0.total_cmp(&b.0));
            }
            ColumnValues::Str(values) => {
                for (case, value) in values.iter().enumerate() {
                    let weight = case_weight(data, case);
                    if weight <= 0.0 {
                        continue;
                    }
                    let Some(value) = value else {
                        system_missing += weight;
                        continue;
                    };
                    if !include_missing && var.missing.is_missing_str(value) {
                        let label = string_label(data, idx, value);
                        if let Some(entry) = missing.iter_mut().find(|(l, _)| *l == label) {
                            entry.1 += weight;
                        } else {
                            missing.push((label, weight));
                        }
                        continue;
                    }
                    valid_total += weight;
                    let label = string_label(data, idx, value);
                    let ordinal = counts.len() as f64;
                    if let Some(entry) = counts.iter_mut().find(|(_, l, _)| l == &label) {
                        entry.2 += weight;
                    } else {
                        counts.push((ordinal, label, weight));
                    }
                }
                counts.sort_by(|a, b| a.1.cmp(&b.1));
            }
        }
        let counts: Vec<(String, f64)> = counts
            .into_iter()
            .map(|(_, label, count)| (label, count))
            .collect();

        let within_limit = limit.is_none_or(|max_n| counts.len() <= max_n);
        if !notable && within_limit {
            let mut table = Table::new(
                var.name.clone(),
                vec![
                    "".into(),
                    "".into(),
                    "Frequency".into(),
                    "Percent".into(),
                    "Valid Percent".into(),
                    "Cumulative Percent".into(),
                ],
            );
            let mut cumulative = 0.0;
            for (i, (label, count)) in counts.iter().enumerate() {
                cumulative += count;
                table.push_row(vec![
                    Cell::Text(if i == 0 {
                        "Valid".into()
                    } else {
                        String::new()
                    }),
                    Cell::Text(label.clone()),
                    freq_count_cell(data, *count),
                    pct_cell(100.0 * count / total.max(1e-300)),
                    pct_cell(100.0 * count / valid_total.max(1e-300)),
                    pct_cell(100.0 * cumulative / valid_total.max(1e-300)),
                ]);
            }
            let mut first_missing = true;
            if system_missing > 0.0 {
                table.push_row(vec![
                    Cell::Text(if first_missing {
                        "Missing".into()
                    } else {
                        String::new()
                    }),
                    Cell::Text("System".into()),
                    freq_count_cell(data, system_missing),
                    pct_cell(100.0 * system_missing / total.max(1e-300)),
                    Cell::Empty,
                    Cell::Empty,
                ]);
                first_missing = false;
            }
            for (label, count) in &missing {
                table.push_row(vec![
                    Cell::Text(if first_missing {
                        "Missing".into()
                    } else {
                        String::new()
                    }),
                    Cell::Text(label.clone()),
                    freq_count_cell(data, *count),
                    pct_cell(100.0 * count / total.max(1e-300)),
                    Cell::Empty,
                    Cell::Empty,
                ]);
                first_missing = false;
            }
            table.push_row(vec![
                Cell::Text("Total".into()),
                Cell::Empty,
                freq_count_cell(data, total),
                pct_cell(100.0),
                Cell::Empty,
                Cell::Empty,
            ]);
            out.push(OutputItem::Table(table));
        }

        if want_barchart && !counts.is_empty() {
            let x_label = var_display(data, idx);
            let y_label = if bar_pct { "Percent" } else { "Frequency" };
            let cats: Vec<String> = counts.iter().map(|(l, _)| l.clone()).collect();
            let xs: Vec<f64> = (0..counts.len()).map(|i| i as f64).collect();
            let ys: Vec<f64> = counts
                .iter()
                .map(|(_, c)| {
                    if bar_pct {
                        100.0 * c / valid_total.max(1e-300)
                    } else {
                        *c
                    }
                })
                .collect();
            let chart = Chart::new(ChartKind::Bar, x_label.clone(), x_label, y_label).with_series(
                ChartSeries {
                    name: y_label.into(),
                    categories: cats,
                    x: xs,
                    y: ys,
                },
            );
            out.push(OutputItem::Chart(chart));
        }

        if want_histogram
            && data::num_column(data, idx).is_some()
            && let Ok((chart, _)) = graph::build_histogram_chart(data, idx, include_missing)
        {
            out.push(OutputItem::Chart(chart));
        }
    }

    Ok(out)
}
