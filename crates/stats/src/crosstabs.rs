//! CROSSTABS: contingency tables, chi-square family, measures of association,
//! kappa and McNemar.

use stubhead_core::{Cell, ColumnValues, Command, Error, OutputItem, Result, Session, Table};

use crate::data::{
    self, case_usable, case_weight, count_cell, include_user_missing, is_sysmiss, num_cell,
    numeric_label, parse_subcommands, pct_cell, string_label, words, words_as_vars,
};
use crate::dist;

#[derive(Clone, Debug, PartialEq)]
enum CatKey {
    Num(f64),
    Str(String),
}

struct Axis {
    var: usize,
    cats: Vec<CatKey>,
    labels: Vec<String>,
}

fn build_axis(
    ds: &stubhead_core::Dataset,
    idx: usize,
    cases: &[usize],
    include_missing: bool,
) -> Axis {
    let mut cats: Vec<CatKey> = Vec::new();
    let mut labels: Vec<String> = Vec::new();
    match &ds.columns[idx].values {
        ColumnValues::Num(values) => {
            for &case in cases {
                if !case_usable(ds, idx, case, include_missing) {
                    continue;
                }
                let value = values[case];
                if is_sysmiss(value) || cats.contains(&CatKey::Num(value)) {
                    continue;
                }
                cats.push(CatKey::Num(value));
                labels.push(numeric_label(ds, idx, value));
            }
            let mut order: Vec<usize> = (0..cats.len()).collect();
            order.sort_by(|&a, &b| match (&cats[a], &cats[b]) {
                (CatKey::Num(x), CatKey::Num(y)) => x.total_cmp(y),
                _ => std::cmp::Ordering::Equal,
            });
            cats = order.iter().map(|&i| cats[i].clone()).collect();
            labels = order.iter().map(|&i| labels[i].clone()).collect();
        }
        ColumnValues::Str(values) => {
            for &case in cases {
                if !case_usable(ds, idx, case, include_missing) {
                    continue;
                }
                let Some(value) = values[case].as_deref() else {
                    continue;
                };
                let key = CatKey::Str(value.to_string());
                if cats.contains(&key) {
                    continue;
                }
                cats.push(key);
                labels.push(string_label(ds, idx, value));
            }
            let mut order: Vec<usize> = (0..cats.len()).collect();
            order.sort_by(|&a, &b| match (&cats[a], &cats[b]) {
                (CatKey::Str(x), CatKey::Str(y)) => x.cmp(y),
                _ => std::cmp::Ordering::Equal,
            });
            cats = order.iter().map(|&i| cats[i].clone()).collect();
            labels = order.iter().map(|&i| labels[i].clone()).collect();
        }
    }
    Axis { var: idx, cats, labels }
}

fn cat_index(axis: &Axis, ds: &stubhead_core::Dataset, case: usize) -> Option<usize> {
    match &ds.columns[axis.var].values {
        ColumnValues::Num(values) => {
            let value = values[case];
            axis.cats.iter().position(|k| matches!(k, CatKey::Num(v) if *v == value))
        }
        ColumnValues::Str(values) => {
            let value = values[case].as_deref()?;
            axis.cats
                .iter()
                .position(|k| matches!(k, CatKey::Str(s) if s == value))
        }
    }
}

#[derive(Default)]
struct Options {
    chisq: bool,
    phi: bool,
    kappa: bool,
    mcnemar: bool,
    expected: bool,
    row_pct: bool,
    col_pct: bool,
    total_pct: bool,
    resid: bool,
    sresid: bool,
    asresid: bool,
}

