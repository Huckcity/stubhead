//! AGGREGATE, LIST /CASES and DATA LIST FILE= record counting.
//!
//! Until 21 Dec 2026 AGGREGATE dropped labelled targets (`/m 'Mean' =
//! MEAN(x)`) and paired `/a b = MEAN(x y)` wrongly, ignored case weights,
//! user-missing values, `/MISSING=COLUMNWISE`, `/PRESORTED`, `(D)` and
//! `OUTFILE='file'`, returned system-missing for PGT/PLT/PIN/POUT/FIN/FOUT,
//! and created nothing for an unknown function, all without a word. LIST
//! ignored `/CASES`, and a fixed-format DATA LIST FILE= read a phantom
//! all-missing case from the file's final newline.
//!
//! The expected tables are PSPP's own output from its Autotest suite
//! (`tests/language/commands/aggregate.at` and `list.at`), copied byte for
//! byte; `fixtures/aggregate_*.csv` are the two tables CHECK_AGGREGATE
//! expects, and the scripts below are its macro expanded by hand.

use std::path::PathBuf;

use stubhead_core::{Dataset, FileAccess, Session};

fn session() -> Session {
    let mut session = Session::new(Dataset::default());
    session.file_access = FileAccess::Allowed;
    session
}

fn run(script: &str) -> String {
    let mut session = session();
    stubhead_syntax::run(&mut session, script).unwrap_or_else(|e| panic!("{e}\n{script}"));
    stubhead_output::items_to_csv(&session.output)
}

fn run_err(script: &str) -> String {
    let mut session = session();
    match stubhead_syntax::run(&mut session, script) {
        Ok(()) => panic!(
            "expected an error from:\n{script}\ngot:\n{}",
            stubhead_output::items_to_csv(&session.output)
        ),
        Err(e) => e.to_string(),
    }
}

/// The last `Data List` table, with trailing blanks trimmed from each line
/// (PSPP pads system-missing cells; the comparison is on content).
fn last_list(out: &str) -> String {
    let start = out
        .rfind("Table: Data List\n")
        .unwrap_or_else(|| panic!("no LIST in:\n{out}"));
    let rest = &out[start..];
    let end = rest.find("\n\n").unwrap_or(rest.len());
    trim_lines(&rest[..end])
}

