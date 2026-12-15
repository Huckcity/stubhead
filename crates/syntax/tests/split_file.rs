//! SPLIT FILE output says which group each table belongs to.
//!
//! Until 0.5.1, `SPLIT FILE BY g` (LAYERED, the default) printed one table per
//! group and no group values for every procedure except FREQUENCIES' Statistics
//! table: DESCRIPTIVES, CROSSTABS, MEANS, T-TEST, CORRELATIONS and REGRESSION
//! output gave the right numbers with nothing to say which group they were for.

use stubhead_core::{Dataset, Session};

const DATA: &str = "DATA LIST LIST NOTABLE /g x y (F8.2).
BEGIN DATA
1 2 3
1 4 5
1 6 4
2 8 9
2 10 12
2 9 10
END DATA.
";

fn csv(command: &str) -> String {
    let mut session = Session::new(Dataset::default());
    stubhead_syntax::run(&mut session, &format!("{DATA}{command}\n"))
        .unwrap_or_else(|e| panic!("{command}: {e}"));
    stubhead_output::items_to_csv(&session.output)
}

/// The tables that follow each "Split Values" table, keyed by the group value.
fn groups(out: &str) -> Vec<(String, String)> {
    let mut result = Vec::new();
    for chunk in out.split("Table: Split Values\nVariable,Value\n").skip(1) {
        let (value_line, rest) = chunk.split_once('\n').unwrap_or((chunk, ""));
        result.push((value_line.to_string(), rest.to_string()));
    }
    result
}

#[test]
fn layered_split_labels_every_group() {
    for procedure in [
        "DESCRIPTIVES VARIABLES=x.",
        "CROSSTABS /TABLES=x BY y.",
        "MEANS TABLES=x.",
        "T-TEST VARIABLES=x /TESTVAL=5.",
        "CORRELATIONS VARIABLES=x y.",
        "REGRESSION /DEPENDENT=y /METHOD=ENTER x.",
    ] {
        for mode in ["", "LAYERED "] {
            let out = csv(&format!("SPLIT FILE {mode}BY g.\n{procedure}"));
            let found = groups(&out);
            let values: Vec<&str> = found.iter().map(|(v, _)| v.as_str()).collect();
            assert_eq!(values, ["g,1.00", "g,2.00"], "{mode}{procedure}:\n{out}");
            for (value, tables) in &found {
                assert!(
                    tables.contains("Table:"),
                    "{procedure}: no output after {value}:\n{out}"
                );
            }
        }
    }
}

#[test]
fn layered_groups_hold_their_own_numbers() {
    // Group 1: x = 2, 4, 6 (mean 4); group 2: x = 8, 10, 9 (mean 9).
    let out = csv("SPLIT FILE BY g.\nDESCRIPTIVES VARIABLES=x.");
    let found = groups(&out);
    assert_eq!(found.len(), 2, "{out}");
    assert!(found[0].1.contains("x,3,4.00"), "group 1:\n{}", found[0].1);
    assert!(found[1].1.contains("x,3,9.00"), "group 2:\n{}", found[1].1);
}

#[test]
fn separate_and_layered_agree_where_tables_cannot_be_layered() {
    let layered = csv("SPLIT FILE LAYERED BY g.\nDESCRIPTIVES VARIABLES=x y.");
    let separate = csv("SPLIT FILE SEPARATE BY g.\nDESCRIPTIVES VARIABLES=x y.");
    assert_eq!(layered, separate);
}

#[test]
fn split_file_off_returns_to_one_table() {
    let out = csv("SPLIT FILE BY g.\nSPLIT FILE OFF.\nDESCRIPTIVES VARIABLES=x.");
    assert!(!out.contains("Split Values"), "{out}");
    assert!(out.contains("x,6,6.50"), "{out}");
}

#[test]
fn split_values_show_value_labels() {
    // SPSS names a labelled group by its label (region = North), not its code.
    // Values without a label still print formatted.
    for mode in ["", "SEPARATE "] {
        let out = csv(&format!(
            "VALUE LABELS g 1 'North'.\nSPLIT FILE {mode}BY g.\nDESCRIPTIVES VARIABLES=x."
        ));
        let found: Vec<String> = groups(&out).into_iter().map(|(v, _)| v).collect();
        assert_eq!(found, ["g,North", "g,2.00"], "{mode}: {out}");
    }
}
