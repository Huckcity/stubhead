//! MATCH FILES, ADD FILES, UPDATE and the DATASET commands.
//!
//! Until 25 Dec 2026 ADD FILES and UPDATE did nothing, /TABLE added the
//! lookup file's unmatched rows as cases, /DROP /RENAME /IN /FIRST /LAST were
//! skipped, dataset names could not be merged and DATASET ACTIVATE overwrote
//! the active dataset, all without an error.
//!
//! Expected tables marked PSPP are its own Autotest output
//! (`match-files.at`, `add-files.at`, `update.at`, `dataset.at`), with the
//! m4 macros expanded by hand.

use std::path::PathBuf;

use stubhead_core::{Dataset, FileAccess, Session};

const A: &str = "1aB\n8aM\n3aE\n5aG\n0aA\n5aH\n6aI\n7aJ\n2aD\n7aK\n1aC\n7aL\n4aF";
const B: &str = "1bN\n3bO\n4bP\n6bQ\n7bR\n9bS";

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("stubhead-combine-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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
    let at = out
        .rfind(HEAD)
        .unwrap_or_else(|| panic!("no LIST in:\n{out}"));
    let rest = &out[at + HEAD.len()..];
    trim(&rest[..rest.find("\n\n").unwrap_or(rest.len())])
}

fn trim(s: &str) -> String {
    let lines: Vec<&str> = s.trim_end().lines().map(str::trim_end).collect();
    lines.join("\n")
}

fn inline(data: &str) -> String {
    format!("DATA LIST NOTABLE /a b c 1-3 (A).\nBEGIN DATA\n{data}\nEND DATA.\n")
}

/// PSPP's three layouts (sav+sav, sav+active, active+sav) plus two named
/// datasets. `cmd` has `{1}` and `{2}` where the files go.
fn each_layout(tag: &str, b: &str, cmd: &str, want: &str) {
    let dir = Dir::new(tag);
    let (pa, pb) = (dir.path("a.sav"), dir.path("b.sav"));
    let save = |data: &str, p: &str| format!("{}SAVE OUTFILE='{p}'.\n", inline(data));
    let both = format!("{}{}NEW FILE.\n", save(A, &pa), save(b, &pb));
    let layouts = [
        (both.clone(), format!("'{pa}'"), format!("'{pb}'")),
        (
            format!("{both}{}", inline(b)),
            format!("'{pa}'"),
            "*".into(),
        ),
        (
            format!("{both}{}", inline(A)),
            "*".into(),
            format!("'{pb}'"),
        ),
        (
            format!(
                "{}DATASET NAME one.\n{}DATASET NAME two.\n",
                inline(A),
                inline(b)
            ),
            "one".into(),
            "two".into(),
        ),
    ];
    for (prep, one, two) in layouts {
        let script = format!(
            "{prep}{}\nLIST.\n",
            cmd.replace("{1}", &one).replace("{2}", &two)
        );
        assert_eq!(last_list(&run(&script)), want, "\n{script}");
    }
}

#[test]
fn match_files_pspp() {
    let tail = "/in=inb /rename c=d\n /BY a /FIRST=first /LAST=last.";
    each_layout(
        "match-file",
        B,
        &format!("MATCH FILES FILE={{1}} /IN=ina /SORT /file={{2}} {tail}"),
        "a,b,c,d,ina,inb,first,last\n0,a,A,,1,0,1,1\n1,a,B,N,1,1,1,0\n1,a,C,,1,0,0,1\n2,a,D,,1,0,1,1\n3,a,E,O,1,1,1,1\n4,a,F,P,1,1,1,1\n5,a,G,,1,0,1,0\n5,a,H,,1,0,0,1\n6,a,I,Q,1,1,1,1\n7,a,J,R,1,1,1,0\n7,a,K,,1,0,0,0\n7,a,L,,1,0,0,1\n8,a,M,,1,0,1,1\n9,b,,S,0,1,1,1",
    );
    each_layout(
        "match-table",
        B,
        &format!("MATCH FILES FILE={{1}} /IN=ina /SORT /table={{2}} {tail}"),
        "a,b,c,d,ina,inb,first,last\n0,a,A,,1,0,1,1\n1,a,B,N,1,1,1,0\n1,a,C,N,1,1,0,1\n2,a,D,,1,0,1,1\n3,a,E,O,1,1,1,1\n4,a,F,P,1,1,1,1\n5,a,G,,1,0,1,0\n5,a,H,,1,0,0,1\n6,a,I,Q,1,1,1,1\n7,a,J,R,1,1,1,0\n7,a,K,R,1,1,0,0\n7,a,L,R,1,1,0,1\n8,a,M,,1,0,1,1",
    );
    each_layout(
        "match-parallel",
        B,
        "MATCH FILES FILE={1} /FILE={2} /RENAME (a b c=d e f).",
        "a,b,c,d,e,f\n1,a,B,1,b,N\n8,a,M,3,b,O\n3,a,E,4,b,P\n5,a,G,6,b,Q\n0,a,A,7,b,R\n5,a,H,9,b,S\n6,a,I,,,\n7,a,J,,,\n2,a,D,,,\n7,a,K,,,\n1,a,C,,,\n7,a,L,,,\n4,a,F,,,",
    );
}