fn trim_lines(s: &str) -> String {
    s.trim_end()
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

const AGG_DATA: &str = "DATA LIST NOTABLE /G N 1-2 S 3(a) W 4.
BEGIN DATA.
2 42
1001
4 41
3112
1112
2661
1221
2771
1331
1441
2881
1551
END DATA.
WEIGHT BY w.
MISSING VALUES n(4) s('4').
";

const AGG_FUNCS: &str = "        /DOCUMENT
        /BREAK=g
        /N = n
        /NI = n./
        NU = nu
        /NUI = nu./
        NFGT2 = fgt(n, 2)
        /NFGT2I = fgt.(n, 2)
        /SFGT2 = fgt(s, '2')
        /SFGT2I = fgt.(s, '2')
        /NFIN23 = fin(n, 2, 3)
        /NFIN23I = fin.(n, 2, 3)
        /SFIN23 = fin(s, '2', '3')
        /SFIN23I = fin.(s, '2', '3')
        /NFLT2 = flt(n, 2)
        /NFLT2I = flt.(n, 2)
        /SFLT2 = flt(s, '2')
        /SFLT2I = flt.(s, '2')
        /NFIRST = first(n)
        /NFIRSTI = first.(n)
        /SFIRST = first(s)
        /SFIRSTI = first.(s)
        /NFOUT23 = fout(n, 3, 2)
        /NFOUT23I = fout.(n, 3, 2)
        /SFOUT23 = fout(s, '3', '2')
        /SFOUT23I = fout.(s, '3', '2')
        /NLAST = last(n)
        /NLASTI = last.(n)
        /SLAST = last(s)
        /SLASTI = last.(s)
        /NMAX = max(n)
        /NMAXI = max.(n)
        /SMAX = max(s)
        /SMAXI = max.(s)
        /NMEAN = mean(n)
        /NMEANI = mean.(n)
        /NMIN = min(n)
        /NMINI = min.(n)
        /SMIN = min(s)
        /SMINI = min.(s)
        /NN = n(n)
        /NNI = n.(n)
        /SN = n(s)
        /SNI = n.(s)
        /NNMISS = nmiss(n)
        /NNMISSI = nmiss.(n)
        /SNMISS = nmiss(s)
        /SNMISSI = nmiss.(s)
        /NNU = nu(n)
        /NNUI = nu.(n)
        /SNU = nu(s)
        /SNUI = nu.(s)
        /NNUMISS = numiss(n)
        /NNUMISSI = numiss.(n)
        /SNUMISS = numiss(s)
        /SNUMISSI = numiss.(s)
        /NPGT2 = pgt(n, 2)
        /NPGT2I = pgt.(n, 2)
        /SPGT2 = pgt(s, '2')
        /SPGT2I = pgt.(s, '2')
        /NPIN23 = pin(n, 2, 3)
        /NPIN23I = pin.(n, 2, 3)
        /SPIN23 = pin(s, '2', '3')
        /SPIN23I = pin.(s, '2', '3')
        /NPLT2 = plt(n, 2)
        /NPLT2I = plt.(n, 2)
        /SPLT2 = plt(s, '2')
        /SPLT2I = plt.(s, '2')
        /NPOUT23 = pout(n, 2, 3)
        /NPOUT23I = pout.(n, 2, 3)
        /SPOUT23 = pout(s, '2', '3')
        /SPOUT23I = pout.(s, '2', '3')
        /NMEDIAN = median(n)
        /NMEDIANI = median.(n)
        /NSD = sd(n)
        /NSDI = sd.(n)
        /NSUM = sum(n)
        /NSUMI = sum.(n).
";

fn check_aggregate(outfile: &str, presorted: bool, columnwise: bool, after: &str) -> String {
    let mut s = String::from(AGG_DATA);
    if outfile == "outfile=aggregate" {
        s.push_str("DATASET DECLARE aggregate.\n");
    }
    if presorted {
        s.push_str("SORT CASES BY g.\n");
    }
    s.push_str(&format!("AGGREGATE {outfile}"));
    if columnwise {
        s.push_str(" /MISSING=COLUMNWISE");
    }
    if presorted {
        s.push_str(" /PRESORTED");
    }
    s.push('\n');
    s.push_str(AGG_FUNCS);
    s.push_str(after);
    s.push_str("LIST.\n");
    let out = run(&s);
    let expected = trim_lines(if columnwise {
        include_str!("fixtures/aggregate_columnwise.csv")
    } else {
        include_str!("fixtures/aggregate_itemwise.csv")
    });
    let got = last_list(&out);
    assert_eq!(
        got, expected,
        "AGGREGATE {outfile} presorted={presorted} columnwise={columnwise}"
    );
    out
}

#[test]
fn check_aggregate_active_file() {
    for presorted in [false, true] {
        for columnwise in [false, true] {
            let out = check_aggregate("OUTFILE=*", presorted, columnwise, "");
            // PSPP warns once per out-of-order FIN/FOUT/PIN/POUT pair, with
            // the span of the arguments.
            assert_eq!(out.matches("are out of order").count(), 4, "{out}");
        }
    }
}

#[test]
fn check_aggregate_dataset_and_external_file() {
    for presorted in [false, true] {
        for columnwise in [false, true] {
            check_aggregate(
                "outfile=aggregate",
                presorted,
                columnwise,
                "DATASET ACTIVATE aggregate.\n",
            );
        }
    }
    let dir = std::env::temp_dir().join(format!("stubhead-agg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path: PathBuf = dir.join("aggregate.sys");
    let quoted = format!("OUTFILE='{}'", path.display());
    check_aggregate(
        &quoted,
        false,
        false,
        &format!("GET FILE='{}'.\n", path.display()),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn out_of_order_warning_has_pspp_span() {
    let out = check_aggregate("OUTFILE=*", false, false, "");
    assert!(
        out.contains(
            "warning: AGGREGATE: The value arguments passed to the FOUT function are out of order."
        ) && out.contains("   |                            ^~~~"),
        "{out}"
    );
}

#[test]
fn addvariables_matches_pspp() {
    let out = run("data list notable list /x * cn * y *.
begin data.
1 1 2
3 2 3
3 3 4
5 4 6
7 5 8
7 6 9
7 7 20
9 8 11
end data.

aggregate outfile=* mode=addvariables
	/break = x
	/sum = sum(y)
	/mean = mean (y)
	/median = median (y).

list.
");
    assert_eq!(
        last_list(&out),
        "Table: Data List
x,cn,y,sum,mean,median
1.00,1.00,2.00,2.00,2.00,2.00
3.00,2.00,3.00,7.00,3.50,3.50
3.00,3.00,4.00,7.00,3.50,3.50
5.00,4.00,6.00,6.00,6.00,6.00
7.00,5.00,8.00,37.00,12.33,9.00
7.00,6.00,9.00,37.00,12.33,9.00
7.00,7.00,20.00,37.00,12.33,9.00
9.00,8.00,11.00,11.00,11.00,11.00"
    );
}

#[test]
fn max_keeps_source_format_and_sorts_string_breaks() {
    let out = run("DATA LIST LIST /X (F8.2) Y (a25).

BEGIN DATA.
87.50 foo
87.34 bar
1 bar
END DATA.

AGGREGATE OUTFILE=* /BREAK=y /X=MAX(x).
LIST /x y.
");
    assert_eq!(
        last_list(&out),
        "Table: Data List\nX,Y\n87.34,bar\n87.50,foo"
    );
}

#[test]
fn labels_multiple_targets_and_descending_breaks() {
    let out = run("DATA LIST LIST /g x y.
BEGIN DATA.
1 2 10
1 4 30
2 6 50
END DATA.
AGGREGATE OUTFILE=* /BREAK=g (D) /mx 'Mean of x' my = MEAN(x y) /p = PGT(x, 3).
DISPLAY LABELS.
LIST.
");
    assert_eq!(
        last_list(&out),
        "Table: Data List\ng,mx,my,p\n2.00,6.00,50.00,100.0\n1.00,3.00,20.00,50.0"
    );
    assert!(out.contains("Mean of x"), "{out}");
}

#[test]
fn aggregate_errors_instead_of_doing_nothing() {
    let data = "DATA LIST LIST /g x.\nBEGIN DATA.\n1 2\nEND DATA.\n";
    for (tail, want) in [
        (
            "AGGREGATE OUTFILE=* /BREAK=g /m=BOGUSFN(x).",
            "Unknown aggregation function BOGUSFN",
        ),
        (
            "AGGREGATE OUTFILE=* /BREAK=g /a b = MEAN(x).",
            "does not match number of target variables",
        ),
        (
            "AGGREGATE OUTFILE=* /BREAK=g /p = PGT(x).",
            "Missing argument 1 to PGT",
        ),
        (
            "AGGREGATE OUTFILE=* /BREAK=g /p = PGT(x, 'a').",
            "must be of same type",
        ),
        ("AGGREGATE OUTFILE=* /BREAK=nosuch /n = N.", "nosuch"),
        (
            "AGGREGATE OUTFILE=* /MISSING=BOGUS /BREAK=g /n = N.",
            "COLUMNWISE",
        ),
        (
            "AGGREGATE OUTFILE=* /BREAK=g /g = N.",
            "duplicates the name of a break variable",
        ),
        (
            "AGGREGATE /BREAK=g /x = N.",
            "duplicates the name of a variable in the active file",
        ),
        (
            "AGGREGATE /BREAK=g /y = N /y = N.",
            "Duplicate target variable name y",
        ),
    ] {
        let err = run_err(&format!("{data}{tail}"));
        assert!(err.contains(want), "{tail}: {err}");
    }
}

#[test]
fn list_selected_cases_matches_pspp() {
    let data = "DATA LIST NOTABLE/x0 to x9 1-10.
BEGIN DATA.
7675324663
8886930894
4926115079
8198488920
4527778987
2399619670
1667799691
1623914684
3681393233
6418731145
2284534083
6617637452
9865713582
1163234537
9981663637
6821567746
0952774952
1641790193
3763182871
2046820753
7970620091
4841176017
6949973797
1396285996
0700489524
END DATA.
";
    let head = "Table: Data List\nx0,x1,x2,x3,x4,x5,x6,x7,x8,x9";
    for (cmd, rows) in [
        (
            "LIST /CASES=FROM 6 TO 20 BY 5.",
            "2,3,9,9,6,1,9,6,7,0\n2,2,8,4,5,3,4,0,8,3\n6,8,2,1,5,6,7,7,4,6",
        ),
        (
            "LIST /CASES=4.",
            "7,6,7,5,3,2,4,6,6,3\n8,8,8,6,9,3,0,8,9,4\n4,9,2,6,1,1,5,0,7,9\n8,1,9,8,4,8,8,9,2,0",
        ),
        (
            "LIST /CASES=BY 10.",
            "7,6,7,5,3,2,4,6,6,3\n2,2,8,4,5,3,4,0,8,3\n7,9,7,0,6,2,0,0,9,1",
        ),
        ("LIST /CASES=FROM 25.", "0,7,0,0,4,8,9,5,2,4"),
        ("LIST VAR=x0 TO x9 /CAS=FROM 25.", "0,7,0,0,4,8,9,5,2,4"),
    ] {
        let out = run(&format!("{data}{cmd}\n"));
        assert_eq!(last_list(&out), format!("{head}\n{rows}"), "{cmd}");
    }
    let out = run(&format!("{data}LIST /CASES=FROM 26.\n"));
    assert_eq!(last_list(&out), head);
}

#[test]
fn list_numbered_cases_count_from_from_in_steps_of_by() {
    let out = run("DATA LIST LIST NOTABLE /a.
BEGIN DATA.
18
19
20
21
22
23
24
25
26
END DATA.
LIST/FORMAT NUMBERED/CASES FROM 2 TO 9 BY 2.
");
    assert_eq!(
        last_list(&out),
        "Table: Data List\nCase Number,a\n2,19.00\n4,21.00\n6,23.00\n8,25.00"
    );
}

#[test]
fn list_refuses_unknown_words_and_bad_ranges() {
    let data = "DATA LIST LIST NOTABLE /x.\nBEGIN DATA.\n1\nEND DATA.\n";
    for (tail, want) in [
        ("LIST VARIABLES=x /BOGUS.", "BOGUS is not a variable name"),
        ("LIST FORMAT=BOGUS.", "expecting NUMBERED or UNNUMBERED"),
        ("LIST CASES=FROM 5 TO 4.", "integer 5 or greater for TO"),
        ("LIST CASES=BY 0.", "positive integer"),
    ] {
        let err = run_err(&format!("{data}{tail}"));
        assert!(err.contains(want), "{tail}: {err}");
    }
}

#[test]
fn fixed_data_list_file_has_no_phantom_last_case() {
    let dir = std::env::temp_dir().join(format!("stubhead-dl-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("d.txt");
    std::fs::write(&path, "12\n34\n").unwrap();
    let out = run(&format!(
        "DATA LIST NOTABLE FILE='{}' /a 1 b 2.\nLIST.\n",
        path.display()
    ));
    assert_eq!(last_list(&out), "Table: Data List\na,b\n1,2\n3,4");
    // A blank line inside the file is still a (blank) record.
    std::fs::write(&path, "12\n\n34").unwrap();
    let out = run(&format!(
        "DATA LIST NOTABLE FILE='{}' /a 1 b 2.\nLIST.\n",
        path.display()
    ));
    assert_eq!(last_list(&out), "Table: Data List\na,b\n1,2\n.,.\n3,4");
    let _ = std::fs::remove_dir_all(&dir);
}
