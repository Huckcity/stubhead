//! Variable lists: `a TO b` ranges, `ALL`, and a first subcommand written
//! without its slash. Each pair of commands must produce the same tables.
//!
//! Until v0.5.0, FREQUENCIES, DESCRIPTIVES, CORRELATIONS, REGRESSION and T-TEST
//! read `q1 TO q3` as `q1 q3`: no error, one variable silently missing (a
//! regression with one predictor too few). `FREQUENCIES VARIABLES=ALL` failed,
//! and `T-TEST GROUPS=g(1 2)` (SPSS's usual form) was rejected.

use stubhead_core::{Dataset, Session};

const DATA: &str = "DATA LIST LIST NOTABLE /q1 q2 q3 q4 q5 y grp (F8.2) name (A8).
BEGIN DATA
1 2 3 4 5 14.1 1 a
2 3 4 5 1 16.0 2 b
3 3 5 5 2 18.9 1 c
4 5 4 2 3 20.2 2 d
5 4 3 1 4 17.5 1 e
2 2 2 3 5 13.0 2 f
3 1 4 2 2 12.7 1 g
4 4 1 5 3 17.9 2 h
1 5 2 1 4 12.2 1 i
5 3 5 4 1 18.4 2 j
END DATA.
";

fn tables(command: &str) -> String {
    let mut session = Session::new(Dataset::default());
    stubhead_syntax::run(&mut session, &format!("{DATA}{command}\n"))
        .unwrap_or_else(|e| panic!("{command}: {e}"));
    stubhead_output::items_to_csv(&session.output)
}

fn same(reference: &str, variant: &str) {
    let want = tables(reference);
    assert!(want.contains("Table:"), "{reference} printed nothing");
    assert_eq!(tables(variant), want, "{variant} differs from {reference}");
}

#[test]
fn to_ranges_expand_in_every_procedure() {
    same(
        "FREQUENCIES VARIABLES=q1 q2 q3 /FORMAT=NOTABLE /STATISTICS=MEAN STDDEV.",
        "FREQUENCIES VARIABLES=q1 TO q3 /FORMAT=NOTABLE /STATISTICS=MEAN STDDEV.",
    );
    same("FREQUENCIES q1 q2 q3.", "FREQUENCIES q1 TO q3.");
    same(
        "DESCRIPTIVES VARIABLES=q1 q2 q3 q4.",
        "DESCRIPTIVES VARIABLES=q1 TO q4.",
    );
    same("DESCRIPTIVES q1 q2 q3.", "DESCRIPTIVES q1 TO q3.");
    same(
        "CROSSTABS /TABLES=q1 q2 q3 BY grp.",
        "CROSSTABS /TABLES=q1 TO q3 BY grp.",
    );
    same(
        "CORRELATIONS /VARIABLES=q1 q2 q3 q4.",
        "CORRELATIONS /VARIABLES=q1 TO q4.",
    );
    same(
        "CORRELATIONS /VARIABLES=q1 q2 q3 WITH q4 q5 y.",
        "CORRELATIONS /VARIABLES=q1 TO q3 WITH q4 TO y.",
    );
    same(
        "REGRESSION /DEPENDENT=y /METHOD=ENTER q1 q2 q3.",
        "REGRESSION /DEPENDENT=y /METHOD=ENTER q1 TO q3.",
    );
    same(
        "REGRESSION /VARIABLES=q1 q2 q3 y /DEPENDENT=y /METHOD=ENTER.",
        "REGRESSION /VARIABLES=q1 TO q3 y /DEPENDENT=y /METHOD=ENTER.",
    );
    same(
        "T-TEST /GROUPS=grp(1 2) /VARIABLES=q1 q2 q3.",
        "T-TEST /GROUPS=grp(1 2) /VARIABLES=q1 TO q3.",
    );
    same(
        "T-TEST /TESTVAL=3 /VARIABLES=q1 q2 q3.",
        "T-TEST /TESTVAL=3 /VARIABLES=q1 TO q3.",
    );
    same(
        "T-TEST /PAIRS=q1 q2 q3 WITH q4 q5 y (PAIRED).",
        "T-TEST /PAIRS=q1 TO q3 WITH q4 TO y (PAIRED).",
    );
}

#[test]
fn all_names_every_variable_and_numeric_procedures_skip_strings() {
    same(
        "FREQUENCIES VARIABLES=q1 q2 q3 q4 q5 y grp name /FORMAT=NOTABLE.",
        "FREQUENCIES VARIABLES=ALL /FORMAT=NOTABLE.",
    );
    same(
        "DESCRIPTIVES VARIABLES=q1 q2 q3 q4 q5 y grp.",
        "DESCRIPTIVES VARIABLES=ALL.",
    );
    same(
        "CORRELATIONS /VARIABLES=q1 q2 q3 q4 q5 y grp.",
        "CORRELATIONS /VARIABLES=ALL.",
    );
    // A range that runs over a string keeps only the numeric variables.
    same(
        "DESCRIPTIVES VARIABLES=y grp.",
        "DESCRIPTIVES VARIABLES=y TO name.",
    );
}

#[test]
fn first_subcommand_may_omit_its_slash() {
    same(
        "T-TEST /GROUPS=grp(1 2) /VARIABLES=q1 q2.",
        "T-TEST GROUPS=grp(1 2) /VARIABLES=q1 q2.",
    );
    same(
        "T-TEST /TESTVAL=3 /VARIABLES=q1 q2.",
        "T-TEST TESTVAL=3 /VARIABLES=q1 q2.",
    );
    same(
        "T-TEST /PAIRS=q1 WITH q2 (PAIRED).",
        "T-TEST PAIRS=q1 WITH q2 (PAIRED).",
    );
}

#[test]
fn regression_with_a_range_fits_every_predictor() {
    // The bug this file exists for: three predictors named, three fitted.
    let csv = tables("REGRESSION /DEPENDENT=y /METHOD=ENTER q1 TO q3.");
    let anova = csv
        .lines()
        .find(|l| l.starts_with("Regression,"))
        .unwrap_or_else(|| panic!("no ANOVA row:\n{csv}"));
    let df = anova.split(',').nth(2).unwrap();
    assert_eq!(df, "3", "{anova}");
}
