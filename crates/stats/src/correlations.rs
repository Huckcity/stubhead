//! CORRELATIONS: Pearson and Spearman matrices with two-tailed p-values.

use stubhead_core::{Cell, Command, Error, OutputItem, Result, Session, Table, Token, TokenKind};

use crate::data::{
    self, case_usable, case_weight, count_cell, include_user_missing, moments_for, num_cell,
    parse_subcommands, words, words_as_vars,
};
use crate::ttest::weighted_pearson;

const KEYWORDS: &[&str] = &[
    "WITH",
    "VARIABLES",
    "VARIABLE",
    "VAR",
    "PRINT",
    "STATISTICS",
    "MISSING",
    "FORMAT",
    "TWOTAIL",
    "ONETAIL",
    "NOSIG",
    "SIG",
    "PEARSON",
    "SPEARMAN",
    "DESCRIPTIVES",
    "XPROD",
    "PAIRWISE",
    "LISTWISE",
    "INCLUDE",
    "EXCLUDE",
    "ALL",
];

fn is_keyword(word: &str) -> bool {
    KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(word))
}

/// Split a token run on `WITH`, returning variable indices on each side.
fn split_vars(ds: &stubhead_core::Dataset, tokens: &[Token]) -> (Vec<usize>, Vec<usize>) {
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut seen_with = false;
    for token in tokens {
        if let TokenKind::Word(w) = &token.kind {
            if w.eq_ignore_ascii_case("WITH") {
                seen_with = true;
                continue;
            }
            if w.eq_ignore_ascii_case("ALL") {
                let target = if seen_with { &mut right } else { &mut left };
                for (idx, var) in ds.dict.vars.iter().enumerate() {
                    if var.is_numeric() && !target.contains(&idx) {
                        target.push(idx);
                    }
                }
                continue;
            }
            if !is_keyword(w)
                && let Some(idx) = ds.dict.by_name(w)
            {
                let target = if seen_with { &mut right } else { &mut left };
                if !target.contains(&idx) {
                    target.push(idx);
                }
            }
        }
    }
    (left, right)
}

fn ranks(values: &[f64]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
    let mut out = vec![0.0; values.len()];
    let mut i = 0;
    while i < order.len() {
        let mut j = i + 1;
        while j < order.len() && values[order[j]] == values[order[i]] {
            j += 1;
        }
        let rank = (i + 1 + j) as f64 / 2.0;
        for &k in &order[i..j] {
            out[k] = rank;
        }
        i = j;
    }
    out
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let tables = {
        let ds = session.active();
        build(ds, command, include_missing)?
    };
    for table in tables {
        session.emit(OutputItem::Table(table));
    }
    Ok(())
}

fn build(
    ds: &stubhead_core::Dataset,
    command: &Command,
    include_missing: bool,
) -> Result<Vec<Table>> {
    let subs = parse_subcommands(&command.tokens);

    let mut var_tokens = subs.body.clone();
    for key in ["VARIABLES", "VARIABLE", "VAR"] {
        if let Some(tokens) = subs.get(key) {
            var_tokens.extend_from_slice(tokens);
        }
    }
    let (mut rows, cols) = split_vars(ds, &var_tokens);
    if rows.is_empty() {
        // No WITH: a plain variable list names both sides.
        rows = words_as_vars(ds, &var_tokens)
            .into_iter()
            .filter(|&i| ds.dict.vars[i].is_numeric())
            .collect();
    }
    let cols = if cols.is_empty() { rows.clone() } else { cols };
    if rows.is_empty() || cols.is_empty() {
        return Err(Error::semantic("CORRELATIONS: no variables named"));
    }

    let mut spearman = false;
    let mut descriptives = false;
    let mut printed: Vec<String> = Vec::new();
    if let Some(tokens) = subs.get("PRINT") {
        printed.extend(words(tokens));
    }
    let mut stat_words: Vec<String> = Vec::new();
    if let Some(tokens) = subs.get("STATISTICS") {
        stat_words.extend(words(tokens));
    }
    for word in printed.iter().chain(stat_words.iter()) {
        match word.as_str() {
            "SPEARMAN" => spearman = true,
            "PEARSON" => {}
            "DESCRIPTIVES" => descriptives = true,
            _ => {}
        }
    }
    let listwise = subs
        .get("MISSING")
        .is_some_and(|t| t.iter().any(|x| x.is_word("LISTWISE")));

    let mut all_vars = rows.clone();
    for &c in &cols {
        if !all_vars.contains(&c) {
            all_vars.push(c);
        }
    }
    let listwise_ok: Vec<bool> = if listwise {
        (0..ds.n_cases())
            .map(|c| {
                all_vars
                    .iter()
                    .all(|&v| case_usable(ds, v, c, include_missing))
            })
            .collect()
    } else {
        vec![true; ds.n_cases()]
    };

    let mut out = Vec::new();
    if descriptives {
        let mut table = Table::new(
            "Descriptive Statistics",
            vec![
                "".into(),
                "Mean".into(),
                "Std. Deviation".into(),
                "N".into(),
            ],
        );
        for &idx in &all_vars {
            let m = moments_for(ds, idx, include_missing);
            table.push_row(vec![
                Cell::Text(ds.dict.vars[idx].name.clone()),
                num_cell(m.mean(), 2),
                num_cell(m.stddev(), 2),
                count_cell(m.n()),
            ]);
        }
        out.push(table);
    }

    let mut columns = vec!["".to_string(), "".to_string()];
    columns.extend(cols.iter().map(|&c| ds.dict.vars[c].name.clone()));
    let mut table = Table::new("Correlations", columns);
    let row_label = if spearman {
        "Spearman's rho"
    } else {
        "Pearson Correlation"
    };

    for &r in &rows {
        let mut corr_row = vec![
            Cell::Text(ds.dict.vars[r].name.clone()),
            Cell::Text(row_label.into()),
        ];
        let mut sig_row = vec![Cell::Empty, Cell::Text("Sig. (2-tailed)".into())];
        let mut n_row = vec![Cell::Empty, Cell::Text("N".into())];
        for &c in &cols {
            let cases: Vec<usize> = (0..ds.n_cases())
                .filter(|&case| {
                    (!listwise || listwise_ok[case])
                        && case_usable(ds, r, case, include_missing)
                        && case_usable(ds, c, case, include_missing)
                })
                .collect();
            let mut xs = Vec::new();
            let mut ys = Vec::new();
            let mut ws = Vec::new();
            let (Some(xcol), Some(ycol)) = (data::num_column(ds, r), data::num_column(ds, c))
            else {
                corr_row.push(Cell::Text(".".into()));
                sig_row.push(Cell::Text(".".into()));
                n_row.push(count_cell(0.0));
                continue;
            };
            for &case in &cases {
                xs.push(xcol[case]);
                ys.push(ycol[case]);
                ws.push(case_weight(ds, case));
            }
            let n: f64 = ws.iter().sum();
            let (rx, ry) = if spearman {
                (ranks(&xs), ranks(&ys))
            } else {
                (xs.clone(), ys.clone())
            };
            let r_value = weighted_pearson(&rx, &ry, &ws);
            corr_row.push(num_cell(r_value, 3));
            sig_row.push(num_cell(crate::ttest::corr_sig(r_value, n), 3));
            n_row.push(count_cell(n));
        }
        table.push_row(corr_row);
        table.push_row(sig_row);
        table.push_row(n_row);
    }
    out.push(table);
    Ok(out)
}