fn parse_options(subs: &data::Subcommands) -> Options {
    let mut o = Options::default();
    if let Some(tokens) = subs.get("STATISTICS") {
        for word in words(tokens) {
            match word.as_str() {
                "ALL" => {
                    o.chisq = true;
                    o.phi = true;
                    o.kappa = true;
                    o.mcnemar = true;
                }
                "CHISQ" => o.chisq = true,
                "PHI" | "CC" => o.phi = true,
                "KAPPA" => o.kappa = true,
                "MCNEMAR" => o.mcnemar = true,
                _ => {}
            }
        }
    }
    if let Some(tokens) = subs.get("CELLS") {
        for word in words(tokens) {
            match word.as_str() {
                "COUNT" => {}
                "EXPECTED" => o.expected = true,
                "ROW" => o.row_pct = true,
                "COLUMN" | "COL" => o.col_pct = true,
                "TOTAL" => o.total_pct = true,
                "RESID" => o.resid = true,
                "SRESID" => o.sresid = true,
                "ASRESID" => o.asresid = true,
                "ALL" => {
                    o.expected = true;
                    o.row_pct = true;
                    o.col_pct = true;
                    o.total_pct = true;
                    o.resid = true;
                    o.sresid = true;
                    o.asresid = true;
                }
                _ => {}
            }
        }
    }
    o
}

fn ln_factorial(n: u64) -> f64 {
    // ln Gamma(n+1)
    let x = n as f64 + 1.0;
    // Inline Lanczos (matches dist's private implementation).
    const COF: [f64; 6] = [
        76.18009172947146,
        -86.50532032941677,
        24.01409824083091,
        -1.231739572450155,
        0.1208650973866179e-2,
        -0.5395239384953e-5,
    ];
    let mut y = x;
    let tmp = x + 5.5;
    let tmp = tmp - (x + 0.5) * tmp.ln();
    let mut ser = 1.000000000190015;
    for c in COF {
        y += 1.0;
        ser += c / y;
    }
    -tmp + (2.5066282746310005 * ser / x).ln()
}

fn fisher_two_tailed(a: f64, b: f64, c: f64, d: f64) -> f64 {
    let a = a.round() as i64;
    let b = b.round() as i64;
    let c = c.round() as i64;
    let d = d.round() as i64;
    if a < 0 || b < 0 || c < 0 || d < 0 {
        return f64::NAN;
    }
    let r1 = a + b;
    let r2 = c + d;
    let c1 = a + c;
    let n = r1 + r2;
    let ln_den = ln_factorial(n as u64) - ln_factorial(r1 as u64) - ln_factorial(r2 as u64);
    let prob = |k: i64| {
        if k < 0 || k > r1.min(c1) || (c1 - k) < 0 || (r1 - k) < 0 {
            return 0.0;
        }
        (ln_factorial(r1 as u64) + ln_factorial(r2 as u64) + ln_factorial(c1 as u64)
            + ln_factorial((n - c1) as u64)
            - ln_factorial(n as u64)
            - ln_factorial(k as u64)
            - ln_factorial((r1 - k) as u64)
            - ln_factorial((c1 - k) as u64)
            - ln_factorial((n - c1 - r1 + k) as u64))
            .exp()
    };
    let _ = ln_den;
    let p_obs = prob(a);
    let lo = 0.max(c1 - r2);
    let hi = r1.min(c1);
    let mut total = 0.0;
    for k in lo..=hi {
        let p = prob(k);
        if p <= p_obs * (1.0 + 1e-9) {
            total += p;
        }
    }
    total.min(1.0)
}

fn fisher_one_tailed(a: f64, b: f64, c: f64, d: f64) -> f64 {
    let a = a.round() as i64;
    let b = b.round() as i64;
    let c = c.round() as i64;
    let d = d.round() as i64;
    if a < 0 || b < 0 || c < 0 || d < 0 {
        return f64::NAN;
    }
    let r1 = a + b;
    let r2 = c + d;
    let c1 = a + c;
    let n = r1 + r2;
    let prob = |k: i64| {
        if k < 0 || k > r1.min(c1) || (c1 - k) < 0 || (r1 - k) < 0 {
            return 0.0;
        }
        (ln_factorial(r1 as u64) + ln_factorial(r2 as u64) + ln_factorial(c1 as u64)
            + ln_factorial((n - c1) as u64)
            - ln_factorial(n as u64)
            - ln_factorial(k as u64)
            - ln_factorial((r1 - k) as u64)
            - ln_factorial((c1 - k) as u64)
            - ln_factorial((n - c1 - r1 + k) as u64))
            .exp()
    };
    let lo = 0.max(c1 - r2);
    (lo..=a).map(prob).sum::<f64>().min(1.0)
}

