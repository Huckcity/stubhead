//! Unit tests with textbook values for the M1 procedures.

use stubhead_core::{
    Cell, Column, ColumnValues, Command, Dataset, OutputItem, Session, Table, Token, TokenKind,
    VarType, Variable,
};

use crate::dispatch;

fn word(w: &str) -> Token {
    Token {
        kind: TokenKind::Word(w.into()),
        line: 1,
    }
}
fn num(v: f64) -> Token {
    Token {
        kind: TokenKind::Number(v),
        line: 1,
    }
}
fn punct(c: char) -> Token {
    Token {
        kind: TokenKind::Punct(c),
        line: 1,
    }
}
fn command(name: &str, tokens: Vec<Token>) -> Command {
    Command {
        name: name.into(),
        tokens,
        line: 1,
    }
}

fn dataset(vars: Vec<(&str, VarType, ColumnValues)>) -> Dataset {
    let mut dict = stubhead_core::Dictionary::default();
    let mut columns = Vec::new();
    for (name, ty, values) in vars {
        let mut var = Variable::new(name, ty.clone());
        var.print_format = match ty {
            VarType::Numeric => stubhead_core::Format::f8_2(),
            VarType::String(w) => stubhead_core::Format::a(w as u8),
        };
        dict.vars.push(var);
        columns.push(Column { values });
    }
    if let Some(first) = columns.first() {
        dict.n_cases = first.values.len();
    }
    Dataset {
        dict,
        columns,
        deleted: Vec::new(),
    }
}

fn nums(values: &[f64]) -> ColumnValues {
    ColumnValues::Num(values.to_vec())
}

fn run_on(ds: Dataset, name: &str, tokens: Vec<Token>) -> Vec<OutputItem> {
    let mut session = Session::new(ds);
    let cmd = command(name, tokens);
    dispatch(&mut session, &cmd).expect("dispatch");
    session.take_output()
}

fn tables(items: &[OutputItem]) -> Vec<&Table> {
    items
        .iter()
        .filter_map(|item| match item {
            OutputItem::Table(t) => Some(t),
            _ => None,
        })
        .collect()
}

fn find<'a>(items: &'a [OutputItem], title: &str) -> &'a Table {
    tables(items)
        .into_iter()
        .find(|t| t.title == title)
        .unwrap_or_else(|| panic!("table {title:?} not found"))
}

fn col(table: &Table, title: &str) -> usize {
    table
        .column_titles
        .iter()
        .position(|c| c == title)
        .unwrap_or_else(|| panic!("column {title:?} not found in {:?}", table.column_titles))
}

fn row_index(table: &Table, first: &str, second: &str) -> usize {
    table
        .rows
        .iter()
        .position(|r| {
            let a = matches!(&r[0], Cell::Text(t) if t == first);
            let b = if second.is_empty() {
                !matches!(&r[1], Cell::Text(_))
            } else {
                matches!(&r[1], Cell::Text(t) if t == second)
            };
            a && b
        })
        .unwrap_or_else(|| panic!("row {first}/{second} not found"))
}

/// Compare a displayed cell with the oracle at the precision the table shows.
fn cell_close(table: &Table, row: usize, column: usize, expected: f64) {
    let cell = &table.rows[row][column];
    let (text, decimals) = match cell {
        Cell::Num(value, decimals) => (format!("{value}"), *decimals as i32),
        Cell::Text(text) => {
            let cleaned = text.trim_end_matches('%');
            let decimals = cleaned
                .split_once('.')
                .map(|(_, fraction)| fraction.len() as i32)
                .unwrap_or(0);
            (cleaned.to_string(), decimals)
        }
        Cell::Empty => panic!("empty cell"),
    };
    let got: f64 = text
        .parse()
        .unwrap_or_else(|_| panic!("not numeric: {text:?}"));
    let tolerance = 0.5 * 10f64.powi(-decimals) + 1e-9;
    assert!(
        (got - expected).abs() <= tolerance,
        "{got} vs {expected} (displayed {text})"
    );
}

