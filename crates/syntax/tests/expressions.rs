//! Expression names, functions, vectors and scratch variables
//! (`src/expr.rs`, `COMPUTE`/`IF`/`VECTOR`/`SORT CASES`/`RECODE`).
//!
//! Until 19 Dec 2026 an unknown function or variable in an expression
//! evaluated to system-missing without a word, so `COMPUTE x = NOSUCHFN(a)`,
//! `MEAN.2(a, b)`, `ANY(a, 1, 2)` or `SD(a, b, c)` all produced an empty
//! column. `VECTOR v = a TO d` created a stray `v1` instead of a vector,
//! `COMPUTE #x = …` wrote a visible data column that `#x` never read back,
//! `SORT CASES BY a b (D)` sorted `a` ascending and `RECODE nosuchvar` did
//! nothing. Expected values follow PSPP's `operations.def` and SciPy.

use stubhead_core::{Dataset, Session};

const DATA: &str = "DATA LIST LIST NOTABLE /a (F8.2) b (F8.2) c (F8.2) d (F8.2) s (A8).
BEGIN DATA
1 2 3 4 hello
5 . 7 8 world
END DATA.
";

fn run(src: &str) -> Result<String, String> {
    let mut session = Session::new(Dataset::default());
    stubhead_syntax::run(&mut session, &format!("{DATA}{src}\n")).map_err(|e| e.to_string())?;
    Ok(stubhead_output::items_to_csv(&session.output))
}

/// The rows of the last LIST table (header first).
fn list(src: &str) -> Vec<Vec<String>> {
    let out = run(&format!("{src}\nLIST.")).unwrap_or_else(|e| panic!("{src}: {e}"));
    let table = out.rsplit("Table: Data List\n").next().unwrap();
    table
        .lines()
        .take_while(|l| !l.is_empty())
        .map(|l| l.split(',').map(|c| c.trim().to_string()).collect())
        .collect()
}

/// The values of `var` in the LIST output, one per case.
fn column(src: &str, var: &str) -> Vec<String> {
    let rows = list(src);
    let i = rows[0]
        .iter()
        .position(|h| h == var)
        .unwrap_or_else(|| panic!("no column {var} in {:?}", rows[0]));
    rows[1..].iter().map(|r| r[i].clone()).collect()
}

fn fails(src: &str, needle: &str) {
    match run(src) {
        Ok(out) => panic!("{src} succeeded silently:\n{out}"),
        Err(e) => assert!(e.contains(needle), "{src}: error {e:?} lacks {needle:?}"),
    }
}

#[test]
fn unknown_names_are_errors() {
    fails(
        "COMPUTE x = NOSUCHFN(a).",
        "No function or vector named NOSUCHFN",
    );
    fails("COMPUTE x = nosuch + 1.", "Unknown identifier nosuch");
    fails("IF (nosuch = 1) x = 2.", "Unknown identifier nosuch");
    fails("SELECT IF nosuch > 1.", "Unknown identifier nosuch");
    fails(
        "DO IF a > 1.\nCOMPUTE x = 1.\nELSE IF nosuch = 2.\nCOMPUTE x = 2.\nEND IF.",
        "Unknown identifier nosuch",
    );
    fails(
        "COMPUTE x = XDATE.YEAR(a).",
        "XDATE.YEAR is not supported yet",
    );
    fails("COMPUTE x = SD(a).", "SD takes at least 2 arguments, not 1");
    fails(
        "COMPUTE x = RANGE(a, 1, 2, 3).",
        "RANGE must have an odd number of arguments",
    );
    fails("COMPUTE x = ANY.2(a, 1, 2).", "cannot accept suffix .2");
    fails("COMPUTE x = MEAN.4(a, b, c).", "at most 3 (not 4)");
    fails(
        "COMPUTE x = MEAN(d TO a).",
        "d TO a is not valid syntax since d is after a",
    );
    // A COMPUTE may read its own new target, as in PSPP.
    assert_eq!(column("COMPUTE n = SUM(n, a).", "n"), ["1.00", "5.00"]);
}

