//! DESCRIPTIVES: summary statistics with SPSS column order.

use stubhead_core::{Cell, Command, OutputItem, Result, Session, Table, Token};

use crate::data::{
    self, count_cell, include_user_missing, moments_for, num_cell, parse_subcommands, var_decimals,
    words, words_as_vars,
};

/// Which statistics the user asked for.
struct Stats {
    mean: bool,
    se_mean: bool,
    stddev: bool,
    variance: bool,
    kurtosis: bool,
    se_kurt: bool,
    skewness: bool,
    se_skew: bool,
    range: bool,
    min: bool,
    max: bool,
    sum: bool,
}

impl Stats {
    fn none() -> Self {
        Stats {
            mean: false,
            se_mean: false,
            stddev: false,
            variance: false,
            kurtosis: false,
            se_kurt: false,
            skewness: false,
            se_skew: false,
            range: false,
            min: false,
            max: false,
            sum: false,
        }
    }
    fn defaults() -> Self {
        Stats {
            mean: true,
            se_mean: false,
            stddev: true,
            variance: false,
            kurtosis: false,
            se_kurt: false,
            skewness: false,
            se_skew: false,
            range: false,
            min: true,
            max: true,
            sum: false,
        }
    }
    fn all() -> Self {
        Stats {
            mean: true,
            se_mean: true,
            stddev: true,
            variance: true,
            kurtosis: true,
            se_kurt: true,
            skewness: true,
            se_skew: true,
            range: true,
            min: true,
            max: true,
            sum: true,
        }
    }
    fn set(&mut self, word: &str) {
        match word {
            "ALL" => *self = Stats::all(),
            "DEFAULT" => *self = Stats::defaults(),
            "MEAN" => self.mean = true,
            "SEMEAN" | "SE" => self.se_mean = true,
            "STDDEV" | "STD" => self.stddev = true,
            "VARIANCE" | "VAR" => self.variance = true,
            "KURTOSIS" | "KURT" => self.kurtosis = true,
            "SEKURT" => self.se_kurt = true,
            "SKEWNESS" | "SKEW" => self.skewness = true,
            "SESKEW" => self.se_skew = true,
            "RANGE" => self.range = true,
            "MINIMUM" | "MIN" => self.min = true,
            "MAXIMUM" | "MAX" => self.max = true,
            "SUM" => self.sum = true,
            _ => {}
        }
    }
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let tables = {
        let data = session.active();
        build(data, command, include_missing)?
    };
    for table in tables {
        session.emit(OutputItem::Table(table));
    }
    Ok(())
}