#[test]
fn descriptives_textbook() {
    let ds = dataset(vec![(
        "x",
        VarType::Numeric,
        nums(&[1.0, 2.0, 3.0, 4.0, 5.0]),
    )]);
    let mut tokens = vec![
        word("x"),
        punct('/'),
        word("STATISTICS"),
        punct('='),
        word("ALL"),
    ];
    tokens.push(Token {
        kind: TokenKind::End,
        line: 1,
    });
    let out = run_on(ds, "DESCRIPTIVES", tokens);
    let table = find(&out, "Descriptive Statistics");
    let row = 0;
    cell_close(table, row, col(table, "N"), 5.0);
    cell_close(table, row, col(table, "Mean"), 3.0);
    cell_close(table, row, col(table, "Std Dev"), 2.5f64.sqrt());
    cell_close(table, row, col(table, "Variance"), 2.5);
    cell_close(table, row, col(table, "Kurtosis"), -1.2);
    cell_close(table, row, col(table, "S.E. Kurt"), 2.0);
    cell_close(table, row, col(table, "Skewness"), 0.0);
    cell_close(
        table,
        row,
        col(table, "S.E. Skew"),
        (120.0f64 / 144.0).sqrt(),
    );
    cell_close(table, row, col(table, "Range"), 4.0);
    cell_close(table, row, col(table, "Sum"), 15.0);
    let listwise = row_index(table, "Valid N (listwise)", "");
    cell_close(table, listwise, 1, 5.0);
}

#[test]
fn frequencies_counts_and_percentages() {
    let mut ds = dataset(vec![(
        "x",
        VarType::Numeric,
        nums(&[1.0, 1.0, 2.0, 3.0, 9.0]),
    )]);
    ds.dict.vars[0].missing = stubhead_core::MissingRules::One(9.0);
    let tokens = vec![
        word("x"),
        punct('/'),
        word("STATISTICS"),
        punct('='),
        word("ALL"),
    ];
    let out = run_on(ds, "FREQUENCIES", tokens);
    let table = find(&out, "x");
    // Rows: valid 1, 2, 3, missing 9, total.
    cell_close(table, 0, 2, 2.0);
    cell_close(table, 0, 3, 40.0); // percent of all 5
    cell_close(table, 0, 4, 50.0); // valid percent of 4
    cell_close(table, 3, 2, 1.0); // missing 9.00
    cell_close(table, 4, 2, 5.0); // total
    let stats = find(&out, "Statistics");
    let valid = row_index(stats, "N", "Valid");
    cell_close(stats, valid, 2, 4.0);
    let missing = stats
        .rows
        .iter()
        .position(|r| matches!(&r[1], Cell::Text(t) if t == "Missing"))
        .unwrap();
    cell_close(stats, missing, 2, 1.0);
    let mean = row_index(stats, "Mean", "");
    cell_close(stats, mean, 2, 1.75);
}

#[test]
fn crosstabs_chi_square_textbook() {
    let mut r = Vec::new();
    let mut c = Vec::new();
    for (i, j, n) in [
        (1.0, 1.0, 20),
        (1.0, 2.0, 10),
        (2.0, 1.0, 5),
        (2.0, 2.0, 15),
    ] {
        for _ in 0..n {
            r.push(i);
            c.push(j);
        }
    }
    let ds = dataset(vec![
        ("r", VarType::Numeric, nums(&r)),
        ("c", VarType::Numeric, nums(&c)),
    ]);
    let tokens = vec![
        word("r"),
        word("BY"),
        word("c"),
        punct('/'),
        word("STATISTICS"),
        punct('='),
        word("CHISQ"),
        word("PHI"),
        punct('/'),
        word("CELLS"),
        punct('='),
        word("COUNT"),
        word("EXPECTED"),
    ];
    let out = run_on(ds, "CROSSTABS", tokens);
    let chi = find(&out, "Chi-Square Tests");
    let pearson = 0;
    cell_close(chi, pearson, col(chi, "Value"), 8.3333333333);
    cell_close(
        chi,
        pearson,
        col(chi, "Asymptotic Sig. (2-tailed)"),
        0.0038924171,
    );
    let yates = chi
        .rows
        .iter()
        .position(|r| matches!(&r[0], Cell::Text(t) if t == "Continuity Correction"))
        .unwrap();
    cell_close(chi, yates, col(chi, "Value"), 6.75);
    let measures = find(&out, "Symmetric Measures");
    let phi_row = measures
        .rows
        .iter()
        .position(|r| matches!(&r[1], Cell::Text(t) if t == "Phi"))
        .unwrap();
    cell_close(
        measures,
        phi_row,
        col(measures, "Value"),
        (8.3333333333f64 / 50.0).sqrt(),
    );
}

#[test]
fn crosstabs_kappa_textbook() {
    let mut p1 = Vec::new();
    let mut p2 = Vec::new();
    for (a, b, n) in [(0.0, 0.0, 18), (1.0, 0.0, 1), (0.0, 1.0, 1)] {
        for _ in 0..n {
            p1.push(a);
            p2.push(b);
        }
    }
    let ds = dataset(vec![
        ("p1", VarType::Numeric, nums(&p1)),
        ("p2", VarType::Numeric, nums(&p2)),
    ]);
    let tokens = vec![
        word("p1"),
        word("BY"),
        word("p2"),
        punct('/'),
        word("STATISTICS"),
        punct('='),
        word("KAPPA"),
    ];
    let out = run_on(ds, "CROSSTABS", tokens);
    let table = find(&out, "Symmetric Measures");
    let kappa = table
        .rows
        .iter()
        .position(|r| matches!(&r[1], Cell::Text(t) if t == "Kappa"))
        .unwrap();
    cell_close(table, kappa, col(table, "Value"), -0.052631578947);
    cell_close(table, kappa, col(table, "Asymp. Std. Error"), 0.0372);
}