#[test]
fn statistical_functions_follow_pspp() {
    let src = "COMPUTE m = MEAN(a TO d).
COMPUTE m2 = MEAN.4(a, b, c, d).
COMPUTE sd = SD(a, b, c, d).
COMPUTE v = VARIANCE(a, b, c, d).
COMPUTE cv = CFVAR(a, b, c, d).
COMPUTE med = MEDIAN(a, b, c, d).
COMPUTE mn = MIN(a TO d).
COMPUTE mx = MAX.3(a TO d).
COMPUTE sm = SUM(b).
FORMATS m TO sm (F10.4).";
    assert_eq!(column(src, "m"), ["2.5000", "6.6667"]);
    assert_eq!(column(src, "m2"), ["2.5000", "."]);
    assert_eq!(column(src, "sd"), ["1.2910", "1.5275"]);
    assert_eq!(column(src, "v"), ["1.6667", "2.3333"]);
    assert_eq!(column(src, "cv"), [".5164", ".2291"]);
    assert_eq!(column(src, "med"), ["2.5000", "7.0000"]);
    assert_eq!(column(src, "mn"), ["1.0000", "5.0000"]);
    assert_eq!(column(src, "mx"), ["4.0000", "8.0000"]);
    assert_eq!(column(src, "sm"), ["2.0000", "."]);
}

#[test]
fn any_range_rounding_and_mod() {
    let src = "COMPUTE an = ANY(a, 5, 9).
COMPUTE anm = ANY(b, 2, 9).
COMPUTE rg = RANGE(c, 1, 2, 6, 8).
COMPUTE r1 = RND(-2.5).
COMPUTE r2 = RND(7.3, 0.5).
COMPUTE t1 = TRUNC(2.9999999999999996).
COMPUTE t2 = TRUNC(-7.3, 0.5).
COMPUTE md = MOD(-7, 3).
COMPUTE md0 = MOD(0, b).
FORMATS an TO md0 (F8.2).";
    assert_eq!(column(src, "an"), [".00", "1.00"]);
    assert_eq!(column(src, "anm"), ["1.00", "."]);
    assert_eq!(column(src, "rg"), [".00", "1.00"]);
    assert_eq!(column(src, "r1"), ["-3.00", "-3.00"]);
    assert_eq!(column(src, "r2"), ["7.50", "7.50"]);
    assert_eq!(column(src, "t1"), ["3.00", "3.00"]);
    assert_eq!(column(src, "t2"), ["-7.00", "-7.00"]);
    assert_eq!(column(src, "md"), ["-1.00", "-1.00"]);
    assert_eq!(column(src, "md0"), [".00", ".00"]);
}

#[test]
fn string_functions_follow_pspp() {
    let src = "STRING t1 TO t7 (A12).
COMPUTE t1 = SUBSTR(s, 2).
COMPUTE t2 = REPLACE('a-b-c', '-', '+').
COMPUTE t3 = REPLACE('a-b-c', '-', '+', 1).
COMPUTE t4 = LPAD('7', 3, '0').
COMPUTE t5 = STRUNC('ab  cd', 4).
COMPUTE t6 = LTRIM('xxab', 'x').
COMPUTE t7 = MAX(s, 'jelly').
COMPUTE i1 = INDEX('abcabc', 'bc').
COMPUTE i2 = RINDEX('abcabc', 'bc').
COMPUTE i3 = INDEX('abcabc', 'xxca', 2).
COMPUTE as = ANY(s, 'world', 'x').
FORMATS i1 TO as (F8.0).";
    assert_eq!(column(src, "t1"), ["ello", "orld"]);
    assert_eq!(column(src, "t2"), ["a+b+c", "a+b+c"]);
    assert_eq!(column(src, "t3"), ["a+b-c", "a+b-c"]);
    assert_eq!(column(src, "t4"), ["007", "007"]);
    assert_eq!(column(src, "t5"), ["ab", "ab"]);
    assert_eq!(column(src, "t6"), ["ab", "ab"]);
    assert_eq!(column(src, "t7"), ["jelly", "world"]);
    assert_eq!(column(src, "i1"), ["2", "2"]);
    assert_eq!(column(src, "i2"), ["5", "5"]);
    assert_eq!(column(src, "i3"), ["3", "3"]);
    assert_eq!(column(src, "as"), ["0", "1"]);
}

#[test]
fn distribution_functions_match_scipy() {
    // scipy.stats 1.x: norm.cdf(1.96), chi2.sf(3.84, 1), t.cdf(-2, 10),
    // norm.ppf(0.975). A 278-value grid against SciPy agreed to 1e-10.
    let src = "COMPUTE p1 = CDF.NORMAL(1.96, 0, 1).
COMPUTE p2 = SIG.CHISQ(3.84, 1).
COMPUTE p3 = CDF.T(-2, 10).
COMPUTE p4 = PROBIT(0.975).
COMPUTE p5 = CDF.NORMAL(1, 0, -1).
FORMATS p1 TO p5 (F18.12).
FORMATS p4 (F18.10).";
    assert_eq!(column(src, "p1")[0], ".975002104852");
    assert_eq!(column(src, "p2")[0], ".050043521249");
    assert_eq!(column(src, "p3")[0], ".036694017385");
    assert_eq!(column(src, "p4")[0], "1.9599639845");
    // A parameter outside the domain is system-missing, as in PSPP.
    assert_eq!(column(src, "p5")[0], ".");
}