fn mcnemar_exact(b: f64, c: f64) -> (f64, f64, f64, f64) {
    let b = b.round().max(0.0);
    let c = c.round().max(0.0);
    let n = b + c;
    if n == 0.0 {
        return (0.0, 1.0, 1.0, 1.0);
    }
    let n_int = n as u64;
    let ln_half_n = n * 0.5f64.ln();
    let prob = |k: f64| {
        let ln = ln_factorial(n_int) - ln_factorial(k as u64) - ln_factorial((n - k) as u64)
            + ln_half_n;
        ln.exp()
    };
    let p_obs = prob(b.min(c));
    let mut two = 0.0;
    for k in 0..=n_int {
        let p = prob(k as f64);
        if p <= p_obs * (1.0 + 1e-9) {
            two += p;
        }
    }
    let two = two.min(1.0);
    let one = (0..=(b.min(c) as u64)).map(|k| prob(k as f64)).sum::<f64>().min(1.0);
    (n, two, one, p_obs)
}

fn kappa_stats(table: &[Vec<f64>], n: f64) -> Option<(f64, f64, f64, f64)> {
    if n <= 0.0 || table.is_empty() || table[0].len() != table.len() {
        return None;
    }
    let k = table.len();
    let mut agree = 0.0;
    let mut row = vec![0.0; k];
    let mut col = vec![0.0; k];
    for i in 0..k {
        for j in 0..k {
            let p = table[i][j] / n;
            if i == j {
                agree += p;
            }
            row[i] += p;
            col[j] += p;
        }
    }
    let pe: f64 = (0..k).map(|i| row[i] * col[i]).sum();
    if (1.0 - pe).abs() < 1e-15 {
        return None;
    }
    let kappa = (agree - pe) / (1.0 - pe);
    let mut term_a = 0.0;
    for i in 0..k {
        let p_ii = table[i][i] / n;
        term_a += p_ii * (1.0 - (row[i] + col[i]) * (1.0 - kappa)).powi(2);
    }
    let mut term_b = 0.0;
    for i in 0..k {
        for j in 0..k {
            if i == j {
                continue;
            }
            let p = table[i][j] / n;
            term_b += p * (col[i] + row[j]).powi(2);
        }
    }
    term_b *= (1.0 - kappa).powi(2);
    let term_c = (kappa - pe * (1.0 - kappa)).powi(2);
    let var = (term_a + term_b - term_c) / (1.0 - pe).powi(2) / n;
    let ase = var.max(0.0).sqrt();
    let mut term_c0 = 0.0;
    for i in 0..k {
        term_c0 += col[i] * row[i] * (col[i] + row[i]);
    }
    let var0 = (pe + pe * pe - term_c0) / (1.0 - pe).powi(2) / n;
    let ase0 = var0.max(0.0).sqrt();
    let z = kappa / ase0;
    let p = dist::norm_two_tail(z);
    Some((kappa, ase, z, p))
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
    let opts = parse_options(&subs);

    let table_tokens: Vec<stubhead_core::Token> = subs
        .get("TABLES")
        .or_else(|| subs.get("TABLE"))
        .map(|t| t.to_vec())
        .unwrap_or_else(|| subs.body.clone());
    let by_pos = table_tokens
        .iter()
        .position(|t| t.is_word("BY"))
        .ok_or_else(|| Error::semantic("CROSSTABS: expected '<row> BY <column>'"))?;
    let row_tokens = &table_tokens[..by_pos];
    let col_tokens = &table_tokens[by_pos + 1..];
    let rows = words_as_vars(data, row_tokens);
    let cols = words_as_vars(data, col_tokens);
    if rows.is_empty() || cols.is_empty() {
        return Err(Error::semantic("CROSSTABS: no row or column variables"));
    }

    let mut out = Vec::new();
    for (&row_idx, &col_idx) in rows.iter().zip(cols.iter()) {
        crosstab(&mut out, data, row_idx, col_idx, include_missing, &opts);
    }
    Ok(out)
}