#[test]
fn crosstabs_fisher_exact_textbook() {
    let mut a = Vec::new();
    let mut b = Vec::new();
    for (i, j, n) in [(1.0, 1.0, 8), (1.0, 2.0, 2), (2.0, 1.0, 1), (2.0, 2.0, 5)] {
        for _ in 0..n {
            a.push(i);
            b.push(j);
        }
    }
    let ds = dataset(vec![
        ("a", VarType::Numeric, nums(&a)),
        ("b", VarType::Numeric, nums(&b)),
    ]);
    let tokens = vec![
        word("a"),
        word("BY"),
        word("b"),
        punct('/'),
        word("STATISTICS"),
        punct('='),
        word("CHISQ"),
    ];
    let out = run_on(ds, "CROSSTABS", tokens);
    let table = find(&out, "Chi-Square Tests");
    let row = table
        .rows
        .iter()
        .position(|r| matches!(&r[0], Cell::Text(t) if t == "Fisher's Exact Test"))
        .unwrap();
    cell_close(
        table,
        row,
        col(table, "Exact Sig. (2-tailed)"),
        0.034_965_034_965_034_97,
    );
}

#[test]
fn paired_t_test_textbook() {
    let ds = dataset(vec![
        ("a", VarType::Numeric, nums(&[2.0, 1.0, 2.0, 2.0, 3.0])),
        ("b", VarType::Numeric, nums(&[3.0, 2.0, 4.5, 4.5, 6.0])),
    ]);
    let tokens = vec![
        punct('/'),
        word("PAIRS"),
        punct('='),
        word("a"),
        word("WITH"),
        word("b"),
        punct('('),
        word("PAIRED"),
        punct(')'),
    ];
    let out = run_on(ds, "T-TEST", tokens);
    let test = find(&out, "Paired Samples Test");
    cell_close(test, 0, col(test, "t"), -4.780914437337574);
    cell_close(test, 0, col(test, "df"), 4.0);
    cell_close(test, 0, col(test, "Sig. (2-tailed)"), 0.008769659458325604);
    cell_close(test, 0, col(test, "Mean"), -2.0);
    let corr = find(&out, "Paired Samples Correlations");
    cell_close(corr, 0, col(corr, "Correlation"), 0.91766293548);
}

#[test]
fn independent_t_test_textbook() {
    let mut group = Vec::new();
    let mut dep = Vec::new();
    for &v in &[1.1, 1.1, 1.1, 1.1, 1.1, 2.1, 2.1, 2.1, 2.1, 2.1] {
        group.push(v);
    }
    for &v in &[1.0, 2.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0, 4.0, 5.0] {
        dep.push(v);
    }
    let ds = dataset(vec![
        ("indep", VarType::Numeric, nums(&group)),
        ("dep1", VarType::Numeric, nums(&dep)),
    ]);
    let tokens = vec![
        punct('/'),
        word("GROUPS"),
        punct('='),
        word("indep"),
        punct('('),
        num(1.1),
        punct(','),
        num(2.1),
        punct(')'),
        punct('/'),
        word("VAR"),
        punct('='),
        word("dep1"),
    ];
    let out = run_on(ds, "T-TEST", tokens);
    let test = find(&out, "Independent Samples Test");
    cell_close(test, 0, col(test, "Levene's F"), 0.0);
    cell_close(test, 0, col(test, "t"), -4.47213595499958);
    cell_close(test, 0, col(test, "df"), 8.0);
    cell_close(test, 0, col(test, "Sig. (2-tailed)"), 0.0020773377112267804);
    cell_close(test, 1, col(test, "t"), -4.47213595499958);
}

#[test]
fn one_sample_t_test_textbook() {
    let ds = dataset(vec![(
        "abc",
        VarType::Numeric,
        nums(&[3.5, 2.0, 2.0, 3.5, 3.0, 4.0]),
    )]);
    let tokens = vec![
        punct('/'),
        word("TESTVAL"),
        punct('='),
        num(2.0),
        punct('/'),
        word("VAR"),
        punct('='),
        word("abc"),
    ];
    let out = run_on(ds, "T-TEST", tokens);
    let test = find(&out, "One-Sample Test");
    cell_close(test, 0, col(test, "t"), 2.9277002188456);
    cell_close(test, 0, col(test, "df"), 5.0);
    cell_close(test, 0, col(test, "Sig. (2-tailed)"), 0.03271993555093155);
    cell_close(test, 0, col(test, "Mean Difference"), 1.0);
}