#[test]
fn add_files_pspp() {
    each_layout(
        "add-by",
        B,
        "ADD FILES FILE={1} /IN=InA /SORT /FILE={2} /IN=InB /RENAME c=d /BY a /FIRST=first /LAST=last.",
        "a,b,c,d,InA,InB,first,last\n0,a,A,,1,0,1,1\n1,a,B,,1,0,1,0\n1,a,C,,1,0,0,0\n1,b,,N,0,1,0,1\n2,a,D,,1,0,1,1\n3,a,E,,1,0,1,0\n3,b,,O,0,1,0,1\n4,a,F,,1,0,1,0\n4,b,,P,0,1,0,1\n5,a,G,,1,0,1,0\n5,a,H,,1,0,0,1\n6,a,I,,1,0,1,0\n6,b,,Q,0,1,0,1\n7,a,J,,1,0,1,0\n7,a,K,,1,0,0,0\n7,a,L,,1,0,0,0\n7,b,,R,0,1,0,1\n8,a,M,,1,0,1,1\n9,b,,S,0,1,1,1",
    );
    each_layout(
        "add-append",
        B,
        "ADD FILES FILE={1} /IN=InA /FILE={2} /IN=InB /RENAME c=d.",
        "a,b,c,d,InA,InB\n1,a,B,,1,0\n8,a,M,,1,0\n3,a,E,,1,0\n5,a,G,,1,0\n0,a,A,,1,0\n5,a,H,,1,0\n6,a,I,,1,0\n7,a,J,,1,0\n2,a,D,,1,0\n7,a,K,,1,0\n1,a,C,,1,0\n7,a,L,,1,0\n4,a,F,,1,0\n1,b,,N,0,1\n3,b,,O,0,1\n4,b,,P,0,1\n6,b,,Q,0,1\n7,b,,R,0,1\n9,b,,S,0,1",
    );
}

#[test]
fn update_pspp() {
    let cmd = "UPDATE FILE={1} /IN=InA /SORT /FILE={2} /IN=InB /RENAME c=d /BY a.";
    // Case 3 of the transactions has a blank b, which must not overwrite.
    let b = "1bN\n3 O\n4bP\n6bQ\n7bR\n9bS";
    each_layout(
        "update",
        b,
        cmd,
        "a,b,c,d,InA,InB\n0,a,A,,1,0\n1,b,B,N,1,1\n1,a,C,,1,0\n2,a,D,,1,0\n3,a,E,O,1,1\n4,b,F,P,1,1\n5,a,G,,1,0\n5,a,H,,1,0\n6,b,I,Q,1,1\n7,b,J,R,1,1\n7,a,K,,1,0\n7,a,L,,1,0\n8,a,M,,1,0\n9,b,,S,0,1",
    );
    let out = run(&format!(
        "{}DATASET NAME one.\n{}DATASET NAME two.\n{}",
        inline(A),
        inline(b),
        cmd.replace("{1}", "one").replace("{2}", "two")
    ));
    assert!(
        out.contains("UPDATE: Encountered 3 sets of duplicate cases in the master file."),
        "{out}"
    );
}

const NUM: &str = "DATA LIST LIST NOTABLE /id q (F3 F3).\nBEGIN DATA\n2 5\n10 6\n3 7\nEND DATA.\nSORT CASES BY id.\nDATASET NAME resp.\nDATA LIST LIST NOTABLE /id wt (F3 F3).\nBEGIN DATA\n2 15\n3 5\n99 7\nEND DATA.\nDATASET NAME look.\n";

#[test]
fn a_lookup_table_adds_no_cases_and_numbers_sort_as_numbers() {
    let out = run(&format!(
        "{NUM}MATCH FILES /FILE=resp /TABLE=look /BY id.\nLIST."
    ));
    assert_eq!(last_list(&out), "id,q,wt\n2,5,15\n3,7,5\n10,6,.");
}