fn crosstab(
    out: &mut Vec<Table>,
    ds: &stubhead_core::Dataset,
    row_idx: usize,
    col_idx: usize,
    include_missing: bool,
    opts: &Options,
) {
    let total_weight: f64 = (0..ds.n_cases()).map(|c| case_weight(ds, c)).sum();
    let valid_cases: Vec<usize> = (0..ds.n_cases())
        .filter(|&c| {
            case_weight(ds, c) > 0.0
                && case_usable(ds, row_idx, c, include_missing)
                && case_usable(ds, col_idx, c, include_missing)
        })
        .collect();
    let axis_rows = build_axis(ds, row_idx, &valid_cases, include_missing);
    let axis_cols = build_axis(ds, col_idx, &valid_cases, include_missing);
    let nr = axis_rows.cats.len();
    let nc = axis_cols.cats.len();

    let mut cells = vec![vec![0.0f64; nc]; nr];
    let mut valid_n = 0.0;
    for &case in &valid_cases {
        let (Some(i), Some(j)) = (cat_index(&axis_rows, ds, case), cat_index(&axis_cols, ds, case))
        else {
            continue;
        };
        let w = case_weight(ds, case);
        cells[i][j] += w;
        valid_n += w;
    }

    // Case processing summary.
    let mut summary = Table::new(
        "Summary",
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
    summary.push_row(vec![
        Cell::Empty,
        Cell::Text("Valid".into()),
        Cell::Empty,
        Cell::Text("Missing".into()),
        Cell::Empty,
        Cell::Text("Total".into()),
        Cell::Empty,
    ]);
    summary.push_row(vec![
        Cell::Empty,
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
    ]);
    summary.push_row(vec![
        Cell::Text(format!(
            "{} × {}",
            ds.dict.vars[row_idx].name, ds.dict.vars[col_idx].name
        )),
        count_cell(valid_n),
        pct_cell(100.0 * valid_n / total_weight.max(1e-300)),
        count_cell(total_weight - valid_n),
        pct_cell(100.0 * (total_weight - valid_n) / total_weight.max(1e-300)),
        count_cell(total_weight),
        pct_cell(100.0),
    ]);
    out.push(summary);

    // Crosstab body.
    let mut column_titles: Vec<String> = vec!["".into(), "".into(), "".into()];
    column_titles.extend(axis_cols.labels.iter().cloned());
    column_titles.push("Total".into());
    let title = format!(
        "{} × {}",
        ds.dict.vars[row_idx].name, ds.dict.vars[col_idx].name
    );
    let mut table = Table::new(title, column_titles);

    let row_totals: Vec<f64> = cells.iter().map(|r| r.iter().sum()).collect();
    let col_totals: Vec<f64> = (0..nc)
        .map(|j| (0..nr).map(|i| cells[i][j]).sum())
        .collect();

    for (i, row_label) in axis_rows.labels.iter().enumerate() {
        let mut first = true;
        let mut push = |label: &str, values: Vec<Cell>| {
            let mut row = vec![
                if first {
                    Cell::Text(ds.dict.vars[row_idx].name.clone())
                } else {
                    Cell::Empty
                },
                if first {
                    Cell::Text(row_label.clone())
                } else {
                    Cell::Empty
                },
                Cell::Text(label.to_string()),
            ];
            row.extend(values);
            table.push_row(row);
            first = false;
        };
        push(
            "Count",
            cells[i]
                .iter()
                .map(|v| count_cell(*v))
                .chain(std::iter::once(count_cell(row_totals[i])))
                .collect(),
        );
        if opts.expected {
            push(
                "Expected",
                (0..nc)
                    .map(|j| {
                        let e = row_totals[i] * col_totals[j] / valid_n.max(1e-300);
                        num_cell(e, 2)
                    })
                    .chain(std::iter::once(num_cell(row_totals[i], 2)))
                    .collect(),
            );
        }
        if opts.row_pct {
            push(
                "Row %",
                (0..nc)
                    .map(|j| pct_cell(100.0 * cells[i][j] / row_totals[i].max(1e-300)))
                    .chain(std::iter::once(pct_cell(100.0)))
                    .collect(),
            );
        }
        if opts.col_pct {
            push(
                "Column %",
                (0..nc)
                    .map(|j| pct_cell(100.0 * cells[i][j] / col_totals[j].max(1e-300)))
                    .chain(std::iter::once(pct_cell(
                        100.0 * row_totals[i] / valid_n.max(1e-300),
                    )))
                    .collect(),
            );
        }
        if opts.total_pct {
            push(
                "Total %",
                (0..nc)
                    .map(|j| pct_cell(100.0 * cells[i][j] / valid_n.max(1e-300)))
                    .chain(std::iter::once(pct_cell(
                        100.0 * row_totals[i] / valid_n.max(1e-300),
                    )))
                    .collect(),
            );
        }
        if opts.resid || opts.sresid || opts.asresid {
            let resid: Vec<f64> = (0..nc)
                .map(|j| cells[i][j] - row_totals[i] * col_totals[j] / valid_n.max(1e-300))
                .collect();
            if opts.resid {
                push(
                    "Residual",
                    resid.iter().map(|v| num_cell(*v, 2)).chain(std::iter::once(Cell::Empty)).collect(),
                );
            }
            if opts.sresid {
                push(
                    "Std. Residual",
                    (0..nc)
                        .map(|j| {
                            let e = row_totals[i] * col_totals[j] / valid_n.max(1e-300);
                            if e > 0.0 {
                                num_cell(resid[j] / e.sqrt(), 2)
                            } else {
                                Cell::Text(".".into())
                            }
                        })
                        .chain(std::iter::once(Cell::Empty))
                        .collect(),
                );
            }
            if opts.asresid {
                push(
                    "Adjusted Residual",
                    (0..nc)
                        .map(|j| {
                            let e = row_totals[i] * col_totals[j] / valid_n.max(1e-300);
                            let factor = (1.0 - row_totals[i] / valid_n.max(1e-300))
                                * (1.0 - col_totals[j] / valid_n.max(1e-300));
                            let denom = e * factor;
                            if denom > 0.0 {
                                num_cell(resid[j] / denom.sqrt(), 2)
                            } else {
                                Cell::Text(".".into())
                            }
                        })
                        .chain(std::iter::once(Cell::Empty))
                        .collect(),
                );
            }
        }
    }

    let mut total_values: Vec<Cell> = col_totals.iter().map(|v| count_cell(*v)).collect();
    total_values.push(count_cell(valid_n));
    let mut total_row = vec![
        Cell::Text("Total".into()),
        Cell::Empty,
        Cell::Text("Count".into()),
    ];
    total_row.extend(total_values);
    table.push_row(total_row);
    if opts.expected {
        let mut expected_row = vec![
            Cell::Empty,
            Cell::Empty,
            Cell::Text("Expected".into()),
        ];
        expected_row.extend(col_totals.iter().map(|v| num_cell(*v, 2)));
        expected_row.push(num_cell(valid_n, 2));
        table.push_row(expected_row);
    }
    out.push(table);

    // Chi-square family.
    let df = if nr > 1 && nc > 1 {
        (nr - 1) * (nc - 1)
    } else {
        0
    };
    let mut pearson = 0.0;
    let mut lr = 0.0;
    let mut cc = 0.0;
    for i in 0..nr {
        for j in 0..nc {
            let o = cells[i][j];
            let e = row_totals[i] * col_totals[j] / valid_n.max(1e-300);
            if e > 0.0 {
                pearson += (o - e).powi(2) / e;
                if o > 0.0 {
                    lr += o * (o / e).ln();
                }
            }
            if nr == 2 && nc == 2 {
                cc += ((o - e).abs() - 0.5).max(0.0).powi(2) / e.max(1e-300);
            }
        }
    }
    lr *= 2.0;
    if nr == 2 && nc == 2 {
        // Yates' correction is only applied when every expected count is
        // positive.
        if cells.iter().flatten().any(|&o| o == 0.0) {
            cc = f64::NAN;
        }
    }
    let is_2x2 = nr == 2 && nc == 2;

    let mut columns = vec!["".to_string(), "Value".into(), "df".into(), "Asymptotic Sig. (2-tailed)".into()];
    if is_2x2 {
        columns.push("Exact Sig. (2-tailed)".into());
        columns.push("Exact Sig. (1-tailed)".into());
    }
    let pad = columns.len().saturating_sub(2);
    if opts.chisq || opts.phi {
        let mut chi = Table::new("Chi-Square Tests", columns);
        let p = if df > 0 { dist::chi2_sf(pearson, df as f64) } else { f64::NAN };
        if df > 0 {
            chi.push_row(vec![
                Cell::Text("Pearson Chi-Square".into()),
                num_cell(pearson, 2),
                count_cell(df as f64),
                num_cell(p, 3),
            ]);
            if is_2x2 {
                chi.push_row(vec![
                    Cell::Text("Continuity Correction".into()),
                    num_cell(cc, 2),
                    count_cell(1.0),
                    num_cell(dist::chi2_sf(cc, 1.0), 3),
                    Cell::Empty,
                    Cell::Empty,
                ]);
            }
            chi.push_row(vec![
                Cell::Text("Likelihood Ratio".into()),
                num_cell(lr, 2),
                count_cell(df as f64),
                num_cell(dist::chi2_sf(lr, df as f64), 3),
            ]);
            if is_2x2 {
                let a = cells[0][0];
                let b = cells[0][1];
                let c = cells[1][0];
                let d = cells[1][1];
                let two = fisher_two_tailed(a, b, c, d);
                let one = fisher_one_tailed(a, b, c, d);
                chi.push_row(vec![
                    Cell::Text("Fisher's Exact Test".into()),
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Empty,
                    num_cell(two, 3),
                    num_cell(one, 3),
                ]);
                // Linear-by-linear association on the 2x2 scores.
                if let (Some(x0), Some(x1)) = (cat_score(&axis_rows, 0), cat_score(&axis_rows, 1)) {
                    if let (Some(y0), Some(y1)) = (cat_score(&axis_cols, 0), cat_score(&axis_cols, 1))
                    {
                        let mut sx = 0.0;
                        let mut sy = 0.0;
                        let mut sxx = 0.0;
                        let mut syy = 0.0;
                        let mut sxy = 0.0;
                        for i in 0..2 {
                            for j in 0..2 {
                                let o = cells[i][j];
                                let x = if i == 0 { x0 } else { x1 };
                                let y = if j == 0 { y0 } else { y1 };
                                sx += o * x;
                                sy += o * y;
                                sxx += o * x * x;
                                syy += o * y * y;
                                sxy += o * x * y;
                            }
                        }
                        let cov = sxy - sx * sy / valid_n.max(1e-300);
                        let vx = sxx - sx * sx / valid_n.max(1e-300);
                        let vy = syy - sy * sy / valid_n.max(1e-300);
                        if vx > 0.0 && vy > 0.0 {
                            let r = cov / (vx * vy).sqrt();
                            let l2 = (valid_n - 1.0) * r * r;
                            chi.push_row(vec![
                                Cell::Text("Linear-by-Linear Association".into()),
                                num_cell(l2, 2),
                                count_cell(1.0),
                                num_cell(dist::chi2_sf(l2, 1.0), 3),
                            ]);
                        }
                    }
                }
            }
            let mut n_row = vec![
                Cell::Text("N of Valid Cases".into()),
                count_cell(valid_n),
            ];
            for _ in 0..pad {
                n_row.push(Cell::Empty);
            }
            chi.push_row(n_row);
        } else {
            let mut n_row = vec![
                Cell::Text("N of Valid Cases".into()),
                count_cell(valid_n),
            ];
            for _ in 0..pad {
                n_row.push(Cell::Empty);
            }
            chi.push_row(n_row);
        }
        out.push(chi);
    }

    // Phi / Cramer's V / contingency coefficient.
    if opts.phi && df > 0 {
        let mut table = Table::new(
            "Symmetric Measures",
            vec![
                "".into(),
                "".into(),
                "Value".into(),
                "Asymp. Std. Error".into(),
                "Approx. T".into(),
                "Approx. Sig.".into(),
            ],
        );
        let min_dim = (nr.min(nc).saturating_sub(1)) as f64;
        let phi = (pearson / valid_n.max(1e-300)).sqrt();
        if min_dim > 0.0 {
            table.push_row(vec![
                Cell::Text("Nominal by Nominal".into()),
                Cell::Text("Phi".into()),
                num_cell(phi, 3),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
            ]);
            table.push_row(vec![
                Cell::Empty,
                Cell::Text("Cramer's V".into()),
                num_cell((pearson / (valid_n * min_dim).max(1e-300)).sqrt(), 3),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
            ]);
            table.push_row(vec![
                Cell::Empty,
                Cell::Text("Contingency Coefficient".into()),
                num_cell((pearson / (pearson + valid_n).max(1e-300)).sqrt(), 3),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
            ]);
        }
        table.push_row(vec![
            Cell::Text("N of Valid Cases".into()),
            Cell::Empty,
            count_cell(valid_n),
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
        ]);
        out.push(table);
    }

    // Cohen's kappa.
    if opts.kappa {
        if let Some((kappa, ase, z, p)) = kappa_stats(&cells, valid_n) {
            let mut table = Table::new(
                "Symmetric Measures",
                vec![
                    "".into(),
                    "".into(),
                    "Value".into(),
                    "Asymp. Std. Error".into(),
                    "Approx. T".into(),
                    "Approx. Sig.".into(),
                ],
            );
            table.push_row(vec![
                Cell::Text("Measure of Agreement".into()),
                Cell::Text("Kappa".into()),
                num_cell(kappa, 3),
                num_cell(ase, 3),
                num_cell(z, 3),
                num_cell(p, 3),
            ]);
            table.push_row(vec![
                Cell::Text("N of Valid Cases".into()),
                Cell::Empty,
                count_cell(valid_n),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
            ]);
            out.push(table);
        }
    }

    // McNemar (2x2 only).
    if opts.mcnemar && is_2x2 {
        let b = cells[0][1];
        let c = cells[1][0];
        let (n, two, one, point) = mcnemar_exact(b, c);
        let mut table = Table::new(
            "McNemar Test",
            vec![
                "".into(),
                "N".into(),
                "Exact Sig. (2-tailed)".into(),
                "Exact Sig. (1-tailed)".into(),
                "Point Probability".into(),
            ],
        );
        table.push_row(vec![
            Cell::Text(format!(
                "{} & {}",
                ds.dict.vars[row_idx].name, ds.dict.vars[col_idx].name
            )),
            count_cell(n),
            num_cell(two, 3),
            num_cell(one, 3),
            num_cell(point, 3),
        ]);
        out.push(table);
    }
}

fn cat_score(axis: &Axis, index: usize) -> Option<f64> {
    match axis.cats.get(index)? {
        CatKey::Num(v) => Some(*v),
        CatKey::Str(_) => Some(index as f64 + 1.0),
    }
}