fn build(
    data: &stubhead_core::Dataset,
    command: &Command,
    include_missing: bool,
) -> Result<Vec<Table>> {
    let subs = parse_subcommands(&command.tokens);

    let mut vars = words_as_vars(data, &subs.body);
    if let Some(tokens) = subs.get("VARIABLES").or_else(|| subs.get("VAR")) {
        for idx in words_as_vars(data, tokens) {
            if !vars.contains(&idx) {
                vars.push(idx);
            }
        }
    }
    // `ALL` expands to every numeric variable.
    if subs.body.iter().any(|t: &Token| t.is_word("ALL"))
        || subs
            .get("VARIABLES")
            .is_some_and(|t| t.iter().any(|x| x.is_word("ALL")))
    {
        for (idx, var) in data.dict.vars.iter().enumerate() {
            if var.is_numeric() && !vars.contains(&idx) {
                vars.push(idx);
            }
        }
    }
    if vars.is_empty() {
        return Err(stubhead_core::Error::semantic(
            "DESCRIPTIVES: no variables named",
        ));
    }

    let mut stats = Stats::defaults();
    if let Some(tokens) = subs.get("STATISTICS") {
        let ws = words(tokens);
        if !ws.is_empty() {
            stats = Stats::none();
            for word in ws {
                stats.set(&word);
            }
        }
    }
    let listwise = subs
        .get("MISSING")
        .is_some_and(|tokens| data::has_word(tokens, "LISTWISE"));

    let mut columns = vec!["".to_string(), "N".to_string()];
    if stats.mean {
        columns.push("Mean".into());
    }
    if stats.se_mean {
        columns.push("S.E. Mean".into());
    }
    if stats.stddev {
        columns.push("Std Dev".into());
    }
    if stats.variance {
        columns.push("Variance".into());
    }
    if stats.kurtosis {
        columns.push("Kurtosis".into());
    }
    if stats.se_kurt {
        columns.push("S.E. Kurt".into());
    }
    if stats.skewness {
        columns.push("Skewness".into());
    }
    if stats.se_skew {
        columns.push("S.E. Skew".into());
    }
    if stats.range {
        columns.push("Range".into());
    }
    if stats.min {
        columns.push("Minimum".into());
    }
    if stats.max {
        columns.push("Maximum".into());
    }
    if stats.sum {
        columns.push("Sum".into());
    }

    let mut table = Table::new("Descriptive Statistics", columns);
    let listwise_cases: Option<Vec<usize>> = if listwise {
        Some(
            (0..data.n_cases())
                .filter(|&c| {
                    vars.iter()
                        .all(|&v| data::case_usable(data, v, c, include_missing))
                })
                .collect(),
        )
    } else {
        None
    };
    for &idx in &vars {
        let var = &data.dict.vars[idx];
        // PSPP derives DESCRIPTIVES precision from the variable's format:
        // mean/variance/sum carry format decimals + 2, S.E./Std Dev + 3,
        // minimum and maximum print exactly as the variable does.
        let d = var_decimals(data, idx);
        let m = if let Some(ref cases) = listwise_cases {
            let mut m = data::WMoments::new();
            if let Some(values) = data::num_column(data, idx) {
                for &c in cases {
                    m.add(values[c], data::case_weight(data, c));
                }
            }
            m
        } else {
            moments_for(data, idx, include_missing)
        };
        let mut row = vec![Cell::Text(var.name.clone()), count_cell(m.n())];
        if stats.mean {
            row.push(num_cell(m.mean(), 2 + d));
        }
        if stats.se_mean {
            row.push(num_cell(m.se_mean(), 3 + d));
        }
        if stats.stddev {
            row.push(num_cell(m.stddev(), 3 + d));
        }
        if stats.variance {
            row.push(num_cell(m.variance(), 2 + d));
        }
        if stats.kurtosis {
            row.push(num_cell(m.kurtosis_unbiased(), 2 + d));
        }
        if stats.se_kurt {
            row.push(num_cell(m.se_kurtosis(), 2 + d));
        }
        if stats.skewness {
            row.push(num_cell(m.skewness_unbiased(), 2 + d));
        }
        if stats.se_skew {
            row.push(num_cell(m.se_skewness(), 2 + d));
        }
        if stats.range && m.n() > 0.0 {
            row.push(num_cell(m.range(), 2 + d));
        } else if stats.range {
            row.push(Cell::Text(".".into()));
        }
        if stats.min {
            row.push(num_cell(if m.n() > 0.0 { m.min } else { f64::NAN }, d));
        }
        if stats.max {
            row.push(num_cell(if m.n() > 0.0 { m.max } else { f64::NAN }, d));
        }
        if stats.sum {
            row.push(num_cell(
                if m.n() > 0.0 { m.sum() } else { f64::NAN },
                2 + d,
            ));
        }
        table.push_row(row);
    }

    let valid = data::listwise_n(data, &vars, include_missing);
    let total: f64 = (0..data.n_cases())
        .map(|c| data::case_weight(data, c))
        .sum();
    let mut valid_row = vec![Cell::Text("Valid N (listwise)".into()), count_cell(valid)];
    let mut missing_row = vec![
        Cell::Text("Missing N (listwise)".into()),
        count_cell(total - valid),
    ];
    for _ in 1..table.column_titles.len() - 1 {
        valid_row.push(Cell::Empty);
        missing_row.push(Cell::Empty);
    }
    table.push_row(valid_row);
    table.push_row(missing_row);

    Ok(vec![table])
}
