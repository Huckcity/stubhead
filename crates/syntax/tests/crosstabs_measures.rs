//! Two-way CROSSTABS measures of association.
//!
//! Until 20 Dec 2026 a two-way CROSSTABS accepted GAMMA, LAMBDA, D, ETA, CORR,
//! BTAU, CTAU and UC and printed nothing for them: only the layered path
//! computed them. PHI also printed the contingency coefficient, which is CC's
//! job. The expected tables below are PSPP's own output from its Autotest suite
//! (`tests/language/commands/crosstabs.at`), copied byte for byte.
//!
//! Two smaller silent failures are pinned here too: integer-mode CROSSTABS
//! (`VARIABLES x (1,2)`) ignored case weights and `/STATISTICS`, and a `*`
//! comment ended at the first period, so `* From http://www.example.com/.`
//! ran `example.com/` as a command.

use stubhead_core::{Dataset, Session};

fn run(script: &str) -> String {
    let mut session = Session::new(Dataset::default());
    stubhead_syntax::run(&mut session, script).unwrap_or_else(|e| panic!("{e}\n{script}"));
    stubhead_output::items_to_csv(&session.output)
}

fn table<'a>(out: &'a str, title: &str) -> &'a str {
    let head = format!("Table: {title}\n");
    let start = out
        .find(&head)
        .unwrap_or_else(|| panic!("no {title} table in:\n{out}"));
    let rest = &out[start..];
    let end = rest.find("\n\n").unwrap_or(rest.len());
    rest[..end].trim_end()
}

// PSPP "CROSSTABS Somers' D, Tau-B, Tau-C, Gamma - 2" (uregina.ca gamma.pdf).
const GINGRICH: &str = "SET FORMAT F8.3.

* From http://uregina.ca/~gingrich/gamma.pdf.
DATA LIST LIST NOTABLE/x y w.
WEIGHT BY w.
BEGIN DATA.
1 1 34
1 2 24
1 3 15
2 1 42
2 2 74
2 3 67
3 1 28
3 2 111
3 3 292
END DATA.
";

#[test]
fn ordinal_measures_match_pspp() {
    let out = run(&format!(
        "{GINGRICH}CROSSTABS x BY y/STATISTICS=BTAU CTAU GAMMA D/CELLS=NONE.\n"
    ));
    assert_eq!(
        table(&out, "Symmetric Measures"),
        "Table: Symmetric Measures
,,Value,Asymp. Std. Error,Approx. T
Ordinal by Ordinal,Kendall's tau-b,.372,.033,10.669
,Kendall's tau-c,.310,.029,10.669
,Gamma,.591,.043,10.669
N of Valid Cases,,687.000,,"
    );
    assert_eq!(
        table(&out, "Directional Measures"),
        "Table: Directional Measures
,,,Value,Asymp. Std. Error,Approx. T,Approx. Sig.
Ordinal by Ordinal,Somers' d,Symmetric,.371,,10.669,.000
,,x Dependent,.351,.032,10.669,.000
,,y Dependent,.394,.035,10.669,.000"
    );
    // CELLS=NONE prints no crosstabulation.
    assert!(!out.contains("Table: x × y"), "{out}");
}