#[test]
fn correlations_pearson_and_spearman() {
    let ds = dataset(vec![
        ("x", VarType::Numeric, nums(&[1.0, 2.0, 3.0, 4.0, 5.0])),
        ("y", VarType::Numeric, nums(&[2.0, 1.0, 4.0, 3.0, 5.0])),
    ]);
    let tokens = vec![
        punct('/'),
        word("VARIABLES"),
        punct('='),
        word("x"),
        word("y"),
        punct('/'),
        word("MISSING"),
        punct('='),
        word("LISTWISE"),
    ];
    let out = run_on(ds.clone(), "CORRELATIONS", tokens);
    let table = find(&out, "Correlations");
    // Row x: [name, Pearson, x, y]; rows repeat for y.
    cell_close(table, 0, 3, 0.8);
    cell_close(table, 0, 2, 1.0);

    let tokens = vec![
        punct('/'),
        word("VARIABLES"),
        punct('='),
        word("x"),
        word("y"),
        punct('/'),
        word("PRINT"),
        punct('='),
        word("SPEARMAN"),
        word("NOSIG"),
    ];
    let out = run_on(ds, "CORRELATIONS", tokens);
    let table = find(&out, "Correlations");
    cell_close(table, 0, 3, 0.8);
}

#[test]
fn regression_textbook() {
    let ds = dataset(vec![
        ("x", VarType::Numeric, nums(&[1.0, 2.0, 3.0, 4.0, 5.0])),
        ("y", VarType::Numeric, nums(&[2.0, 4.0, 5.0, 4.0, 5.0])),
    ]);
    let tokens = vec![
        punct('/'),
        word("VARIABLES"),
        punct('='),
        word("x"),
        word("y"),
        punct('/'),
        word("DEPENDENT"),
        punct('='),
        word("y"),
        punct('/'),
        word("METHOD"),
        punct('='),
        word("ENTER"),
        word("x"),
        punct('/'),
        word("RESIDUALS"),
        punct('='),
        word("DURBIN"),
    ];
    let out = run_on(ds, "REGRESSION", tokens);
    let summary = find(&out, "Model Summary (y)");
    cell_close(summary, 0, col(summary, "R Square"), 0.6);
    cell_close(
        summary,
        0,
        col(summary, "Adjusted R Square"),
        1.0 - 0.4 * 4.0 / 3.0,
    );
    cell_close(summary, 0, col(summary, "Durbin-Watson"), 4.84 / 2.4);
    let anova = find(&out, "ANOVA (y)");
    cell_close(anova, 0, col(anova, "Sum of Squares"), 3.6);
    cell_close(anova, 1, col(anova, "Sum of Squares"), 2.4);
    cell_close(anova, 0, col(anova, "F"), 4.5);
    let coef = find(&out, "Coefficients (y)");
    let constant = coef
        .rows
        .iter()
        .position(|r| matches!(&r[0], Cell::Text(t) if t == "(Constant)"))
        .unwrap();
    let slope = coef
        .rows
        .iter()
        .position(|r| matches!(&r[0], Cell::Text(t) if t == "x"))
        .unwrap();
    cell_close(coef, constant, 1, 2.2);
    cell_close(coef, slope, 1, 0.6);
    cell_close(coef, slope, 2, (0.8f64 / 10.0).sqrt());
}

#[test]
fn partial_corr_and_shapiro_wilk_unit() {
    let ds = dataset(vec![
        ("z", VarType::Numeric, nums(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0])),
        (
            "x",
            VarType::Numeric,
            nums(&[2.0, 4.5, 5.8, 8.2, 9.7, 12.1]),
        ),
        (
            "y",
            VarType::Numeric,
            nums(&[1.5, 3.9, 6.1, 7.6, 10.2, 11.9]),
        ),
    ]);
    let tokens = vec![
        word("CORR"),
        word("VARIABLES"),
        punct('='),
        word("x"),
        word("y"),
        word("BY"),
        word("z"),
    ];
    let out = run_on(ds, "PARTIAL", tokens);
    let t = find(&out, "Correlations");
    // df = N - k - 2 = 6 - 1 - 2 = 3
    cell_close(t, 2, 4, 3.0);

    let (w, p) = crate::examine::shapiro_wilk(&[
        65.0, 61.0, 63.0, 86.0, 70.0, 55.0, 74.0, 35.0, 72.0, 68.0, 45.0, 58.0,
    ]);
    assert!((w - 0.971).abs() < 0.002, "w={w}");
    assert!((p - 0.922).abs() < 0.01, "p={p}");
}

