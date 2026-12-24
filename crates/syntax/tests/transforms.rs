//! COUNT, RECODE, MISSING VALUES, WEIGHT, FILTER and scratch variables
//! (`transforms.rs`). Every case here gave a wrong answer without a word in
//! v0.5.1. Grammar and messages follow PSPP's `count.c`, `recode.c`,
//! `missing-values.c` and `value-parser.c`.

use stubhead_core::{Dataset, Session};

const DATA: &str = "DATA LIST LIST NOTABLE /a (F8.0) b (F8.0) c (F8.0) s (A4).
BEGIN DATA
1 1 1 x
2 1 3 y
3 9 1 x
99 8 -1 zz
END DATA.
";

fn run(src: &str) -> Result<String, String> {
    let mut session = Session::new(Dataset::default());
    stubhead_syntax::run(&mut session, &format!("{DATA}{src}\n")).map_err(|e| e.to_string())?;
    Ok(stubhead_output::items_to_csv(&session.output))
}

fn table(src: &str) -> Vec<Vec<String>> {
    let out = run(&format!("{src}\nLIST.")).unwrap_or_else(|e| panic!("{src}: {e}"));
    out.rsplit("Table: Data List\n")
        .next()
        .unwrap()
        .lines()
        .take_while(|l| !l.is_empty())
        .map(|l| l.split(',').map(|c| c.trim().to_string()).collect())
        .collect()
}

fn column(src: &str, var: &str) -> Vec<String> {
    let rows = table(src);
    let i = rows[0]
        .iter()
        .position(|h| h == var)
        .unwrap_or_else(|| panic!("no column {var} in {:?}", rows[0]));
    rows[1..].iter().map(|r| r[i].clone()).collect()
}

fn fails(src: &str, message: &str) {
    let e = run(src).expect_err(src);
    assert!(e.contains(message), "{src}: {e}");
}

#[test]
fn count_uses_every_variable_group_and_range() {
    // `a TO c` counted only the two ends.
    assert_eq!(
        column("COUNT n = a TO c (1).", "n"),
        ["3.00", "1.00", "1.00", ".00"]
    );
    // Only the first criteria group was read.
    assert_eq!(
        column("COUNT n = a (1) b (9) c (1, 3).", "n"),
        ["2.00", "1.00", "2.00", ".00"]
    );
    assert_eq!(
        column("COUNT n = a b c (2 THRU HI).", "n"),
        [".00", "2.00", "2.00", "2.00"]
    );
    assert_eq!(
        column("COUNT n = a b c (LO THRU 0).", "n"),
        [".00", ".00", ".00", "1.00"]
    );
    assert_eq!(
        column("COUNT n = c (-1).", "n"),
        [".00", ".00", ".00", "1.00"]
    );
    let both = "COUNT n = a (1) / m = s ('x', 'zz').";
    assert_eq!(column(both, "n"), ["1.00", ".00", ".00", ".00"]);
    assert_eq!(column(both, "m"), ["1.00", ".00", "1.00", "1.00"]);
}

#[test]
fn count_errors() {
    fails("COUNT n = a nosuch (1).", "nosuch is not a variable name");
    fails("COUNT n = a s (1).", "not the same type");
    fails("COUNT n = s (1).", "expecting string");
    fails("COUNT n = a ('x').", "expecting number");
    fails(
        "COUNT s = a (1).",
        "Destination cannot be a string variable",
    );
    fails("COUNT n = a.", "expecting `('");
}

#[test]
fn discrete_missing_values_match_missing() {
    let mv = "MISSING VALUES b (8, 9).\n";
    assert_eq!(
        column(&format!("{mv}COUNT n = b (MISSING)."), "n"),
        [".00", ".00", "1.00", "1.00"]
    );
    assert_eq!(
        column(
            &format!("{mv}RECODE b (MISSING=0) (ELSE=COPY) INTO r."),
            "r"
        ),
        ["1.00", "1.00", ".00", ".00"]
    );
}

#[test]
fn missing_value_ranges() {
    let mean = |spec: &str| {
        let out = run(&format!("MISSING VALUES {spec}.\nDESCRIPTIVES a.")).unwrap();
        out.lines()
            .find(|l| l.starts_with("a,"))
            .unwrap()
            .to_string()
    };
    let without_99 = mean("a (99)");
    assert!(without_99.starts_with("a,3,2.00"), "{without_99}");
    for spec in [
        "a (90 THRU HI)",
        "a (90 THRU HIGHEST)",
        "a b (90 THRU 100)",
        "a TO c (99)",
    ] {
        assert_eq!(mean(spec), without_99, "{spec}");
    }
    assert!(mean("a (LO THRU 1, 99)").starts_with("a,2,2.50"));
    assert!(mean("a (LOWEST THRU 2)").starts_with("a,2,51.00"));
    // ALL with an empty list clears; a negative range is a range.
    assert!(mean("a (99).\nMISSING VALUES ALL ()").starts_with("a,4,"));
    assert_eq!(
        column(
            "MISSING VALUES c (-9 THRU -1).\nCOUNT n = c (MISSING).",
            "n"
        ),
        [".00", ".00", ".00", "1.00"]
    );
}