#[test]
fn vectors_read_and_write() {
    let src = "VECTOR v = a TO d.
LOOP #i = 1 TO 4.
COMPUTE v(#i) = v(#i) * 10.
END LOOP.
COMPUTE third = v(3).
COMPUTE out = v(9).
VECTOR w(2).
COMPUTE w(2) = a + 1.
IF (a = 50) v(1) = 0.";
    let rows = list(src);
    assert_eq!(
        rows[0],
        ["a", "b", "c", "d", "s", "third", "out", "w1", "w2"],
        "VECTOR v = … must not create variables"
    );
    assert_eq!(column(src, "a"), ["10.00", ".00"]);
    assert_eq!(column(src, "d"), ["40.00", "80.00"]);
    assert_eq!(column(src, "third"), ["30.00", "70.00"]);
    assert_eq!(column(src, "out"), [".", "."]);
    assert_eq!(column(src, "w2"), ["11.00", "51.00"]);
    fails("COMPUTE nov(1) = 2.", "there is no vector named nov");
    fails(
        "NUMERIC x1.\nVECTOR x(2).",
        "x1 is an existing variable name",
    );
    fails(
        "VECTOR v = a TO d.\nVECTOR v = a.",
        "A vector named v already exists",
    );
}

#[test]
fn scratch_variables_stay_out_of_the_file_and_carry_over() {
    let src = "COMPUTE #x = a * 5.
IF (a = 5) #y = 7.
COMPUTE y = #x.
COMPUTE z = #y.";
    let rows = list(src);
    assert!(!rows[0].iter().any(|h| h.starts_with('#')), "{:?}", rows[0]);
    assert_eq!(column(src, "y"), ["5.00", "25.00"]);
    // Initialized to 0 for the first case, then kept from case to case.
    assert_eq!(column(src, "z"), [".00", "7.00"]);
}

#[test]
fn procedure_variable_lists_refuse_unknown_names() {
    fails(
        "FREQUENCIES a nosuchvar.",
        "nosuchvar is not a variable name",
    );
    fails(
        "CORRELATIONS /VARIABLES=a nosuch.",
        "nosuch is not a variable name",
    );
    fails(
        "DESCRIPTIVES VARIABLES=a b zz /STATISTICS=MEAN.",
        "zz is not a variable name",
    );
    fails("CROSSTABS /TABLES=a BY zz.", "zz is not a variable name");
    fails(
        "T-TEST GROUPS=a(1 5) /VARIABLES=zz.",
        "zz is not a variable name",
    );
    fails(
        "REGRESSION /DEPENDENT=a /METHOD=ENTER b zz.",
        "zz is not a variable name",
    );
    // Keywords inside variable lists, and subcommands written without `/`.
    assert!(run("CROSSTABS TABLES a BY c.").unwrap().contains("Table:"));
    assert!(
        run("CROSSTABS VARIABLES a (1,5) c (1,7) /TABLES a BY c.")
            .unwrap()
            .contains("Table:")
    );
    assert!(
        run("MEANS TABLES=c BY a /d BY a cells = mean count.")
            .unwrap()
            .contains("Table:")
    );
    // (Two cases are too few to fit; the point is that the names pass.)
    let reg = run("REGRESSION /DEPENDENT=d /METHOD=ENTER a c.");
    assert!(
        !format!("{reg:?}").contains("not a variable name"),
        "{reg:?}"
    );
}

#[test]
fn sort_cases_direction_covers_the_list() {
    // PSPP: a direction applies to every variable since the previous one.
    let src = "SORT CASES BY a c (D).";
    assert_eq!(column(src, "a"), ["5.00", "1.00"]);
    assert_eq!(column("SORT CASES BY a (DOWN).", "a"), ["5.00", "1.00"]);
    assert_eq!(column("SORT CASES BY a (UP).", "a"), ["1.00", "5.00"]);
    fails("SORT CASES BY a (X).", "expecting A or D");
    fails("SORT CASES BY nosuch.", "nosuch");
}

#[test]
fn recode_sources_are_checked_and_ordered_by_the_dictionary() {
    fails("RECODE nosuch (1=2).", "nosuch is not a variable name");
    let src = "RECODE a TO c (1=100) (5=500).";
    assert_eq!(column(src, "a"), ["100.00", "500.00"]);
    assert_eq!(column(src, "d"), ["4.00", "8.00"]);
}
