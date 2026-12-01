//! Statistical procedures.
//!
//! `dispatch` maps a parsed command to a procedure. Procedures read the active
//! dataset and push tables into the session's output. They never mutate case
//! data (temporary transformations belong to the syntax engine).

use stubhead_core::{
    Cell, ColumnValues, Command, Error, OutputItem, Result, Session, Table, TokenKind,
};

pub fn dispatch(session: &mut Session, command: &Command) -> Result<bool> {
    match command.name.as_str() {
        "DESCRIPTIVES" => {
            descriptives(session, command)?;
            Ok(true)
        }
        "FREQUENCIES" => {
            frequencies(session, command)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Variables named in a command, honouring `ALL`.
fn variable_list(session: &Session, command: &Command) -> Result<Vec<usize>> {
    let data = session.active();
    let mut out = Vec::new();
    for token in &command.tokens {
        if let TokenKind::Word(word) = &token.kind {
            if word.eq_ignore_ascii_case("ALL") {
                out.extend(0..data.dict.vars.len());
                continue;
            }
            if let Some(idx) = data.dict.by_name(word) {
                if !out.contains(&idx) {
                    out.push(idx);
                }
            }
        }
    }
    if out.is_empty() {
        return Err(Error::semantic("no variables named"));
    }
    Ok(out)
}

struct Moments {
    n: usize,
    sum: f64,
    sum2: f64,
    sum3: f64,
    sum4: f64,
    min: f64,
    max: f64,
}

impl Moments {
    fn new() -> Self {
        Moments {
            n: 0,
            sum: 0.0,
            sum2: 0.0,
            sum3: 0.0,
            sum4: 0.0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
        }
    }
    fn add(&mut self, value: f64) {
        self.n += 1;
        self.sum += value;
        self.sum2 += value * value;
        self.sum3 += value * value * value;
        self.sum4 += value * value * value * value;
        self.min = self.min.min(value);
        self.max = self.max.max(value);
    }
    fn mean(&self) -> f64 {
        self.sum / self.n as f64
    }
    fn variance(&self) -> f64 {
        if self.n < 2 {
            return f64::NAN;
        }
        let m = self.mean();
        (self.sum2 - self.n as f64 * m * m) / (self.n as f64 - 1.0)
    }
    fn stddev(&self) -> f64 {
        self.variance().sqrt()
    }
    fn se_mean(&self) -> f64 {
        self.stddev() / (self.n as f64).sqrt()
    }
    fn skewness(&self) -> f64 {
        let n = self.n as f64;
        if self.n < 3 {
            return f64::NAN;
        }
        let m = self.mean();
        let sd = self.stddev();
        if sd == 0.0 {
            return f64::NAN;
        }
        let m3 = (self.sum3 - 3.0 * m * self.sum2 + 3.0 * m * m * self.sum - n * m * m * m) / n;
        let m2 = (self.sum2 - 2.0 * m * self.sum + n * m * m) / n;
        m3 / m2.powf(1.5)
    }
    fn kurtosis(&self) -> f64 {
        let n = self.n as f64;
        if self.n < 4 {
            return f64::NAN;
        }
        let m = self.mean();
        let m2 = (self.sum2 - 2.0 * m * self.sum + n * m * m) / n;
        let m4 = (self.sum4 - 4.0 * m * self.sum3 + 6.0 * m * m * self.sum2 - 4.0 * m * m * m * self.sum + n * m.powi(4)) / n;
        m4 / (m2 * m2) - 3.0
    }
}

fn descriptives(session: &mut Session, command: &Command) -> Result<()> {
    let vars = variable_list(session, command)?;
    let data = session.active();
    let include_missing = command
        .tokens
        .windows(2)
        .any(|w| w[0].is_word("MISSING") && w[1].is_word("INCLUDE"));
    let mut table = Table::new(
        "Descriptive Statistics",
        vec![
            String::new(),
            "N".into(),
            "Mean".into(),
            "Std Dev".into(),
            "Variance".into(),
            "Range".into(),
            "Minimum".into(),
            "Maximum".into(),
            "Sum".into(),
        ],
    );

    for &idx in &vars {
        let var = &data.dict.vars[idx];
        let values = match &data.columns[idx].values {
            ColumnValues::Num(v) => v,
            ColumnValues::Str(_) => continue,
        };
        let mut m = Moments::new();
        for &value in values {
            if value.is_nan() {
                continue;
            }
            if !include_missing && var.missing.is_missing_num(value) {
                continue;
            }
            m.add(value);
        }
        if m.n == 0 {
            table.push_row(vec![
                Cell::Text(var.name.clone()),
                Cell::Num(0.0, 0),
                Cell::Text(".".into()),
                Cell::Text(".".into()),
                Cell::Text(".".into()),
                Cell::Text(".".into()),
                Cell::Text(".".into()),
                Cell::Text(".".into()),
                Cell::Text(".".into()),
            ]);
            continue;
        }
        table.push_row(vec![
            Cell::Text(var.name.clone()),
            Cell::Num(m.n as f64, 0),
            Cell::Num(m.mean(), 2),
            Cell::Num(m.stddev(), 2),
            Cell::Num(m.variance(), 2),
            Cell::Num(m.max - m.min, 2),
            Cell::Num(m.min, 2),
            Cell::Num(m.max, 2),
            Cell::Num(m.sum, 2),
        ]);
    }

    // Listwise N.
    let n_listwise = (0..data.n_cases())
        .filter(|&case| {
            vars.iter().all(|&idx| match &data.columns[idx].values {
                ColumnValues::Num(v) => {
                    let x = v[case];
                    !x.is_nan() && (include_missing || !data.dict.vars[idx].missing.is_missing_num(x))
                }
                ColumnValues::Str(_) => true,
            })
        })
        .count();
    table.push_row(vec![
        Cell::Text("Valid N (listwise)".into()),
        Cell::Num(n_listwise as f64, 0),
    ]);
    table.push_row(vec![
        Cell::Text("Missing N (listwise)".into()),
        Cell::Num((data.n_cases() - n_listwise) as f64, 0),
    ]);
    session.emit(OutputItem::Table(table));
    Ok(())
}

fn frequencies(session: &mut Session, command: &Command) -> Result<()> {
    let vars = variable_list(session, command)?;
    let data = session.active();
    let mut tables = Vec::new();
    for &idx in &vars {
        let var = &data.dict.vars[idx];
        let mut table = Table::new(
            format!("{}", var.name),
            vec!["".into(), "Frequency".into(), "Percent".into(), "Valid Percent".into(), "Cumulative Percent".into()],
        );
        let values = match &data.columns[idx].values {
            ColumnValues::Num(v) => v,
            ColumnValues::Str(_) => continue,
        };
        let mut buckets: Vec<(f64, usize)> = Vec::new();
        let mut total = 0usize;
        for &value in values {
            if value.is_nan() {
                continue;
            }
            total += 1;
            if let Some(entry) = buckets.iter_mut().find(|(v, _)| *v == value) {
                entry.1 += 1;
            } else {
                buckets.push((value, 1));
            }
        }
        buckets.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut cumulative = 0usize;
        for (value, count) in &buckets {
            cumulative += count;
            let label = var
                .value_labels
                .as_ref()
                .and_then(|vl| vl.get_num(*value))
                .map(|s| s.to_string())
                .unwrap_or_else(|| var.print_format.format_num(*value).unwrap_or_default());
            table.push_row(vec![
                Cell::Text(label),
                Cell::Num(*count as f64, 0),
                Cell::Num(100.0 * *count as f64 / total.max(1) as f64, 1),
                Cell::Num(100.0 * *count as f64 / total.max(1) as f64, 1),
                Cell::Num(100.0 * cumulative as f64 / total.max(1) as f64, 1),
            ]);
        }
        table.push_row(vec![
            Cell::Text("Total".into()),
            Cell::Num(total as f64, 0),
            Cell::Num(100.0, 1),
            Cell::Num(100.0, 1),
            Cell::Num(100.0, 1),
        ]);
        tables.push(table);
    }
    for table in tables {
        session.emit(OutputItem::Table(table));
    }
    Ok(())
}