#[test]
fn missing_value_errors() {
    fails(
        "MISSING VALUES nosuch (9).",
        "nosuch is not a variable name",
    );
    fails(
        "MISSING VALUES a (1, 2, 3, 4).",
        "Too many numeric missing values",
    );
    fails(
        "MISSING VALUES a (1, 2 THRU 3, 4).",
        "Too many numeric missing values",
    );
    fails("MISSING VALUES s ('abcdef').", "too long to assign");
    fails("MISSING VALUES s a ('x').", "numeric variable a");
}

#[test]
fn recode_reads_every_specification() {
    let src = "RECODE a (1=10) (ELSE=0) INTO p / b c (1=5) (ELSE=COPY) INTO q1 TO q2.";
    assert_eq!(table(src)[0], ["a", "b", "c", "s", "p", "q1", "q2"]);
    assert_eq!(column(src, "p"), ["10.00", ".00", ".00", ".00"]);
    assert_eq!(column(src, "q1"), ["5.00", "5.00", "9.00", "8.00"]);
    assert_eq!(column(src, "q2"), ["5.00", "3.00", "5.00", "-1.00"]);
}

#[test]
fn recode_into_clears_unmatched_values() {
    assert_eq!(
        column("COMPUTE y = 7.\nRECODE a (1=100) INTO y.", "y"),
        ["100.00", ".", ".", "."]
    );
}

#[test]
fn recode_errors() {
    fails("RECODE a b (1=2) INTO x.", "counts must match");
    fails("RECODE a (1='x') INTO new.", "Use the STRING command");
    fails(
        "RECODE a (1='x').",
        "INTO is required with numeric input values",
    );
    fails(
        "RECODE s ('x'=1).",
        "INTO is required with string input values",
    );
    fails("RECODE s ('x'='toolong').", "too narrow");
    fails("RECODE a (1=2) (2='x').", "all numeric or all string");
    fails("RECODE a (1=oops).", "expecting output value");
    fails(
        "RECODE a (CONVERT) INTO x.",
        "CONVERT requires string input",
    );
}

#[test]
fn scratch_variables_hold_what_was_put_in_them() {
    // RECODE INTO and COUNT wrote a visible `#` column that read back as 0.
    let src = "RECODE a (1=10) (ELSE=20) INTO #r.\nCOUNT #c = a b (1).\nCOMPUTE x = #r + #c.";
    assert_eq!(column(src, "x"), ["12.00", "21.00", "20.00", "20.00"]);
    assert_eq!(table(src)[0], ["a", "b", "c", "s", "x"]);

    let src = "STRING #t (A1) u (A4).\nCOMPUTE #t = s.\nCOMPUTE u = #t.";
    assert_eq!(column(src, "u"), ["x", "y", "x", "z"]);
    assert_eq!(table(src)[0], ["a", "b", "c", "s", "u"]);

    let src = "VECTOR #v (2).\nLOOP #i = 1 TO 2.\nCOMPUTE #v(#i) = a * #i.\nEND LOOP.\nCOMPUTE x = #v(1) + #v(2).";
    assert_eq!(column(src, "x"), ["3.00", "6.00", "9.00", "297.00"]);
    assert_eq!(table(src)[0], ["a", "b", "c", "s", "x"]);
}

#[test]
fn select_if_sees_scratch_variables() {
    // SELECT IF read every scratch variable as 0 and dropped the file.
    let src = "COMPUTE #x = a.\nSELECT IF #x >= 2 AND #x < 99.\nCOMPUTE y = #x * 2.";
    assert_eq!(column(src, "a"), ["2", "3"]);
    assert_eq!(column(src, "y"), ["4.00", "6.00"]);
}

#[test]
fn unknown_scratch_variable_is_an_error() {
    fails("COMPUTE x = #nosuch + 1.", "Unknown identifier #nosuch");
}

#[test]
fn weight_and_filter_need_a_numeric_variable() {
    for cmd in ["WEIGHT", "FILTER"] {
        fails(
            &format!("{cmd} BY nosuch."),
            "nosuch is not a variable name",
        );
        fails(&format!("{cmd} BY s."), "must be numeric");
        run(&format!("{cmd} BY a.\n{cmd} OFF.\nFREQUENCIES a.")).unwrap();
    }
}

#[test]
fn print_shows_a_variable_named_like_a_format() {
    let out = run("PRINT /a s.\nEXECUTE.").unwrap();
    assert!(out.contains("1 x"), "{out}");
}

#[test]
fn string_and_numeric_refuse_what_they_cannot_read() {
    // `STRING **.` looped forever.
    fails("STRING **.", "expecting variable name");
    fails("STRING t **.", "expecting `('");
    fails("STRING t (F8).", "not compatible with numeric format");
    fails("STRING t (A8 **).", "expecting `)'");
    fails("STRING a (A8).", "already a variable named a");
    fails("NUMERIC n (A8).", "may not be used with a numeric variable");
    fails("NUMERIC n **.", "expecting end of command");
    assert_eq!(
        table("STRING t1 TO t3 (A2) / u (A1).\nNUMERIC m n (F4.1).")[0],
        ["a", "b", "c", "s", "t1", "t2", "t3", "u", "m", "n"]
    );
}
