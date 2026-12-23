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
fn plus_and_minus_command_prefixes_run_the_command() {
    let lexed =
        tokenizer::lex("+FREQUENCIES VARIABLES=r.\n-DESCRIPTIVES r.\nCOMPUTE y = -1.").unwrap();
    let commands = stubhead_syntax::split_commands(lexed.tokens);
    let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["FREQUENCIES", "DESCRIPTIVES", "COMPUTE"]);
    assert!(commands[0].tokens[0].is_word("VARIABLES"));

    let src = "DATA LIST LIST NOTABLE /r.\nBEGIN DATA.\n1\n2\n2\nEND DATA.\n";
    let signed = execute(&format!("{src}+FREQUENCIES VARIABLES=r.\n-DESCRIPTIVES r."));
    let plain = execute(&format!("{src}FREQUENCIES VARIABLES=r.\nDESCRIPTIVES r."));
    assert!(signed.contains("Table: Descriptive Statistics"), "{signed}");
    assert_eq!(signed, plain);
}

#[test]
fn a_command_without_a_name_is_an_error_not_skipped() {
    let mut session = Session::new(Dataset::default());
    let err = run(
        &mut session,
        "DATA LIST LIST /r.\nBEGIN DATA.\n1\nEND DATA.\n1 + 2.\nLIST.",
    )
    .expect_err("a nameless command must not run silently");
    assert!(err.to_string().contains("expecting command name"), "{err}");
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

#[test]
fn factor_matrix_in_kmo_and_aic() {
    let csv = execute(
        "SET FORMAT=F20.3.\n\
         MATRIX DATA VARIABLES=ROWTYPE_ v1 v2 v3 /N=100 /FORMAT=LOWER DIAGONAL.\n\
         BEGIN DATA.\n\
         MEAN 0 0 0\n\
         SD 1 1 1\n\
         CORR 1.00\n\
         CORR 0.50 1.00\n\
         CORR 0.40 0.45 1.00\n\
         END DATA.\n\
         FACTOR /MATRIX=IN(COR=*) /ANALYSIS=v1 v2 v3 /EXTRACTION=PC /ROTATION=NOROTATE /PRINT=KMO AIC.",
    );
    assert!(csv.contains("Table: KMO and Bartlett's Test"), "{csv}");
    assert!(csv.contains("Table: Anti-Image Matrices"), "{csv}");
    assert!(csv.contains("Table: Component Matrix"), "{csv}");
}

#[test]
fn regression_statistics_origin_tol_and_save() {
    let csv = execute(
        "DATA LIST LIST NOTABLE /x y.\nBEGIN DATA.\n1 2\n2 4\n3 5\n4 8\n5 10\nEND DATA.\n\
         REGRESSION /VARIABLES=x /DEPENDENT=y /ORIGIN /STATISTICS=DEFAULTS TOL /SAVE=PRED RESID.\n\
         LIST.",
    );
    assert!(csv.contains("Table: Model Summary (y)"), "{csv}");
    assert!(csv.contains("Collinearity Statistics"), "{csv}");
    assert!(csv.contains("x,y,RES1,PRED1"), "{csv}");
}

#[test]
fn examine_shapiro_wilk_and_id() {
    let csv = execute(
        "DATA LIST LIST NOTABLE /x * lbl (A8).\nBEGIN DATA.\n\
         1 one\n2 two\n3 three\n4 four\n5 five\n6 six\n7 seven\n8 eight\n9 nine\n10 ten\n\
         END DATA.\n\
         EXAMINE x /STATISTICS=EXTREME(2) /ID=lbl /PLOT=NPPLOT.",
    );
    assert!(csv.contains(",,,lbl,Value"), "{csv}");
    assert!(csv.contains("x,Highest,1,ten,10.00"), "{csv}");
    assert!(csv.contains("Table: Tests of Normality"), "{csv}");
    assert!(csv.contains("Shapiro-Wilk"), "{csv}");
}

#[test]
fn descriptives_mean_only_and_listwise() {
    let csv = execute(
        "DATA LIST LIST NOTABLE /x y.\nBEGIN DATA.\n1 10\n2 .\n3 30\nEND DATA.\n\
         DESCRIPTIVES ALL /STAT=MEAN /MISSING=LISTWISE.",
    );
    assert!(csv.contains(",N,Mean\n"), "{csv}");
    assert!(!csv.contains("Std Dev"), "{csv}");
    assert!(csv.contains("x,2,2.00"), "{csv}");
}

#[test]
fn crosstabs_integer_mode_and_three_way() {
    let csv = execute(
        "DATA LIST LIST NOTABLE /x y z.\nBEGIN DATA.\n\
         1 1 1\n2 2 1\n1 2 2\n2 1 2\n\
         END DATA.\n\
         CROSSTABS TABLES=x BY y BY z /STATISTICS=CHISQ.\n\
         CROSSTABS VARIABLES=x (1,2) y (1,2) /TABLES=x BY y.",
    );
    assert!(csv.contains("Table: x × y × z"), "{csv}");
    assert!(csv.contains("Table: Chi-Square Tests"), "{csv}");
    assert!(csv.contains("Table: x × y\n"), "{csv}");
}
