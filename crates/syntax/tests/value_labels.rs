//! VALUE LABELS replaces a variable's labels; ADD VALUE LABELS adds to them.
//! Either way, a value that already has a label takes the new one.
//!
//! Until 0.5.1 both commands appended to the existing set and lookups took the
//! first match, so relabelling a category had no effect and printed no error:
//! `VALUE LABELS region 1 'North East'` on a file that already said 'North'
//! still printed 'North'.

use stubhead_core::{Dataset, Session};

const DATA: &str = "DATA LIST LIST NOTABLE /r (F1.0) s (A1).
BEGIN DATA
1 a
2 b
3 a
END DATA.
VALUE LABELS r 1 'One' 2 'Two' 3 'Three' /s 'a' 'Apple' 'b' 'Banana'.
";

fn csv(command: &str) -> String {
    let mut session = Session::new(Dataset::default());
    stubhead_syntax::run(&mut session, &format!("{DATA}{command}\n"))
        .unwrap_or_else(|e| panic!("{command}: {e}"));
    stubhead_output::items_to_csv(&session.output)
}

#[test]
fn value_labels_replaces_the_whole_set() {
    let out = csv("VALUE LABELS r 1 'Uno'.\nFREQUENCIES VARIABLES=r.");
    assert!(out.contains("Valid,Uno,1,"), "{out}");
    assert!(
        !out.contains("Two") && !out.contains("Three"),
        "old labels kept:\n{out}"
    );
}

#[test]
fn add_value_labels_relabels_one_value_and_keeps_the_rest() {
    let out = csv("ADD VALUE LABELS r 1 'Uno' 4 'Four'.\nFREQUENCIES VARIABLES=r.");
    assert!(out.contains("Valid,Uno,1,"), "{out}");
    assert!(
        out.contains(",Two,1,") && out.contains(",Three,1,"),
        "{out}"
    );
    assert!(!out.contains(",One,"), "old label for 1 kept:\n{out}");
}

#[test]
fn string_values_are_relabelled_too() {
    let out = csv("ADD VALUE LABELS s 'a' 'Apricot'.\nFREQUENCIES VARIABLES=s.");
    assert!(out.contains("Apricot,2,"), "{out}");
    assert!(out.contains("Banana,1,"), "{out}");
    assert!(!out.contains("Apple"), "{out}");
}

#[test]
fn the_last_label_for_a_value_in_one_command_wins() {
    let out = csv("VALUE LABELS r 1 'First' 1 'Second'.\nFREQUENCIES VARIABLES=r.");
    assert!(out.contains("Valid,Second,1,"), "{out}");
    assert!(!out.contains("First"), "{out}");
}

#[test]
fn other_variables_keep_their_labels() {
    let out = csv("VALUE LABELS r 1 'Uno'.\nFREQUENCIES VARIABLES=r s.");
    assert!(
        out.contains("Apple,2,") && out.contains("Banana,1,"),
        "{out}"
    );
}