#[test]
fn user_missing_listwise_count() {
    let mut ds = dataset(vec![
        ("x", VarType::Numeric, nums(&[1.0, 2.0, 3.0, 0.0])),
        ("y", VarType::Numeric, nums(&[1.0, 0.0, 3.0, 4.0])),
    ]);
    ds.dict.vars[0].missing = stubhead_core::MissingRules::One(0.0);
    ds.dict.vars[1].missing = stubhead_core::MissingRules::One(0.0);
    let tokens = vec![word("x"), word("y")];
    let out = run_on(ds, "DESCRIPTIVES", tokens);
    let table = find(&out, "Descriptive Statistics");
    let row = row_index(table, "Valid N (listwise)", "");
    cell_close(table, row, 1, 2.0);
    let row = row_index(table, "Missing N (listwise)", "");
    cell_close(table, row, 1, 2.0);
}

#[test]
fn weighted_descriptives_weight_zero() {
    let mut ds = dataset(vec![
        (
            "x",
            VarType::Numeric,
            nums(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 0.0]),
        ),
        (
            "w",
            VarType::Numeric,
            nums(&[1.0, 2.0, 1.0, 3.0, 1.0, 0.0, 0.0]),
        ),
    ]);
    ds.dict.weight = Some(1);
    let tokens = vec![
        word("x"),
        punct('/'),
        word("STATISTICS"),
        punct('='),
        word("ALL"),
    ];
    let out = run_on(ds, "DESCRIPTIVES", tokens);
    let table = find(&out, "Descriptive Statistics");
    cell_close(table, 0, col(table, "N"), 8.0);
    cell_close(table, 0, col(table, "Mean"), 3.125);
    cell_close(table, 0, col(table, "Std Dev"), (12.875f64 / 7.0).sqrt());
    cell_close(table, 0, col(table, "Minimum"), 1.0);
    cell_close(table, 0, col(table, "Maximum"), 5.0);
}

#[test]
fn split_ttest_command_name_is_accepted() {
    let ds = dataset(vec![(
        "abc",
        VarType::Numeric,
        nums(&[3.5, 2.0, 2.0, 3.5, 3.0, 4.0]),
    )]);
    let tokens = vec![
        punct('-'),
        word("TEST"),
        punct('/'),
        word("TESTVAL"),
        punct('='),
        num(2.0),
        punct('/'),
        word("VAR"),
        punct('='),
        word("abc"),
    ];
    let out = run_on(ds, "T", tokens);
    let test = find(&out, "One-Sample Test");
    cell_close(test, 0, col(test, "t"), 2.9277002188456);
}

#[test]
fn weighted_variance_of_constant_is_zero() {
    let mut ds = dataset(vec![
        ("w", VarType::Numeric, nums(&[1.0, 2.0, 3.0, 1.0])),
        (
            "x",
            VarType::Numeric,
            nums(&[3420.0, 3420.0, 3420.0, 3420.0]),
        ),
    ]);
    ds.dict.weight = Some(0);
    let tokens = vec![
        word("x"),
        punct('/'),
        word("STATISTICS"),
        punct('='),
        word("ALL"),
    ];
    let out = run_on(ds, "DESCRIPTIVES", tokens);
    let table = find(&out, "Descriptive Statistics");
    cell_close(table, 0, col(table, "Std Dev"), 0.0);
    cell_close(table, 0, col(table, "Variance"), 0.0);
    cell_close(table, 0, col(table, "Range"), 0.0);
    assert!(matches!(
        table.rows[0][col(table, "Skewness")],
        Cell::Text(ref t) if t == "."
    ));
    assert!(matches!(
        table.rows[0][col(table, "Kurtosis")],
        Cell::Text(ref t) if t == "."
    ));
}

#[test]
fn descriptive_decimals_follow_format() {
    let mut ds = dataset(vec![(
        "x",
        VarType::Numeric,
        nums(&[1.0, 2.0, 3.0, 4.0, 5.0]),
    )]);
    // F1.0: mean carries 2 decimals, S.E./Std Dev 3, minimum as the format.
    ds.dict.vars[0].print_format = stubhead_core::Format::new(stubhead_core::FormatKind::F, 1, 0);
    let tokens = vec![
        word("x"),
        punct('/'),
        word("STATISTICS"),
        punct('='),
        word("ALL"),
    ];
    let out = run_on(ds, "DESCRIPTIVES", tokens);
    let table = find(&out, "Descriptive Statistics");
    assert!(matches!(
        table.rows[0][col(table, "Mean")],
        Cell::Num(v, 2) if (v - 3.0).abs() < 1e-12
    ));
    assert!(matches!(
        table.rows[0][col(table, "Std Dev")],
        Cell::Num(_, 3)
    ));
    assert!(matches!(
        table.rows[0][col(table, "Minimum")],
        Cell::Num(_, 0)
    ));
}

