//! Subcommand grammar for the everyday procedures (`src/grammar.rs`).
//!
//! Until v0.5.1 these procedures matched subcommands and keywords by exact
//! name. SPSS accepts any keyword cut to three or more letters, so `/STA=SEM`,
//! `/CRI=CI(.90)` or `/POS=TUK` ran the defaults without a word, and a typo
//! such as `/STATISITCS=ALL` did the same. A sweep of 91 everyday spellings on
//! 18 Dec found 54 silent misses. Here every abbreviation gives the same
//! tables as the full spelling, every unknown word stops with an error, and a
//! documented feature that isn't implemented says so in the output.

use stubhead_core::{Dataset, Session};

const DATA: &str = "DATA LIST LIST NOTABLE /g (F8.0) y (F8.1) z (F8.1) w (F8.1).
BEGIN DATA
1 3.1 2 1
1 4.5 3 2
1 2.2 1 1
1 5.0 4 2
1 3.8 3 1
1 4.1 2 2
2 5.5 4 1
2 6.1 5 2
2 4.9 3 1
2 7.2 6 2
2 5.8 4 1
2 6.4 5 2
END DATA.
";

fn run(command: &str) -> Result<String, String> {
    let mut session = Session::new(Dataset::default());
    stubhead_syntax::run(&mut session, &format!("{DATA}{command}\n")).map_err(|e| e.to_string())?;
    Ok(stubhead_output::items_to_csv(&session.output))
}

fn tables(command: &str) -> String {
    run(command).unwrap_or_else(|e| panic!("{command}: {e}"))
}

fn same(reference: &str, variant: &str) {
    let want = tables(reference);
    assert!(want.contains("Table:"), "{reference} printed nothing");
    assert_eq!(tables(variant), want, "{variant} differs from {reference}");
}

fn fails(command: &str, needle: &str) {
    match run(command) {
        Ok(out) => panic!("{command} succeeded silently:\n{out}"),
        Err(e) => assert!(
            e.contains(needle),
            "{command}: error {e:?} lacks {needle:?}"
        ),
    }
}

fn warns(command: &str, needle: &str) {
    let out = tables(command);
    assert!(
        out.contains("Table:"),
        "{command} printed no tables:\n{out}"
    );
    assert!(
        out.contains(&format!("warning: {needle}")),
        "{command}: no warning {needle:?} in\n{out}"
    );
}

#[test]
fn abbreviations_match_full_spellings() {
    let pairs = [
        (
            "FREQUENCIES VARIABLES=y /FORMAT=NOTABLE /STATISTICS=MEAN SEMEAN VARIANCE RANGE SUM.",
            "FREQUENCIES VAR=y /FOR=NOTAB /STA=MEA SEM VAR RAN SUM.",
        ),
        (
            "FREQUENCIES VARIABLES=y /FORMAT=NOTABLE /PERCENTILES=25 50 /NTILES=4.",
            "FREQUENCIES VARIABLES=y /FORMAT=NOTABLE /PER=25 50 /NTI=4.",
        ),
        (
            "DESCRIPTIVES VARIABLES=y z /STATISTICS=MEAN STDDEV SKEWNESS KURTOSIS /MISSING=LISTWISE.",
            "DESCRIPTIVES VAR=y z /STAT=MEAN STD SKE KUR /MIS=LIS.",
        ),
        (
            "CROSSTABS /TABLES=g BY w /CELLS=COUNT ROW COLUMN TOTAL /STATISTICS=CHISQ PHI.",
            "CROSSTABS /TAB=g BY w /CEL=COU ROW COL TOT /STA=CHI PHI.",
        ),
        (
            "MEANS TABLES=y BY g /CELLS=MEAN COUNT STDDEV /STATISTICS=ANOVA.",
            "MEANS TAB=y BY g /CEL=MEA COU STD /STA=ANO.",
        ),
        (
            "T-TEST GROUPS=g(1 2) /VARIABLES=y /CRITERIA=CI(.90).",
            "T-TEST GRO=g(1 2) /VAR=y /CRI=CI(.90).",
        ),
        (
            "ONEWAY y BY g /STATISTICS=DESCRIPTIVES HOMOGENEITY /POSTHOC=TUKEY BONFERRONI.",
            "ONEWAY y BY g /STA=DES HOM /POS=TUK BON.",
        ),
        (
            "CORRELATIONS /VARIABLES=y z /PRINT=ONETAIL NOSIG /STATISTICS=DESCRIPTIVES.",
            "CORRELATIONS /VAR=y z /PRI=ONE NOS /STA=DES.",
        ),
        (
            "REGRESSION /STATISTICS=COEFF R ANOVA /DEPENDENT=y /METHOD=ENTER z.",
            "REGRESSION /STAT=COE R ANO /DEP=y /METHOD=ENTER z.",
        ),
        (
            "EXAMINE VARIABLES=y BY g /PLOT=NONE /STATISTICS=DESCRIPTIVES.",
            "EXAMINE VAR=y BY g /PLO=NON /STA=DES.",
        ),
        (
            "RELIABILITY /VARIABLES=y z w /MODEL=ALPHA /STATISTICS=DESCRIPTIVE /SUMMARY=TOTAL.",
            "RELIABILITY /VAR=y z w /MOD=ALP /STA=DES /SUM=TOT.",
        ),
    ];
    for (full, short) in pairs {
        same(full, short);
    }
}

