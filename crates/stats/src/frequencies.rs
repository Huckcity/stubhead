//! FREQUENCIES: frequency tables, percentages and summary statistics.

use stubhead_core::{
    Cell, Chart, ChartKind, ChartSeries, ColumnValues, Command, OutputItem, Result, Session, Table,
};

use crate::data::{
    self, case_usable, case_weight, count_cell, include_user_missing, is_sysmiss, moments_for,
    num_cell, numeric_label, parse_subcommands, pct_cell, string_label, var_display, words,
    words_as_vars,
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
    if let Some(tokens) = subs.get("STATISTICS") {
        for word in words(tokens) {
            stats.set(&word);
        }
    }
    let notable = subs
        .get("FORMAT")
        .is_some_and(|t| t.iter().any(|x| x.is_word("NOTABLE")));
    let want_barchart = subs.has("BARCHART");
    let bar_pct = subs
        .get("BARCHART")
        .is_some_and(|t| t.iter().any(|x| x.is_word("PERCENT") || x.is_word("PCT")));
    let want_histogram = subs.has("HISTOGRAM");

    let mut out: Vec<OutputItem> = Vec::new();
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

        if !notable {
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
                    count_cell(*count),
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
                    count_cell(system_missing),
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
                    count_cell(*count),
                    pct_cell(100.0 * count / total.max(1e-300)),
                    Cell::Empty,
                    Cell::Empty,
                ]);
                first_missing = false;
            }
            table.push_row(vec![
                Cell::Text("Total".into()),
                Cell::Empty,
                count_cell(total),
                pct_cell(100.0),
                Cell::Empty,
                Cell::Empty,
            ]);
            out.push(OutputItem::Table(table));
        }

        if stats.any() {
            let mut table = Table::new("Statistics", vec!["".into(), "".into(), var.name.clone()]);
            let m = moments_for(data, idx, include_missing);
            table.push_row(vec![
                Cell::Text("N".into()),
                Cell::Text("Valid".into()),
                count_cell(m.n()),
            ]);
            table.push_row(vec![
                Cell::Empty,
                Cell::Text("Missing".into()),
                count_cell(total - m.n()),
            ]);
            let mut add = |label: &str, value: f64| {
                table.push_row(vec![
                    Cell::Text(label.into()),
                    Cell::Empty,
                    num_cell(value, 2),
                ]);
            };
            if stats.mean {
                add("Mean", m.mean());
            }
            if stats.se_mean {
                add("S.E. Mean", m.se_mean());
            }
            if stats.median || stats.mode {
                let mut pairs: Vec<(f64, f64)> = Vec::new();
                if let Some(values) = data::num_column(data, idx) {
                    for (case, &value) in values.iter().enumerate() {
                        if case_usable(data, idx, case, include_missing) {
                            pairs.push((value, case_weight(data, case)));
                        }
                    }
                }
                if stats.median {
                    add("Median", weighted_median(pairs.clone()));
                }
                if stats.mode {
                    add("Mode", weighted_mode(&pairs));
                }
            }
            if stats.stddev {
                add("Std Dev", m.stddev());
            }
            if stats.variance {
                add("Variance", m.variance());
            }
            if stats.skewness {
                add("Skewness", m.skewness());
            }
            if stats.se_skew {
                add("S.E. Skew", m.se_skewness());
            }
            if stats.kurtosis {
                add("Kurtosis", m.kurtosis());
            }
            if stats.se_kurt {
                add("S.E. Kurt", m.se_kurtosis());
            }
            if stats.range {
                add("Range", m.range());
            }
            if stats.min {
                add("Minimum", m.min);
            }
            if stats.max {
                add("Maximum", m.max);
            }
            if stats.sum {
                add("Sum", m.sum());
            }
            out.push(OutputItem::Table(table));
        }

        // PSPP prints the Statistics table before the frequency table.
        if !notable && stats.any() {
            let n = out.len();
            out.swap(n - 1, n - 2);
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