#[test]
fn graph_emits_bar_line_histogram_and_scatter_charts() {
    use stubhead_core::ChartKind;
    let ds = dataset(vec![
        ("g", VarType::Numeric, nums(&[1.0, 1.0, 2.0, 2.0, 2.0, 3.0])),
        (
            "y",
            VarType::Numeric,
            nums(&[10.0, 20.0, 30.0, 40.0, 50.0, 60.0]),
        ),
        ("x", VarType::Numeric, nums(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0])),
    ]);

    // BAR(SIMPLE)=COUNT BY g
    let out = run_on(
        ds.clone(),
        "GRAPH",
        vec![
            punct('/'),
            word("BAR"),
            punct('('),
            word("SIMPLE"),
            punct(')'),
            punct('='),
            word("COUNT"),
            word("BY"),
            word("g"),
        ],
    );
    let chart = out
        .iter()
        .find_map(|item| match item {
            OutputItem::Chart(c) => Some(c),
            _ => None,
        })
        .expect("bar chart emitted");
    assert_eq!(chart.kind, ChartKind::Bar);
    assert_eq!(chart.series[0].y, vec![2.0, 3.0, 1.0]);

    // LINE(SIMPLE)=MEAN(y) BY g
    let out = run_on(
        ds.clone(),
        "GRAPH",
        vec![
            punct('/'),
            word("LINE"),
            punct('('),
            word("SIMPLE"),
            punct(')'),
            punct('='),
            word("MEAN"),
            punct('('),
            word("y"),
            punct(')'),
            word("BY"),
            word("g"),
        ],
    );
    let chart = out
        .iter()
        .find_map(|item| match item {
            OutputItem::Chart(c) => Some(c),
            _ => None,
        })
        .expect("line chart emitted");
    assert_eq!(chart.kind, ChartKind::Line);
    assert_eq!(chart.series[0].y, vec![15.0, 40.0, 60.0]);

    // HISTOGRAM=y
    let out = run_on(
        ds.clone(),
        "GRAPH",
        vec![punct('/'), word("HISTOGRAM"), punct('='), word("y")],
    );
    let chart = out
        .iter()
        .find_map(|item| match item {
            OutputItem::Chart(c) => Some(c),
            _ => None,
        })
        .expect("histogram chart emitted");
    assert_eq!(chart.kind, ChartKind::Histogram);
    let total_bin_count: f64 = chart.series[0].y.iter().sum();
    assert!((total_bin_count - 6.0).abs() < 1e-9);

    // SCATTERPLOT(BIVAR)=x WITH y
    let out = run_on(
        ds,
        "GRAPH",
        vec![
            punct('/'),
            word("SCATTERPLOT"),
            punct('('),
            word("BIVAR"),
            punct(')'),
            punct('='),
            word("x"),
            word("WITH"),
            word("y"),
        ],
    );
    let chart = out
        .iter()
        .find_map(|item| match item {
            OutputItem::Chart(c) => Some(c),
            _ => None,
        })
        .expect("scatter chart emitted");
    assert_eq!(chart.kind, ChartKind::Scatter);
    assert_eq!(chart.series[0].x, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    assert_eq!(chart.series[0].y, vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0]);
}

