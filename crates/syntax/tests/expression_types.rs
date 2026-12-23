//! Expression types (`expr::type_of` / `check_type`) and the IF condition
//! boundary (`expr::parse_prefix`).
//!
//! Until 22 Dec 2026 a string expression assigned to a new numeric variable
//! (`COMPUTE y = SUBSTR(s, 2)`) gave an all-missing column, `s + 1` and
//! `EXP(s)` evaluated to system-missing, `IF MISSING(a) a = 1` was refused
//! because the condition had no parentheses, and the same IF inside an
//! INPUT PROGRAM ended the block without a word. Messages follow PSPP's
//! `expressions/parse.c` and `tests/language/expressions/parse.at`.

use stubhead_core::{Dataset, Session};

const DATA: &str = "DATA LIST LIST NOTABLE /a (F8.2) b (F8.2) s (A8).
BEGIN DATA
1 2 hello
. 7 world
5 . abc
END DATA.
";

fn run(src: &str) -> Result<String, String> {
    let mut session = Session::new(Dataset::default());
    stubhead_syntax::run(&mut session, &format!("{DATA}{src}\n")).map_err(|e| e.to_string())?;
    Ok(stubhead_output::items_to_csv(&session.output))
}

fn column(src: &str, var: &str) -> Vec<String> {
    let out = run(&format!("{src}\nLIST.")).unwrap_or_else(|e| panic!("{src}: {e}"));
    let table = out.rsplit("Table: Data List\n").next().unwrap();
    let rows: Vec<Vec<String>> = table
        .lines()
        .take_while(|l| !l.is_empty())
        .map(|l| l.split(',').map(|c| c.trim().to_string()).collect())
        .collect();
    let i = rows[0]
        .iter()
        .position(|h| h == var)
        .unwrap_or_else(|| panic!("no column {var} in {:?}", rows[0]));
    rows[1..].iter().map(|r| r[i].clone()).collect()
}

fn fails(src: &str, needle: &str) {
    match run(src) {
        Ok(out) => panic!("{src} succeeded silently:\n{out}"),
        Err(e) => assert!(e.contains(needle), "{src}: expected {needle:?} in {e:?}"),
    }
}

#[test]
fn string_into_new_numeric_variable_is_refused() {
    fails(
        "COMPUTE y = SUBSTR(s, 2).",
        "This command tries to create a new variable y by assigning a string value to it",
    );
    fails("COMPUTE y = s.", "e.g. STRING y(A20).");
    fails("IF (a > 0) y = UPCASE(s).", "create a new variable y");
}

#[test]
fn assignment_type_must_match_the_target() {
    fails(
        "COMPUTE a = s.",
        "Type mismatch: expression has type 'string', but a numeric value is required.",
    );
    fails(
        "COMPUTE s = 1.",
        "Type mismatch: expression has type 'number', but a string value is required.",
    );
    fails("COMPUTE s = a > 1.", "expression has type 'boolean'");
    // A string target declared first takes a string expression.
    assert_eq!(
        column("STRING t (A8).\nCOMPUTE t = SUBSTR(s, 2).", "t"),
        ["ello", "orld", "bc"]
    );
}

#[test]
fn operators_check_their_operands() {
    fails("COMPUTE y = s + 1.", "Both operands of + must be numeric.");
    fails(
        "COMPUTE y = -s.",
        "The unary - operator requires a numeric operand.",
    );
    fails(
        "COMPUTE y = NOT s.",
        "The unary NOT operator requires a numeric operand.",
    );
    fails(
        "COMPUTE y = a < s.",
        "Both operands of < must have the same type.",
    );
    fails(
        "COMPUTE y = s AND a.",
        "Both operands of AND must be numeric.",
    );
    fails(
        "SELECT IF s.",
        "Type mismatch: expression has string type, but a boolean value is required here.",
    );
    fails(
        "DO IF s.\nCOMPUTE y = 1.\nEND IF.",
        "boolean value is required",
    );
}

#[test]
fn functions_check_their_argument_types() {
    fails(
        "COMPUTE y = EXP(s).",
        "Type mismatch invoking EXP(number) as EXP(string).",
    );
    fails(
        "COMPUTE y = MOD(s, 2).",
        "Type mismatch invoking MOD(number, number) as MOD(string, number).",
    );
    fails(
        "COMPUTE y = RND(s).",
        "Function invocation RND(string) does not match any known function.  Candidates are:\nRND(number)\nRND(number, number)\nRND(number, number, number).",
    );
    fails("COMPUTE y = LENGTH(a).", "LENGTH(string) as LENGTH(number)");
    fails(
        "COMPUTE y = SUM(s, a).",
        "SUM(number[, number]...) as SUM(string, number)",
    );
    fails(
        "COMPUTE y = MAX(a, s).",
        "MAX(number, string) does not match",
    );
    // Functions that take either type keep working.
    assert_eq!(
        column("COMPUTE y = LENGTH(s).", "y"),
        ["5.00", "5.00", "3.00"]
    );
    assert_eq!(
        column("COMPUTE y = MISSING(a).", "y"),
        [".00", "1.00", ".00"]
    );
    assert_eq!(
        column("COMPUTE y = ANY(s, 'abc', 'x').", "y"),
        [".00", ".00", "1.00"]
    );
    assert_eq!(
        column("STRING m (A8).\nCOMPUTE m = MAX(s, 'b').", "m"),
        ["hello", "world", "b"]
    );
}

#[test]
fn if_condition_needs_no_parentheses() {
    assert_eq!(
        column("IF MISSING(a) a = 9.", "a"),
        ["1.00", "9.00", "5.00"]
    );
    assert_eq!(column("IF a > 2 y = 1.", "y"), [".", ".", "1.00"]);
    assert_eq!(
        column("IF a EQ 1 AND b = 2 y = 3.", "y"),
        ["3.00", ".", "."]
    );
    assert_eq!(column("IF (a < 2) y = 1.", "y"), ["1.00", ".", "."]);
    assert_eq!(column("IF (a) + 1 > 3 y = 1.", "y"), [".", ".", "1.00"]);
    fails("IF (a > 1).", "expecting a target variable name");
    fails("IF (a > 1) y.", "expecting `=` after the target y");
}

#[test]
fn unparenthesised_if_inside_input_program() {
    let src = "INPUT PROGRAM.
LOOP #i = 1 TO 4.
COMPUTE x = #i.
IF x > 2 y = 1.
END CASE.
END LOOP.
END FILE.
END INPUT PROGRAM.
LIST.";
    let mut session = Session::new(Dataset::default());
    stubhead_syntax::run(&mut session, src).unwrap();
    let out = stubhead_output::items_to_csv(&session.output);
    let table = out.rsplit("Table: Data List\n").next().unwrap();
    let lines: Vec<&str> = table.lines().take_while(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 5, "{out}");
    assert!(lines[3].starts_with("3.00,1.00"), "{out}");
}

#[test]
fn not_equal_and_string_literal_joining() {
    assert_eq!(column("COMPUTE y = a ~= 1.", "y"), [".00", ".", "1.00"]);
    assert_eq!(column("COMPUTE y = a <> 1.", "y"), [".00", ".", "1.00"]);
    assert_eq!(
        column("STRING t (A12).\nCOMPUTE t = 'ab' + 'cd'.", "t"),
        ["abcd", "abcd", "abcd"]
    );
}
