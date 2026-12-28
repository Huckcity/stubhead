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
            "GET DATA /TYPE=XLS /FILE='x.xls' /SHEET=NAME 'S'",
            "Save the workbook as .xlsx",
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
            &format!("SAVE TRANSLATE OUTFILE='{csv}' /TYPE=XLS /VERSION=12"),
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
        ("/DATATYPEMIN PERCENTAGE=20 /VARIABLES=a AUTO", "above 50"),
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

/// What the SPSS Text Wizard has pasted since version 24.
#[test]
fn auto_formats_come_from_the_data() {
    let dir = Dir::new("auto");
    let mut text = "\u{feff}7,2026-12-27,\"1,200.50\",café,27/12/2026\n".to_string();
    text.push_str("8,2026-12-28,900,\"a, b\",28/12/2026\n");
    let file = dir.write("t.csv", &text);
    let vars = "id AUTO d AUTO amt AUTO note AUTO uk AUTO";
    let out = run(&format!(
        "GET DATA /TYPE=TXT /FILE='{file}' /DELIMITERS=',' /QUALIFIER='\"'
  /LEADINGSPACES IGNORE=YES /DATATYPEMIN PERCENTAGE=95.0 /VARIABLES={vars}. LIST."
    ));
    assert_eq!(
        last_list(&out),
        "id,d,amt,note,uk\n7,2026/12/27,\"1,200.50\",café,27.12.2026\n8,2026/12/28,900.00,\"a, b\",28.12.2026"
    );
    let fixed = dir.write("f.txt", "001ab 1.5\n002cd22.5\n003ef   .\n");
    let out = run(&format!(
        "GET DATA /TYPE=TXT /FILE='{fixed}' /ARRANGEMENT=FIXED /VARIABLES=n 0-2 AUTO s 3-4 AUTO x 5-8 AUTO. LIST."
    ));
    assert_eq!(last_list(&out), "n,s,x\n1,ab,1.5\n2,cd,22.5\n3,ef,.");
    let e = run_err(
        "GET DATA /TYPE=TXT /FILE=INLINE /VARIABLES=a AUTO. BEGIN DATA\n1\nEND DATA. LIST.",
    );
    assert!(e.contains("AUTO needs a file"), "{e}");
}

/// Month 25 used to be counted on into the following years.
#[test]
fn a_date_that_does_not_exist_is_missing() {
    let out = run("DATA LIST LIST NOTABLE /d (ADATE10).
BEGIN DATA
12/25/2026
25/12/2026
END DATA.
LIST.");
    assert_eq!(last_list(&out), "d\n12/25/2026\n.");
}

/// PCT adds a percent sign; it doesn't multiply. 45% used to print *****.
#[test]
fn a_percentage_prints_as_it_was_typed() {
    let out = run("DATA LIST LIST NOTABLE /p (PCT5.0) q (F8.2).
BEGIN DATA
45% 12.5
END DATA.
FORMATS q (PCT8.1).
LIST.");
    assert_eq!(last_list(&out), "p,q\n45%,12.5%");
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

/// The data are read at the first command that needs them. Until 28 Dec 2026 a
/// FORMATS in between changed how they were read, and swapped day and month.
#[test]
fn formats_after_reading_only_changes_the_display() {
    let dir = Dir::new("formats");
    let file = dir.write("g.csv", "id;d;m\n1;05/04/2026;1,234.5\n");
    let out = run(&format!(
        "GET DATA /TYPE=TXT /FILE='{file}' /DELIMITERS=';' /FIRSTCASE=2
  /VARIABLES=id F1 d EDATE10 m COMMA8.1.
FORMATS d (DATE11) m (F8.2). LIST."
    ));
    assert_eq!(last_list(&out), "id,d,m\n1,05-APR-2026,1234.50");
    let out = run("DATA LIST LIST(' ') NOTABLE /d (ADATE10) m (COMMA8.1).
BEGIN DATA
05/04/2026 2,000
END DATA.
FORMATS d (EDATE10) m (F8.1). LIST.");
    assert_eq!(last_list(&out), "d,m\n04.05.2026,2000.0");
}

#[test]
fn values_that_do_not_fit_their_format_are_counted() {
    let out = run("DATA LIST LIST NOTABLE /n (F8) d (EDATE10).
BEGIN DATA
12 31/12/65
n/a 12/31/1965
. 1/1/2026
x 5/5/2026
END DATA.
LIST.");
    assert_eq!(
        last_list(&out),
        "n,d\n12,31.12.1965\n.,.\n.,01.01.2026\n.,05.05.2026"
    );
    assert!(
        out.contains("2 value(s) of n aren't valid as format F and were read as system-missing. The first is `n/a'."),
        "{out}"
    );
    assert!(
        out.contains("1 value(s) of d aren't valid as format EDATE"),
        "{out}"
    );
}

/// Dropping it, as we did until 28 Dec 2026, changes the number of cases.
#[test]
fn a_blank_line_in_a_file_is_a_case() {
    let dir = Dir::new("blank");
    let file = dir.write("b.csv", "1,a\n\n3,c\n");
    let vars = "a F1 b A1";
    for script in [
        format!("GET DATA /TYPE=TXT /FILE='{file}' /DELIMITERS=',' /VARIABLES={vars}. LIST."),
        format!("DATA LIST LIST NOTABLE FILE='{file}' /a (F1) b (A1). LIST."),
    ] {
        assert_eq!(last_list(&run(&script)), "a,b\n1,a\n.,\n3,c", "{script}");
    }
}
