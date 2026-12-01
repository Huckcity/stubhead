use stubhead_core::{Dataset, Session};
use stubhead_syntax::{run, tokenizer};

fn execute(source: &str) -> String {
    let mut session = Session::new(Dataset::default());
    run(&mut session, source).expect("syntax runs");
    stubhead_output::items_to_csv(&session.output)
}

#[test]
fn tokenizer_splits_commands_and_data_blocks() {
    let lexed = tokenizer::lex(
        "DATA LIST LIST /x.\nBEGIN DATA.\n1\n2\nEND DATA.\nCOMPUTE y = x * 2.\nLIST.",
    )
    .unwrap();
    assert_eq!(lexed.blocks.len(), 1);
    assert_eq!(
        lexed.blocks[0].lines,
        vec!["1".to_string(), "2".to_string()]
    );
    let commands = stubhead_syntax::split_commands(lexed.tokens);
    let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["DATA", "", "COMPUTE", "LIST"]);
}

#[test]
fn tokenizer_handles_comments_and_continuation() {
    let lexed = tokenizer::lex("* a comment.\nCOMPUTE x = 1 +\n 2.\n/* inline */ LIST.").unwrap();
    let commands = stubhead_syntax::split_commands(lexed.tokens);
    let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["COMPUTE", "LIST"]);
}

#[test]
fn compute_builds_new_variables_and_expressions() {
    let csv = execute(
        "DATA LIST LIST NOTABLE /a b.\nBEGIN DATA.\n1 2\n3 4\nEND DATA.\n\
         COMPUTE sum = a + b.\nCOMPUTE prod = a * b.\nCOMPUTE flag = a < b.\nLIST.",
    );
    assert!(
        csv.contains("Table: Data List\na,b,sum,prod,flag\n"),
        "{csv}"
    );
    assert!(csv.contains("1.00,2.00,3.00,2.00,1.00"), "{csv}");
    assert!(csv.contains("3.00,4.00,7.00,12.00,1.00"), "{csv}");
}

#[test]
fn compute_functions_and_sysmis() {
    let csv = execute(
        "DATA LIST LIST NOTABLE /x.\nBEGIN DATA.\n2\n-3\n.\nEND DATA.\n\
         COMPUTE y = abs(x).\nCOMPUTE z = sysmis(x).\nLIST.",
    );
    assert!(csv.contains("2.00,2.00,.00"), "{csv}");
    assert!(csv.contains("-3.00,3.00,.00"), "{csv}");
    assert!(csv.contains(".  ,.  ,1.00"), "{csv}");
}

#[test]
fn if_and_select_if_filter_cases() {
    let csv = execute(
        "DATA LIST LIST NOTABLE /x.\nBEGIN DATA.\n1\n2\n3\n4\nEND DATA.\n\
         COMPUTE grp = 0.\nIF (x > 2) grp = 1.\nSELECT IF (x <> 3).\nLIST.",
    );
    assert!(csv.contains("Table: Data List\nx,grp\n"), "{csv}");
    assert!(csv.contains("1.00,.00"), "{csv}");
    assert!(csv.contains("4.00,1.00"), "{csv}");
    assert!(!csv.contains("3.00,1.00"), "{csv}");
}

#[test]
fn recode_numeric_in_place_and_into() {
    let csv = execute(
        "DATA LIST LIST NOTABLE /x.\nBEGIN DATA.\n1\n2\n3\n4\n9\nEND DATA.\n\
         MISSING VALUES x(9).\n\
         NUMERIC a b (F2.0).\n\
         RECODE x (1 THRU 2=1)(ELSE=COPY) INTO a.\n\
         RECODE x (MISSING=99) INTO b.\n\
         COMPUTE c = x.\nRECODE c (1=10)(2=20)(ELSE=COPY).\nLIST.",
    );
    assert!(csv.contains("Table: Data List\nx,a,b,c\n"), "{csv}");
    assert!(csv.contains("1.00,1,.,10.00"), "{csv}");
    assert!(csv.contains("9.00,9,99,."), "{csv}");
}

#[test]
fn recode_string_to_string_and_numeric() {
    let csv = execute(
        "DATA LIST LIST NOTABLE /s (a4).\nBEGIN DATA.\nab\nxyz\nEND DATA.\n\
         STRING t (A4).\nRECODE s ('ab'='cd')(ELSE=COPY) INTO t.\n\
         NUMERIC n (F2.0).\nRECODE s (CONVERT) INTO n.\nLIST.",
    );
    assert!(csv.contains("Table: Data List\ns,t,n\n"), "{csv}");
    assert!(csv.contains("ab,cd,."), "{csv}");
    assert!(csv.contains("xyz,xyz,."), "{csv}");
}

#[test]
fn count_and_missing_values() {
    let csv = execute(
        "DATA LIST LIST NOTABLE /x y.\nBEGIN DATA.\n1 2\n2 2\n7 3\nEND DATA.\n\
         MISSING VALUES x(7)/y(3).\nCOUNT c = x y (2)/m = x y (MISSING).\nLIST.",
    );
    assert!(csv.contains("Table: Data List\nx,y,c,m\n"), "{csv}");
    assert!(csv.contains("1.00,2.00,1.00,.00"), "{csv}");
}

#[test]
fn fixed_data_list_reads_columns() {
    let csv =
        execute("DATA LIST NOTABLE /a 1-2 b 3 (F1.0).\nBEGIN DATA.\n123\n456\nEND DATA.\nLIST.");
    assert!(csv.contains("Table: Data List\na,b\n"), "{csv}");
    assert!(csv.contains("12,3"), "{csv}");
    assert!(csv.contains("45,6"), "{csv}");
}
