//! RANK.
//!
//! Until 26 Dec 2026 /FRACTION was skipped, SPLIT FILE and FILTER were
//! ignored, `a b (D)` ranked only b downwards and unknown words were passed
//! over, all without an error. Tables marked PSPP are its own Autotest output
//! (`rank.at`).

use stubhead_core::{Dataset, FileAccess, Session};

fn exec(script: &str) -> Result<String, String> {
    let mut session = Session::new(Dataset::default());
    session.file_access = FileAccess::Allowed;
    stubhead_syntax::run(&mut session, script).map_err(|e| e.to_string())?;
    Ok(stubhead_output::items_to_csv(&session.output))
}

fn run(script: &str) -> String {
    exec(script).unwrap_or_else(|e| panic!("{e}\n{script}"))
}

fn run_err(script: &str) -> String {
    match exec(script) {
        Ok(out) => panic!("expected an error from:\n{script}\ngot:\n{out}"),
        Err(e) => e,
    }
}

/// The body of the last `Data List` table, trailing blanks trimmed.
fn last_list(out: &str) -> String {
    const HEAD: &str = "Table: Data List\n";
    let at = out.rfind(HEAD).expect("a Data List table") + HEAD.len();
    out[at..]
        .lines()
        .take_while(|l| !l.is_empty())
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

/// PSPP "RANK with SPLIT FILE": BY groups, RANKIT fractions, split groups.
#[test]
fn split_file_by_and_fraction_match_pspp() {
    let out = run("DATA LIST LIST NOTABLE /a * g1 g2 *.
BEGIN DATA.
2 1 2
2 1 2
3 1 2
4 1 2
5 1 2
1 0 2
2 0 2
6 1 2
9 1 1
END DATA.
SPLIT FILE BY g1.
RANK a (D) BY g2 /TIES=LOW /FRACTION=RANKIT /RANK /NORMAL.
SPLIT FILE OFF.
LIST a Ra Na.");
    assert!(out.contains("a,Na,NORMAL,RANKIT,g2"), "{out}");
    // The first five cases are the first split group of PSPP's example.
    assert_eq!(
        last_list(&out),
        "a,Ra,Na\n2.00,4.000,.5244\n2.00,4.000,.5244\n3.00,3.000,.0000\n4.00,2.000,-.5244\n\
         5.00,1.000,-1.282\n1.00,2.000,.6745\n2.00,1.000,-.6745\n6.00,1.000,.0000\n9.00,1.000,.0000"
    );
}

/// PSPP "RANK with fractional ranks".
#[test]
fn fractional_weights_match_pspp() {
    let out = run("DATA LIST LIST NOTABLE /a * w *.
BEGIN DATA.
1 1.5
2 0.2
3 0.1
4 1
5 1
6 1
7 1
8 1
END DATA.
WEIGHT BY w.
RANK a /FRACTION=TUKEY /PROPORTION /SAVAGE.
LIST.");
    assert_eq!(
        last_list(&out),
        "a,w,Pa,Sa\n1.00,1.50,.1285,-.8016\n2.00,.20,.1776,-.6905\n3.00,.10,.1986,-.6905\n\
         4.00,1.00,.3458,-.5305\n5.00,1.00,.4860,-.2905\n6.00,1.00,.6262,.0262\n\
         7.00,1.00,.7664,.4929\n8.00,1.00,.9065,1.3929"
    );
}

const AB: &str = "DATA LIST LIST NOTABLE /a b f *.
BEGIN DATA.
1 10 1
2 30 0
3 20 1
END DATA.
";

#[test]
fn a_direction_covers_the_variables_before_it() {
    let out = run(&format!("{AB}RANK a b (D). LIST a b Ra Rb."));
    assert_eq!(
        last_list(&out),
        "a,b,Ra,Rb\n1.00,10.00,3.000,3.000\n2.00,30.00,2.000,1.000\n3.00,20.00,1.000,2.000"
    );
    let out = run(&format!("{AB}RANK a (A) b (D). LIST Ra Rb."));
    assert_eq!(
        last_list(&out),
        "Ra,Rb\n1.000,3.000\n2.000,1.000\n3.000,2.000"
    );
}

#[test]
fn filtered_cases_are_not_ranked() {
    let out = run(&format!("{AB}FILTER BY f. RANK a. FILTER OFF. LIST a Ra."));
    assert_eq!(last_list(&out), "a,Ra\n1.00,1.000\n2.00,.\n3.00,2.000");
}

#[test]
fn what_rank_does_not_know_is_an_error() {
    for (sub, want) in [
        ("/BOGUS", "expecting RANK, NORMAL"),
        ("/TIES=MIDDLE", "MEAN, LOW, HIGH, or CONDENSE"),
        ("/TIES MEAN", "expecting `='"),
        ("/FRACTION=X", "BLOM, TUKEY, VW, or RANKIT"),
        ("/MISSING=X", "INCLUDE or EXCLUDE"),
        ("/NTILES", "expecting `('"),
        ("/NTILES(0)", "positive integer"),
        ("/N INTO v w", "Too many variables in INTO"),
        ("/N INTO b", "Variable b already exists"),
        ("/N INTO v /RANK INTO v", "Duplicate variable name v"),
    ] {
        let e = run_err(&format!("{AB}RANK a {sub}."));
        assert!(e.contains(want), "{sub}: {e}");
    }
    let e = run_err("DATA LIST LIST NOTABLE /s (A2). BEGIN DATA.\nx\nEND DATA. RANK s.");
    assert!(e.contains("string variable"), "{e}");
}