#[test]
fn string_widths_and_dropped_clashes() {
    // PSPP "MATCH FILES with different string widths".
    let two = "DATA LIST LIST NOTABLE/x (F8.2) name (A6).\nBEGIN DATA.\n7,al\n8,brad\n9,carl\nEND DATA.\nDATASET NAME x.\nDATA LIST LIST NOTABLE/name (A7) y.\nBEGIN DATA.\nal,1\ncarl,2\ndan,3\nEND DATA.\n";
    let out = run(&format!(
        "{two}MATCH FILES/FILE=*/FILE=x/BY name.\nLIST/name x y."
    ));
    assert_eq!(
        last_list(&out),
        "name,x,y\nal,7.00,1.00\nbrad,8.00,.\ncarl,9.00,2.00\ndan,.  ,3.00"
    );
    let err = run_err(&format!("{two}MATCH FILES/FILE=x/FILE=*/RENAME(name=x)."));
    assert!(
        err.contains("x has different types in different files"),
        "{err}"
    );
    run(&format!(
        "{two}MATCH FILES/FILE=x/FILE=*/RENAME(name=x)/DROP=x.\nLIST."
    ));
}

#[test]
fn one_file_with_drop_and_keep() {
    let out = run(&format!("{NUM}MATCH FILES FILE=resp /DROP=q.\nLIST."));
    assert_eq!(last_list(&out), "id\n2\n3\n10");
    let out = run(&format!("{NUM}ADD FILES FILE=resp /KEEP=q id.\nLIST."));
    assert_eq!(last_list(&out), "q,id\n5,2\n7,3\n6,10");
}

#[test]
fn labels_and_missing_values_come_from_the_first_file_that_has_them() {
    let out = run(&format!(
        "{NUM}VARIABLE LABELS id 'Respondent'.\nMISSING VALUES wt (5).\nMATCH FILES FILE=resp /TABLE=* /BY id.\nDISPLAY DICTIONARY.\nCOMPUTE m = MISSING(wt).\nFORMATS m (F1).\nLIST."
    ));
    assert!(out.contains("Respondent"), "{out}");
    assert_eq!(last_list(&out), "id,q,wt,m\n2,5,15,0\n3,7,5,1\n10,6,.,1");
}

#[test]
fn weight_survives_only_when_every_file_has_it() {
    let weighted = format!("{NUM}WEIGHT BY wt.\n");
    let out = run(&format!(
        "{weighted}ADD FILES FILE=* /FILE=resp.\nSHOW WEIGHT."
    ));
    assert!(!out.contains("weighted by"), "{out}");
}

#[test]
fn refusals() {
    let cases = [
        (
            "MATCH FILES /FILE=resp /TABLE=look.",
            "BY is required when TABLE",
        ),
        (
            "MATCH FILES /FILE=resp /FILE=look /BY q.",
            "File look lacks BY variable q",
        ),
        ("MATCH FILES /TABLE=look /BY id.", "At least one FILE"),
        (
            "MATCH FILES /FILE=resp /FILE=nosuch /BY id.",
            "no dataset or file handle named nosuch",
        ),
        ("MATCH FILES /FILE=resp /FILE=look /BY id /BOGUS.", "BOGUS"),
        (
            "MATCH FILES /FILE=resp /FILE=look /BY id /DROP=ALL.",
            "Cannot DROP all",
        ),
        (
            "MATCH FILES /FILE=resp /IN=q /FILE=look /BY id.",
            "duplicates an existing variable",
        ),
        (
            "MATCH FILES /FILE=resp /IN=z /IN=y /FILE=look /BY id.",
            "Multiple IN",
        ),
        (
            "MATCH FILES /FILE=resp /FILE=look /FIRST=f.",
            "BY is required when FIRST",
        ),
        (
            "MATCH FILES /FILE=resp /FILE=look /BY id /DROP=nope.",
            "nope",
        ),
        ("MATCH FILES /BY id.", "expecting FILE or TABLE"),
        ("UPDATE /FILE=resp /FILE=look.", "Required subcommand BY"),
        (
            "UPDATE /FILE=resp /TABLE=look /BY id.",
            "TABLE must come before",
        ),
        (
            "ADD FILES /FILE=resp /FILE=look /BY id /FILE=resp.",
            "FILE must come before",
        ),
        ("ADD NONSENSE.", "expecting FILES"),
        ("TEMPORARY.\nADD FILES /FILE=* /FILE=resp.", "TEMPORARY"),
        (
            "SORT CASES BY id (D).\nMATCH FILES /FILE=* /FILE=resp /BY id.",
            "File * is not sorted on the BY variables (case 2",
        ),
        (
            "ADD FILES /FILE=look /FILE=look /BY id.\nMATCH FILES /FILE=resp /TABLE=* /BY id.",
            "TABLE * has more than one case for the same BY values",
        ),
        ("DATASET ACTIVATE nosuch.", "no dataset named nosuch"),
        ("DATASET CLOSE nosuch.", "no dataset named nosuch"),
        ("DATASET BOGUS x.", "BOGUS"),
    ];
    for (cmd, want) in cases {
        let err = run_err(&format!("{NUM}{cmd}"));
        assert!(err.contains(want), "{cmd}: {err}");
    }
}