#[test]
fn spss_and_pspp_aliases_match() {
    same(
        "RELIABILITY /VARIABLES=y z w /STATISTICS=CORR COV.",
        "RELIABILITY /VARIABLES=y z w /STATISTICS=CORRELATIONS COVARIANCE.",
    );
    same(
        "ONEWAY y BY g /POSTHOC=GH TUKEY.",
        "ONEWAY y BY g /POSTHOC=GAMESHOWELL TUKEYHSD.",
    );
    same(
        "FREQUENCIES VARIABLES=y /FORMAT=NOTABLE /STATISTICS=MEAN.",
        "FREQUENCIES VARIABLES=y /FORMAT NOTABLE /STATS MEAN.",
    );
}

#[test]
fn unknown_subcommands_and_keywords_stop_with_an_error() {
    fails(
        "FREQUENCIES VARIABLES=y /STATISITCS=ALL.",
        "unknown subcommand /STATISITCS",
    );
    fails(
        "DESCRIPTIVES VARIABLES=y /BOGUS.",
        "unknown subcommand /BOGUS",
    );
    fails(
        "CROSSTABS /TABLES=g BY w /CELLS=BOGUS.",
        "unknown keyword BOGUS on /CELLS",
    );
    fails(
        "MEANS TABLES=y BY g /CELLS=BOGUS.",
        "unknown keyword BOGUS on /CELLS",
    );
    fails(
        "ONEWAY y BY g /STATISTICS=BOGUS.",
        "unknown keyword BOGUS on /STATISTICS",
    );
    fails(
        "CORRELATIONS /VARIABLES=y z /PRINT=BOGUS.",
        "unknown keyword BOGUS on /PRINT",
    );
    fails(
        "REGRESSION /STATISTICS=BOGUS /DEPENDENT=y /METHOD=ENTER z.",
        "unknown keyword BOGUS",
    );
    fails("EXAMINE VARIABLES=y /BOGUS.", "unknown subcommand /BOGUS");
    fails(
        "RELIABILITY /VARIABLES=y z w /MODEL=BOGUS.",
        "unknown keyword BOGUS on /MODEL",
    );
    fails(
        "T-TEST GROUPS=g(1 2) /VARIABLES=y /BOGUS.",
        "unknown subcommand /BOGUS",
    );
    // `DUN` could be DUNCAN or any of the DUNNETT tests.
    fails("ONEWAY y BY g /POSTHOC=DUN.", "ambiguous");
}

#[test]
fn documented_but_unimplemented_features_warn() {
    warns(
        "DESCRIPTIVES VARIABLES=y z /SORT=MEAN (D).",
        "DESCRIPTIVES: /SORT is not supported yet",
    );
    warns(
        "ONEWAY y BY g /POSTHOC=SNK.",
        "ONEWAY: SNK on /POSTHOC is not supported yet",
    );
    warns(
        "RELIABILITY /VARIABLES=y z w /MODEL=PARALLEL.",
        "RELIABILITY: PARALLEL on /MODEL is not supported yet",
    );
    warns(
        "MEANS TABLES=y BY g /CELLS=MEAN NPCT.",
        "MEANS: NPCT on /CELLS is not supported yet",
    );
    warns(
        "REGRESSION /DEPENDENT=y /METHOD=ENTER z /REGWGT=w.",
        "REGRESSION: /REGWGT is not supported yet",
    );
    warns(
        "FREQUENCIES VARIABLES=g /FORMAT=DFREQ.",
        "FREQUENCIES: DFREQ on /FORMAT is not supported yet",
    );
}

#[test]
fn means_accepts_further_table_lists_after_a_slash() {
    let out = tables("MEANS TABLES=y BY g /z BY g.");
    assert_eq!(out.matches("Table: Report").count(), 2, "{out}");
}

#[test]
fn t_test_confidence_level_is_honoured_and_labelled() {
    // SciPy `ttest_ind(...).confidence_interval(0.90)`: (-3.14623, -1.25377).
    let out = tables("T-TEST GROUPS=g(1 2) /VARIABLES=y /CRITERIA=CI(.90).");
    assert!(out.contains("90% CI Lower,90% CI Upper"), "{out}");
    assert!(out.contains("-3.15,-1.25"), "{out}");
    same(
        "T-TEST GROUPS=g(1 2) /VARIABLES=y /CRITERIA=CI(.90).",
        "T-TEST GROUPS=g(1 2) /VARIABLES=y /CRITERIA=CI(90).",
    );
    same(
        "T-TEST GROUPS=g(1 2) /VARIABLES=y /CRITERIA=CI(.90).",
        "T-TEST GROUPS=g(1 2) /VARIABLES=y /CRITERIA=CIN(90).",
    );
    assert!(tables("T-TEST GROUPS=g(1 2) /VARIABLES=y.").contains("95% CI Lower"));
}