#[test]
fn frequencies_barchart_and_histogram_emit_charts() {
    use stubhead_core::ChartKind;
    let ds = dataset(vec![(
        "x",
        VarType::Numeric,
        nums(&[1.0, 1.0, 2.0, 2.0, 2.0, 3.0, 4.0, 5.0]),
    )]);
    let out = run_on(
        ds,
        "FREQUENCIES",
        vec![
            punct('/'),
            word("VARIABLES"),
            punct('='),
            word("x"),
            punct('/'),
            word("BARCHART"),
            punct('/'),
            word("HISTOGRAM"),
        ],
    );
    let charts: Vec<&stubhead_core::Chart> = out
        .iter()
        .filter_map(|item| match item {
            OutputItem::Chart(c) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(charts.len(), 2);
    assert_eq!(charts[0].kind, ChartKind::Bar);
    assert_eq!(charts[1].kind, ChartKind::Histogram);
    assert_eq!(charts[0].series[0].y, vec![2.0, 3.0, 1.0, 1.0, 1.0]);
}

#[test]
fn m2_procedures_smoke_and_accuracy() {
    // 1. MEANS
    let ds = dataset(vec![
        ("g", VarType::Numeric, nums(&[1.0, 1.0, 1.0, 2.0, 2.0, 2.0])),
        (
            "y",
            VarType::Numeric,
            nums(&[2.0, 4.0, 6.0, 10.0, 12.0, 14.0]),
        ),
    ]);
    let out = run_on(
        ds.clone(),
        "MEANS",
        vec![
            word("y"),
            word("BY"),
            word("g"),
            punct('/'),
            word("STATISTICS"),
            punct('='),
            word("ANOVA"),
        ],
    );
    let rep = find(&out, "Report");
    cell_close(rep, 0, col(rep, "Mean"), 4.0);
    cell_close(rep, 1, col(rep, "Mean"), 12.0);
    cell_close(rep, 2, col(rep, "Mean"), 8.0);
    let anova = find(&out, "ANOVA Table");
    cell_close(anova, 0, col(anova, "F"), 24.0);

    // 2. ONEWAY with Welch & Tukey
    let out = run_on(
        ds,
        "ONEWAY",
        vec![
            word("y"),
            word("BY"),
            word("g"),
            punct('/'),
            word("STATISTICS"),
            punct('='),
            word("ALL"),
            punct('/'),
            word("POSTHOC"),
            punct('='),
            word("TUKEY"),
            word("BONFERRONI"),
        ],
    );
    let anova = find(&out, "ANOVA");
    cell_close(anova, 0, col(anova, "F"), 24.0);
    let welch = find(&out, "Robust Tests of Equality of Means");
    cell_close(welch, 0, col(welch, "Statistic"), 24.0);

    // 3. EXAMINE
    let ds_ex = dataset(vec![("x", VarType::Numeric, nums(&[2.0, 5.0, 8.0]))]);
    let out = run_on(
        ds_ex,
        "EXAMINE",
        vec![
            word("x"),
            punct('/'),
            word("PERCENTILES"),
            punct('='),
            word("HAVERAGE"),
        ],
    );
    let pct = find(&out, "Percentiles");
    cell_close(pct, 1, 5, 5.0); // median
    cell_close(pct, 2, 4, 3.5); // lower Tukey hinge
    cell_close(pct, 2, 6, 6.5); // upper Tukey hinge

    // 4. UNIANOVA alias -> GLM
    let ds_glm = dataset(vec![
        ("a", VarType::Numeric, nums(&[1.0, 1.0, 1.0, 2.0, 2.0, 2.0])),
        (
            "y",
            VarType::Numeric,
            nums(&[2.0, 4.0, 6.0, 10.0, 12.0, 14.0]),
        ),
    ]);
    let out = run_on(ds_glm, "UNIANOVA", vec![word("y"), word("BY"), word("a")]);
    let eff = find(&out, "Tests of Between-Subjects Effects");
    let a_row = row_index(eff, "a", "");
    cell_close(eff, a_row, col(eff, "F"), 24.0);
}

#[test]
fn m3_procedures_and_charts_smoke() {
    use stubhead_core::ChartKind;

    // 1. RELIABILITY (alpha + split-half + ICC)
    let ds_rel = dataset(vec![
        (
            "i1",
            VarType::Numeric,
            nums(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
        ),
        (
            "i2",
            VarType::Numeric,
            nums(&[1.0, 2.5, 3.0, 4.5, 5.0, 6.0]),
        ),
        (
            "i3",
            VarType::Numeric,
            nums(&[2.0, 2.0, 3.5, 4.0, 5.5, 6.0]),
        ),
        (
            "i4",
            VarType::Numeric,
            nums(&[1.5, 2.0, 3.0, 4.0, 5.0, 6.5]),
        ),
    ]);
    let out = run_on(
        ds_rel.clone(),
        "RELIABILITY",
        vec![
            punct('/'),
            word("VARIABLES"),
            punct('='),
            word("i1"),
            word("TO"),
            word("i4"),
            punct('/'),
            word("STATISTICS"),
            punct('='),
            word("ALL"),
            punct('/'),
            word("SUMMARY"),
            punct('='),
            word("TOTAL"),
            punct('/'),
            word("ICC"),
            punct('='),
            word("MODEL"),
            punct('('),
            word("MIXED"),
            punct(')'),
            word("TYPE"),
            punct('('),
            word("CONSISTENCY"),
            punct(')'),
        ],
    );
    let rel_t = find(&out, "Reliability Statistics");
    // Cronbach's Alpha should equal ICC(C,k) Average Measures
    let icc_t = find(&out, "Intraclass Correlation Coefficient");
    let alpha_cell = match rel_t.rows[0][0] {
        Cell::Num(v, _) => v,
        _ => panic!("expected numeric alpha"),
    };
    cell_close(icc_t, 1, 1, alpha_cell);

    // 2. KM with /PLOT=SURVIVAL
    let ds_km = dataset(vec![
        (
            "t",
            VarType::Numeric,
            nums(&[2.0, 3.0, 5.0, 8.0, 10.0, 4.0, 6.0, 9.0, 12.0, 15.0]),
        ),
        (
            "ev",
            VarType::Numeric,
            nums(&[1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 0.0]),
        ),
        (
            "grp",
            VarType::Numeric,
            nums(&[1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0, 2.0]),
        ),
    ]);
    let out = run_on(
        ds_km,
        "KM",
        vec![
            word("t"),
            word("BY"),
            word("grp"),
            punct('/'),
            word("STATUS"),
            punct('='),
            word("ev"),
            punct('('),
            num(1.0),
            punct(')'),
            punct('/'),
            word("COMPARE"),
            punct('='),
            word("LOGRANK"),
            word("BRESLOW"),
            word("TARONE"),
            punct('/'),
            word("PLOT"),
            punct('='),
            word("SURVIVAL"),
        ],
    );
    let oc = find(&out, "Overall Comparisons");
    assert_eq!(oc.rows.len(), 3);
    let km_charts: Vec<_> = out
        .iter()
        .filter_map(|i| match i {
            OutputItem::Chart(c) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(km_charts.len(), 1);
    assert_eq!(km_charts[0].kind, ChartKind::Line);
    assert_eq!(km_charts[0].series.len(), 2);

    // 3. EXAMINE /PLOT=BOXPLOT NPPLOT and GRAPH /BOXPLOT /QQPLOT
    let ds_plot = dataset(vec![
        (
            "x",
            VarType::Numeric,
            nums(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 30.0]),
        ),
        (
            "g",
            VarType::Numeric,
            nums(&[1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0, 2.0]),
        ),
    ]);
    let out = run_on(
        ds_plot.clone(),
        "EXAMINE",
        vec![
            word("x"),
            punct('/'),
            word("PLOT"),
            punct('='),
            word("BOXPLOT"),
            word("NPPLOT"),
        ],
    );
    let ex_charts: Vec<_> = out
        .iter()
        .filter_map(|i| match i {
            OutputItem::Chart(c) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(ex_charts.len(), 2);
    assert_eq!(ex_charts[0].kind, ChartKind::Boxplot);
    assert_eq!(ex_charts[0].series[0].y.len(), 5);
    assert_eq!(ex_charts[0].series[0].x, vec![30.0]); // 30 is an outlier!
    assert_eq!(ex_charts[1].kind, ChartKind::QqPlot);
    assert_eq!(ex_charts[1].series[0].x.len(), 10);
    assert_eq!(ex_charts[1].series[0].y.len(), 10);

    let out_gb = run_on(
        ds_plot.clone(),
        "GRAPH",
        vec![
            punct('/'),
            word("BOXPLOT"),
            punct('='),
            word("x"),
            word("BY"),
            word("g"),
        ],
    );
    let gb_chart = out_gb
        .iter()
        .find_map(|i| match i {
            OutputItem::Chart(c) => Some(c),
            _ => None,
        })
        .expect("boxplot chart");
    assert_eq!(gb_chart.kind, ChartKind::Boxplot);
    assert_eq!(gb_chart.series.len(), 2);

    let out_gq = run_on(
        ds_plot,
        "GRAPH",
        vec![punct('/'), word("QQPLOT"), punct('='), word("x")],
    );
    let gq_chart = out_gq
        .iter()
        .find_map(|i| match i {
            OutputItem::Chart(c) => Some(c),
            _ => None,
        })
        .expect("qqplot chart");
    assert_eq!(gq_chart.kind, ChartKind::QqPlot);

    // 4. ROC with /PLOT=CURVE
    let ds_roc = dataset(vec![
        (
            "score",
            VarType::Numeric,
            nums(&[3.0, 5.0, 7.0, 8.0, 9.0, 2.0, 4.0, 5.0, 6.0, 3.0]),
        ),
        (
            "state",
            VarType::Numeric,
            nums(&[1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        ),
    ]);
    let out_roc = run_on(
        ds_roc,
        "ROC",
        vec![
            word("score"),
            word("BY"),
            word("state"),
            punct('('),
            num(1.0),
            punct(')'),
            punct('/'),
            word("PRINT"),
            punct('='),
            word("SE"),
            word("COORDINATES"),
            punct('/'),
            word("PLOT"),
            punct('='),
            word("CURVE"),
        ],
    );
    let auc_t = find(&out_roc, "Area Under the Curve");
    cell_close(auc_t, 0, col(auc_t, "Area"), 0.80);
    cell_close(auc_t, 0, col(auc_t, "Asymptotic Sig."), 0.117);
    assert!(
        out_roc
            .iter()
            .any(|i| matches!(i, OutputItem::Chart(c) if c.kind == ChartKind::Line))
    );
}