#[test]
fn repeated_keys_in_two_files_warn() {
    let out = run(&format!(
        "{NUM}ADD FILES /FILE=look /FILE=look /BY id.\nMATCH FILES /FILE=* /FILE=resp /BY id.\nLIST."
    ));
    assert!(
        out.contains("do not identify single cases for 2 keys"),
        "{out}"
    );
    let lookup = run(&format!(
        "{NUM}ADD FILES /FILE=look /FILE=look /BY id.\nMATCH FILES /FILE=* /TABLE=resp /BY id.\nLIST."
    ));
    assert!(!lookup.contains("warning"), "{lookup}");
}

#[test]
fn system_missing_sorts_first() {
    let out = run(
        "DATA LIST LIST NOTABLE /x (F3).\nBEGIN DATA\n2\n.\n1\nEND DATA.\nSORT CASES BY x.\nLIST.",
    );
    assert_eq!(last_list(&out), "x\n.\n1\n2");
}

#[test]
fn activating_a_dataset_keeps_the_others() {
    let out = run(&format!(
        "{NUM}DATASET ACTIVATE resp.\nCOMPUTE q = q + 1.\nDATASET ACTIVATE look.\nLIST.\nDATASET ACTIVATE resp."
    ));
    assert_eq!(last_list(&out), "id,wt\n2,15\n3,5\n99,7");
    let out = run(&format!(
        "{NUM}DATASET ACTIVATE resp.\nCOMPUTE q = q + 1.\nDATASET ACTIVATE look.\nDATASET ACTIVATE resp.\nLIST."
    ));
    assert_eq!(last_list(&out), "id,q\n2,6\n3,8\n10,7");
    // A merge of named files leaves both of them open.
    let out = run(&format!(
        "{NUM}ADD FILES /FILE=resp /FILE=look.\nDATASET NAME all.\nDATASET ACTIVATE look.\nLIST.\nDATASET DISPLAY."
    ));
    assert_eq!(last_list(&out), "id,wt\n2,15\n3,5\n99,7");
    assert!(
        out.contains("Table: Datasets\nall\nlook (active dataset)\nresp"),
        "{out}"
    );
}

#[test]
fn dataset_name_close_and_declare_pspp() {
    let shown = |script: &str| {
        let out = run(script);
        let at = out
            .rfind("Table: Datasets\n")
            .expect("DATASET DISPLAY table");
        trim(&out[at + "Table: Datasets\n".len()..])
    };
    let three = "DATASET NAME a.\nDATASET DECLARE b.\nDATASET DECLARE c.\n";
    assert_eq!(
        shown(&format!("{three}DATASET DISPLAY.")),
        "a (active dataset)\nb\nc"
    );
    assert_eq!(
        shown(&format!(
            "{three}DATASET NAME b.\nDATASET NAME c.\nDATASET DISPLAY."
        )),
        "c (active dataset)"
    );
    assert_eq!(
        shown(&format!("{three}DATASET CLOSE ALL.\nDATASET DISPLAY.")),
        "unnamed dataset (active dataset)"
    );
    assert_eq!(
        shown("DATASET DECLARE x.\nDATASET ACTIVATE x.\nDATASET DISPLAY."),
        "x (active dataset)"
    );
}

#[test]
fn hosted_policy_still_refuses_other_files() {
    let mut session = Session::new(Dataset::default());
    session.file_access = FileAccess::denied("only the dataset");
    let script = format!("{NUM}MATCH FILES /FILE=* /FILE='/etc/hostname' /BY id.");
    let err = stubhead_syntax::run(&mut session, &script)
        .unwrap_err()
        .to_string();
    assert!(err.contains("cannot read /etc/hostname"), "{err}");
}
