//! GET, GET DATA, IMPORT, SAVE and EXPORT.
//!
//! Until 26 Dec 2026 GET FILE ignored /KEEP, /DROP and /RENAME. GET DATA of
//! an unsupported type, GET TRANSLATE and GET STATA left the old data active,
//! `/DELIMITERS="\t"` split on backslashes and the letter t, and SAVE
//! TRANSLATE wrote an SPSS file whatever /TYPE said. All of it exited 0.
//! Tables marked PSPP are its own Autotest output (`get-data-txt.at`).

use std::path::PathBuf;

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

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("stubhead-files-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }
    fn write(&self, name: &str, text: &str) -> String {
        std::fs::write(self.0.join(name), text).unwrap();
        self.path(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const ABC: &str = "DATA LIST LIST NOTABLE /a b c (F2).
BEGIN DATA.
1 2 3
4 5 6
END DATA.
";

#[test]
fn get_and_import_apply_keep_drop_and_rename_in_order() {
    let dir = Dir::new("trim");
    let (sav, por) = (dir.path("x.sav"), dir.path("x.por"));
    run(&format!(
        "{ABC}SAVE OUTFILE='{sav}'. EXPORT OUTFILE='{por}'."
    ));
    for get in [format!("GET FILE='{sav}'"), format!("IMPORT FILE='{por}'")] {
        let list = |subs: &str| last_list(&run(&format!("{get} {subs}. LIST.")));
        assert_eq!(list("/KEEP=c a").to_lowercase(), "c,a\n3,1\n6,4");
        assert_eq!(list("/DROP=a b").to_lowercase(), "c\n3\n6");
        assert_eq!(list("/RENAME=(a b=x y) /KEEP=y").to_lowercase(), "y\n2\n5");
        for (subs, want) in [
            ("/DROP=ALL", "Cannot DROP all"),
            ("/KEEP=nosuch", "nosuch"),
            ("/KEP=a", "at `KEP'"),
            ("/KEEP=a 'b'", "Syntax error"),
        ] {
            let e = run_err(&format!("{get} {subs}. LIST."));
            assert!(e.contains(want), "{get} {subs}: {e}");
        }
    }
}

#[test]
fn export_and_save_shape_the_file() {
    let dir = Dir::new("shape");
    for (write, read) in [("EXPORT", "IMPORT"), ("SAVE", "GET")] {
        let file = dir.path(write);
        run(&format!(
            "{ABC}{write} OUTFILE='{file}' /RENAME=(a=x) /DROP=b."
        ));
        let out = run(&format!("{read} FILE='{file}'. LIST."));
        assert_eq!(last_list(&out).to_lowercase(), "x,c\n1,3\n4,6");
        let e = run_err(&format!("{ABC}{write} OUTFILE='{file}' /KEP=a."));
        assert!(e.contains("at `KEP'"), "{e}");
    }
}

#[test]
fn a_file_type_we_cannot_read_or_write_stops_the_job() {
    let dir = Dir::new("types");
    let csv = dir.path("o.csv");
    for (cmd, want) in [
        (
            "GET DATA /TYPE=XLSX /FILE='x.xlsx' /SHEET=NAME 'S'",
            "(Excel) is not supported",
        ),
        (
            "GET DATA /TYPE=ODBC /CONNECT='x'",
            "/TYPE=ODBC is not supported",
        ),
        (
            "GET TRANSLATE FILE='x.csv' /TYPE=CSV",
            "GET TRANSLATE is not supported",
        ),
        ("GET STATA FILE='x.dta'", "GET STATA is not supported"),
        ("GET", "expecting FILE"),
        (
            &format!("SAVE TRANSLATE OUTFILE='{csv}' /TYPE=CSV"),
            "no file was written",
        ),
    ] {
        let e = run_err(&format!("{ABC}{cmd}. LIST."));
        assert!(e.contains(want), "{cmd}: {e}");
    }
    assert!(!std::path::Path::new(&csv).exists());
}

/// What the SPSS Text Wizard pastes for a tab-separated file.
#[test]
fn a_tab_delimited_file_with_doubled_quotes() {
    let dir = Dir::new("tab");
    let file = dir.write("t.tsv", "s\tn\tm\nat t\t1\t\n\"x \"\"y\"\" z\"\t\t3\n");
    let out = run(&format!(
        "GET DATA /TYPE=TXT /FILE='{file}' /ENCODING='UTF8' /DELCASE=LINE /DELIMITERS=\"\\t\"
  /QUALIFIER='\"' /ARRANGEMENT=DELIMITED /FIRSTCASE=2 /IMPORTCASE=ALL
  /VARIABLES=s A12 n F2 m F2.
LIST."
    ));
    assert_eq!(last_list(&out), "s,n,m\nat t,1,.\n\"x \"\"y\"\" z\",.,3");
}

/// PSPP "cars example": the same file, delimited by spaces and fixed.
#[test]
fn delimited_and_fixed_read_the_same_table() {
    let dir = Dir::new("cars");
    let file = dir.write(
        "cars.data",
        "model   year    type\nCivic   2002    Si\nAccord  1992    n/a\n",
    );
    let want = "model,year,type\nCivic,2002,Si\nAccord,1992,n/a";
    for rest in [
        "/DELIMITERS=' ' /FIRSTCASE=2 /VARIABLES=model A8 year F4 type A4",
        "/ARRANGEMENT=FIXED /FIRSTCASE=2 /VARIABLES=model 0-7 A year 8-15 F4 type 16-23 A",
        "/FIXCASE=1 /FIRSTCASE=2 /VARIABLES=/1 model 0-7 A year 8-15 F4 type 16-23 A",
    ] {
        let out = run(&format!("GET DATA /TYPE=TXT /FILE='{file}' {rest}. LIST."));
        assert_eq!(last_list(&out), want, "{rest}");
    }
}

/// PSPP "with FIRSTCASE": an empty line is one empty value.
#[test]
fn cases_that_span_lines_match_pspp() {
    let out = run(
        "get data /type=txt /file=inline /delimiters=', ' /delcase=variables 4
 /firstcase=2 /variables=A f7.2 B f7.2 C f7.2 D f7.2.
begin data.
# This record is ignored.
,1,2,3
,4,,5
6
7,

8 9
0,1,,,

,,,,

2

3
4
5
end data.
list.",
    );
    assert_eq!(
        last_list(&out),
        "A,B,C,D\n.  ,1.00,2.00,3.00\n.  ,4.00,.  ,5.00\n6.00,7.00,.  ,8.00\n9.00,.00,1.00,.\n\
         .  ,.  ,.  ,.\n.  ,.  ,.  ,2.00\n.  ,3.00,4.00,5.00"
    );
}

#[test]
fn get_data_txt_refuses_what_it_does_not_know() {
    let dir = Dir::new("refuse");
    let file = dir.write("t.csv", "1,2\n");
    for (rest, want) in [
        ("/VARIABELS=a F1", "expecting VARIABLES"),
        ("/DELIMITERS=','", "expecting VARIABLES"),
        ("/VARIABLES=a AUTO b AUTO /MAP", "AUTO is not supported"),
        ("/VARIABLES=a F1 a F1", "duplicate variable name"),
        ("/VARIABLES=a", "expecting a format"),
        ("/ARRANGEMENT=FIXED /VARIABLES=a F1", "expecting columns"),
        ("/ARRANGEMENT=FIXED /DELIMITERS=','", "mutually exclusive"),
        (
            "/ARRANGEMENT=FIXED /VARIABLES=/2 a 0-1 F",
            "Record 2 is past",
        ),
    ] {
        let e = run_err(&format!("GET DATA /TYPE=TXT /FILE='{file}' {rest}. LIST."));
        assert!(e.contains(want), "{rest}: {e}");
    }
}

#[test]
fn data_list_fixed_honours_skip_and_records() {
    let out = run("DATA LIST FIXED NOTABLE SKIP=1 RECORDS=2 /1 a 1-2 b 3-4.
BEGIN DATA
head
1122
not read
3344
not read
END DATA.
LIST.");
    assert_eq!(last_list(&out), "a,b\n11,22\n33,44");
}

/// `LIST` here used to be thrown away with the rest of the line.
#[test]
fn a_command_after_end_data_on_the_same_line_runs() {
    let out = run("DATA LIST LIST NOTABLE /s (A9).
BEGIN DATA.
end.data
end  data. LIST.
ECHO 'after'.");
    assert_eq!(last_list(&out), "s\nend.data");
    assert!(out.contains("after"), "{out}");
}