// PSPP "CROSSTABS many statistics": every measure, and SET FORMAT F8.4 gives
// four decimals as in PSPP.
#[test]
fn many_statistics_match_pspp() {
    let out = run("SET FORMAT=F8.4.

* From http://www4.stat.ncsu.edu/~dzhang2/st744/table3.9.lst.txt.
DATA LIST LIST NOTABLE/x y w.
WEIGHT BY w.
BEGIN DATA.
1 1 25
1 2 25
1 3 12
2 2 1
2 3 3
END DATA.
CROSSTABS x BY y/STATISTICS=CHISQ PHI CC LAMBDA UC BTAU CTAU GAMMA D CORR/CELLS=NONE.
");
    assert_eq!(
        table(&out, "Symmetric Measures"),
        "Table: Symmetric Measures
,,Value,Asymp. Std. Error,Approx. T,Approx. Sig.
Nominal by Nominal,Phi,.3246,,,
,Cramer's V,.3246,,,
,Contingency Coefficient,.3088,,,
Ordinal by Ordinal,Kendall's tau-b,.2752,.0856,1.9920,
,Kendall's tau-c,.1497,.0751,1.9920,
,Gamma,.8717,.1250,1.9920,
,Spearman Correlation,.2908,.0906,2.4311,.018
Interval by Interval,Pearson's R,.2999,.0973,2.5147,.014
N of Valid Cases,,66.0000,,,"
    );
    // PSPP prints `NaN` for the T and Sig. of a lambda whose ASE is zero; we
    // leave those cells empty, as SPSS shows no number there.
    assert_eq!(
        table(&out, "Directional Measures"),
        "Table: Directional Measures
,,,Value,Asymp. Std. Error,Approx. T,Approx. Sig.
Nominal by Nominal,Lambda,Symmetric,.0455,.1629,.2723,.785
,,x Dependent,.0000,.0000,,
,,y Dependent,.0500,.1791,.2723,.785
,Goodman and Kruskal tau,x Dependent,.1054,,,
,,y Dependent,.0434,,,
,Uncertainty Coefficient,Symmetric,.0780,.0474,,
,,x Dependent,.2217,.1062,1.5373,
,,y Dependent,.0473,.0306,1.5373,
Ordinal by Ordinal,Somers' d,Symmetric,.1960,,1.9920,.046
,,x Dependent,.1152,.0572,1.9920,.046
,,y Dependent,.6573,.1417,1.9920,.046"
    );
}

#[test]
fn phi_and_cc_are_separate_keywords() {
    let phi = run(&format!(
        "{GINGRICH}CROSSTABS x BY y/STATISTICS=PHI/CELLS=NONE.\n"
    ));
    let sym = table(&phi, "Symmetric Measures");
    assert!(
        sym.contains("Cramer's V") && !sym.contains("Contingency"),
        "{sym}"
    );
    // PHI alone asks for no chi-square table.
    assert!(!phi.contains("Chi-Square Tests"), "{phi}");
    let cc = run(&format!(
        "{GINGRICH}CROSSTABS x BY y/STATISTICS=CC/CELLS=NONE.\n"
    ));
    let sym = table(&cc, "Symmetric Measures");
    assert!(
        sym.contains("Contingency Coefficient") && !sym.contains("Phi"),
        "{sym}"
    );
}

#[test]
fn abbreviations_give_the_same_measures() {
    let full = run(&format!(
        "{GINGRICH}CROSSTABS x BY y/STATISTICS=GAMMA LAMBDA UC ETA/CELLS=NONE.\n"
    ));
    let short = run(&format!(
        "{GINGRICH}CROSSTABS x BY y/STA=GAM LAM UC ETA/CEL=NONE.\n"
    ));
    assert!(full.contains("Eta"), "{full}");
    assert_eq!(full, short);
}

#[test]
fn integer_mode_uses_weights_and_statistics() {
    let int_mode = run(&format!(
        "{GINGRICH}CROSSTABS VARIABLES x (1,3) y (1,3) /TABLES x BY y /STATISTICS=GAMMA.\n"
    ));
    let general = run(&format!("{GINGRICH}CROSSTABS x BY y /STATISTICS=GAMMA.\n"));
    assert!(int_mode.contains(",Gamma,.591,"), "{int_mode}");
    assert!(
        int_mode.contains("Total,,Count,104.000,209.000,374.000,687.000"),
        "{int_mode}"
    );
    assert_eq!(
        table(&int_mode, "Symmetric Measures"),
        table(&general, "Symmetric Measures")
    );
}

#[test]
fn corr_on_a_string_variable_says_so() {
    let out = run("DATA LIST LIST NOTABLE /x (F8.0) s (A3).
BEGIN DATA.
1 a
1 b
2 b
2 c
3 c
3 c
END DATA.
CROSSTABS x BY s /STATISTICS=CORR LAMBDA /CELLS=NONE.
");
    assert!(
        out.contains("CORR needs numeric variables, so they were not computed for x × s."),
        "{out}"
    );
    assert!(out.contains("Table: Directional Measures"), "{out}");
}

#[test]
fn comments_end_only_at_a_period_at_end_of_line() {
    // A period inside the comment text does not end it.
    let out = run("* See http://www.example.com/data.html, e.g. table 3.
DATA LIST LIST NOTABLE /x (F8.0).
BEGIN DATA.
1
2
END DATA.
* A comment that
  carries on over an indented line. FREQUENCIES x.
DESCRIPTIVES x.
");
    assert!(out.contains("Table: Descriptive Statistics"), "{out}");
    // The FREQUENCIES inside the comment did not run.
    assert!(!out.contains("Table: Statistics"), "{out}");
    // A comment without a closing period still ends at a blank line or at
    // a line starting in column 1.
    let out = run("DATA LIST LIST NOTABLE /x (F8.0).
BEGIN DATA.
1
2
END DATA.
* no period here
DESCRIPTIVES x.
* nor here

DESCRIPTIVES x.
");
    assert_eq!(
        out.matches("Table: Descriptive Statistics").count(),
        2,
        "{out}"
    );
}
