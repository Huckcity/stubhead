//! AUTORECODE: every spelling SPSS and PSPP accept gives the same codes, and
//! every mistake stops with an error instead of a silent no-op.
//!
//! Until v0.5.1 `AUTORECODE VARIABLES=region /INTO rcode.` (the form SPSS's
//! dialog pastes) created nothing and exited 0, because the `=` ended the
//! variable list. `/DESCENDING` (the documented spelling) was ignored, so the
//! codes came out ascending. An unknown source variable or a source/target
//! count mismatch created all-missing targets, also with exit 0.

use stubhead_core::{Dataset, Session};

const DATA: &str = "DATA LIST LIST NOTABLE /x (F8.0) s (A6) q1 q2 q3 (F8.0).
BEGIN DATA
8 pear 1 2 3
1 apple 3 3 1
-901 fig 2 1 1
4 apple 1 2 2
99 kiwi 3 1 3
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

#[test]
fn variables_with_equals_creates_the_target() {
    let out = tables("AUTORECODE VARIABLES=x /INTO y.\nLIST x y.");
    // PSPP autorecode.at "AUTORECODE with /INTO": -901→1, 1→2, 4→3, 8→4, 99→5.
    assert!(
        out.contains("Table: Data List\nx,y\n8,4\n1,2\n-901,1\n4,3\n99,5\n"),
        "{out}"
    );
    same(
        "AUTORECODE x /INTO y.\nLIST x y.",
        "AUTORECODE VARIABLES=x /INTO y.\nLIST x y.",
    );
    same(
        "AUTORECODE x /INTO y.\nLIST x y.",
        "AUTORECODE VARIABLES = x INTO = y.\nLIST x y.",
    );
    same(
        "AUTORECODE s /INTO sc.\nFREQUENCIES sc.",
        "AUTORECODE VARIABLES=s /INTO sc.\nFREQUENCIES VARIABLES=sc.",
    );
}

#[test]
fn descending_is_honoured_in_every_spelling() {
    let out = tables("AUTORECODE x /INTO y /DESCENDING.\nLIST x y.");
    assert!(
        out.contains("Table: Data List\nx,y\n8,2\n1,4\n-901,5\n4,3\n99,1\n"),
        "{out}"
    );
    for spelling in ["DESCEND", "DESC", "descending"] {
        same(
            "AUTORECODE x /INTO y /DESCENDING.\nLIST x y.",
            &format!("AUTORECODE x /INTO y /{spelling}.\nLIST x y."),
        );
    }
    same(
        "AUTORECODE x /INTO y.\nLIST x y.",
        "AUTORECODE x /INTO y /ASCENDING.\nLIST x y.",
    );
}

#[test]
fn source_ranges_follow_dictionary_order() {
    same(
        "AUTORECODE q1 q2 q3 /INTO r1 r2 r3 /GROUP.\nLIST.",
        "AUTORECODE q1 TO q3 /INTO r1 TO r3 /GROUP.\nLIST.",
    );
    same(
        "AUTORECODE x s /INTO a b /PRINT.\nLIST.",
        "AUTORECODE x TO s /INTO a b /PRINT.\nLIST.",
    );
}

#[test]
fn mistakes_stop_with_an_error() {
    fails("AUTORECODE nosuch /INTO y.", "nosuch");
    fails("AUTORECODE x /INTO a b.", "does not match");
    fails("AUTORECODE x q1 /INTO a.", "does not match");
    fails("AUTORECODE x /INTO q1.", "duplicates existing variable");
    fails("AUTORECODE x q1 /INTO a a.", "duplicates");
    fails("AUTORECODE x x /INTO a b.", "appears twice");
    fails("AUTORECODE x y.", "INTO");
    fails("AUTORECODE x /INTO y /FOO.", "unknown subcommand");
    fails("AUTORECODE s /INTO y /BLANK.", "VALID or MISSING");
    fails(
        "AUTORECODE x s /INTO a b /GROUP.",
        "all string or all numeric",
    );
}
