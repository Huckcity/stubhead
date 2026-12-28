//! SAVE TRANSLATE to CSV and tab files, and ENCODING on text files.
//!
//! Tables marked PSPP are its own Autotest output (`save-translate.at`).

use std::path::PathBuf;

use stubhead_core::{Dataset, FileAccess, Session};

fn exec(script: &str) -> Result<String, String> {
    let mut session = Session::new(Dataset::default());
    session.file_access = FileAccess::Allowed;
    stubhead_syntax::run(&mut session, script).map_err(|e| e.to_string())?;
    Ok(stubhead_output::items_to_csv(&session.output))
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("stubhead-translate-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }
    /// Run `script` with `@` as this folder and return the bytes of `out.csv`.
    fn save(&self, script: &str) -> (Vec<u8>, String) {
        let _ = std::fs::remove_file(self.path("out.csv"));
        let script = script.replace('@', &format!("{}/", self.0.display()));
        let out = exec(&script).unwrap_or_else(|e| panic!("{e}\n{script}"));
        (std::fs::read(self.path("out.csv")).unwrap(), out)
    }
    fn text(&self, script: &str) -> String {
        String::from_utf8(self.save(script).0).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The data and dictionary of PSPP's PREPARE_SAVE_TRANSLATE_CSV.
fn pspp(options: &str) -> String {
    let tag: String = options
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let dir = Dir::new(&tag);
    std::fs::write(
        dir.path("data.txt"),
        "0 '1 9:30:05' 1/2/2003 \"25/8/1995 15:30:00\" \"'a,b,c'\",0
, '-0 5:17' 10/31/2010 \"9/4/2008 9:29:00\" \" xxx \",1
1.625,'0 12:00',,,xyzzy,1
",
    )
    .unwrap();
    dir.text(&format!(
        "SET DECIMAL=DOT.
DATA LIST LIST NOTABLE FILE='@data.txt'
    /number(F8.3) time(DTIME10) date(ADATE10) datetime(DATETIME20) string(A8) filter(F1.0).
MISSING VALUES number(0) time('0 12:00') string('xyzzy').
FILTER BY filter.
SAVE TRANSLATE OUTFILE='@out.csv' {options}."
    ))
}

#[test]
fn pspp_tables() {
    for (options, want) in [
        (
            "/TYPE=CSV",
            "0,33:30:05,01/02/2003,08/25/1995 15:30:00,\"'a,b,c'\",0
 ,-05:17:00,10/31/2010,04/09/2008 09:29:00, xxx,1
1.625,12:00:00, , ,xyzzy,1
",
        ),
        (
            "/TYPE=CSV /MISSING=RECODE /UNSELECTED=DELETE",
            " ,-05:17:00,10/31/2010,04/09/2008 09:29:00, xxx,1
1.625, , , ,,1
",
        ),
        (
            "/TYPE=CSV /FIELDNAMES /TEXTOPTIONS FORMAT=VARIABLE /UNSELECTED=RETAIN",
            "number,time,date,datetime,string,filter
.000,1 09:30:05,01/02/2003,25-AUG-1995 15:30:00,\"'a,b,c'\",0
 ,-0 05:17,10/31/2010,09-APR-2008 09:29:00, xxx,1
1.625,0 12:00:00, , ,xyzzy,1
",
        ),
        (
            "/TYPE=CSV /FIELDNAMES /TEXTOPTIONS DECIMAL=COMMA",
            "number;time;date;datetime;string;filter
0;33:30:05;01/02/2003;08/25/1995 15:30:00;'a,b,c';0
 ;-05:17:00;10/31/2010;04/09/2008 09:29:00; xxx;1
1,625;12:00:00; ; ;xyzzy;1
",
        ),
        (
            "/TYPE=CSV /FIELDNAMES /TEXTOPTIONS DELIMITER=':' QUALIFIER=\"'\"",
            "number:time:date:datetime:string:filter
0:'33:30:05':01/02/2003:'08/25/1995 15:30:00':'''a,b,c''':0
 :'-05:17:00':10/31/2010:'04/09/2008 09:29:00': xxx:1
1.625:'12:00:00': : :xyzzy:1
",
        ),
        (
            "/TYPE=CSV /FIELDNAMES /KEEP=time string /RENAME string='long name with spaces' /UNSELECTED=DELETE",
            "time,long name with spaces
-05:17:00, xxx
12:00:00,xyzzy
",
        ),
        (
            "/TYPE=CSV /FIELDNAMES /RENAME = number = \"this one\" time = \"that one\" date = \"which one?\"
             datetime = \"another variable replacement\" string=\"long name with spaces\" /UNSELECTED=DELETE",
            "this one,that one,which one?,another variable replacement,long name with spaces,filter
 ,-05:17:00,10/31/2010,04/09/2008 09:29:00, xxx,1
1.625,12:00:00, , ,xyzzy,1
",
        ),
        (
            "/TYPE=TAB /FIELDNAMES",
            "number\ttime\tdate\tdatetime\tstring\tfilter
0\t33:30:05\t01/02/2003\t08/25/1995 15:30:00\t'a,b,c'\t0
 \t-05:17:00\t10/31/2010\t04/09/2008 09:29:00\t xxx\t1
1.625\t12:00:00\t \t \txyzzy\t1
",
        ),
    ] {
        assert_eq!(pspp(options), want, "{options}");
    }
}

const SURVEY: &str = "DATA LIST LIST NOTABLE /q1 (F1) spend (F8.2) town (A20).
BEGIN DATA
1 0.1 'Cork'
2 1234567.5 'Dun \"Laoghaire\"'
9 100000 'Málaga'
END DATA.
VARIABLE LABELS q1 'Satisfied, overall?'.
VALUE LABELS q1 1 'Yes' 2 'No'.
MISSING VALUES q1 (9).
";

/// What SPSS pastes from File > Save As, with a map, labels and an accent.
#[test]
fn what_the_save_as_dialog_pastes() {
    let dir = Dir::new("paste");
    let (bytes, out) = dir.save(&format!(
        "{SURVEY}SAVE TRANSLATE OUTFILE='@out.csv'
  /TYPE=CSV
  /ENCODING='UTF8'
  /MAP
  /REPLACE
  /FIELDNAMES
  /CELLS=LABELS."
    ));
    assert!(bytes.starts_with(b"\xef\xbb\xbf"), "Excel needs the mark");
    assert_eq!(
        std::str::from_utf8(&bytes[3..]).unwrap(),
        "q1,spend,town\nYes,0.1,Cork\nNo,1234567.5,\"Dun \"\"Laoghaire\"\"\"\n9,100000,Málaga\n"
    );
    assert!(out.contains("Name in File,Variable\nq1,q1\n"), "{out}");
}

#[test]
fn labels_as_names_kept_order_and_no_change_to_the_active_data() {
    let dir = Dir::new("names");
    let (bytes, out) = dir.save(&format!(
        "{SURVEY}SAVE TRANSLATE OUTFILE='@out.csv' /TYPE=CSV /FIELDNAMES VALUE=LABELS
  /RENAME (q1 spend=spend q1) /KEEP=q1 spend /MISSING=RECODE. LIST."
    ));
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        "\"Satisfied, overall?\",q1\n1,0.1\n2,1234567.5\n ,100000\n"
    );
    assert!(out.contains("q1,spend,town\n"), "{out}");
}

#[test]
fn numbers_read_back_as_themselves() {
    let dir = Dir::new("numbers");
    let text = dir.text(
        "DATA LIST LIST NOTABLE /x (F20.10) d (DOLLAR12.2) t (TIME11.2) w (DATETIME23.2).
BEGIN DATA
0.1 1234.5 '10:00:05.25' '01-JAN-2026 23:59:59.75'
-3 -0.5 '00:00:00' '01-JAN-2026 00:00:00'
END DATA.
COMPUTE big = 1.5E+20.
COMPUTE sum = 0.1 + 0.2.
SAVE TRANSLATE OUTFILE='@out.csv' /TYPE=CSV.",
    );
    assert_eq!(
        text,
        "0.1,1234.5,10:00:05.25,01/01/2026 23:59:59.75,1.5E20,0.30000000000000004
-3,-0.5,00:00:00,01/01/2026 00:00:00,1.5E20,0.30000000000000004
"
    );
}

#[test]
fn an_existing_file_needs_replace() {
    let dir = Dir::new("replace");
    let csv = dir.path("have.csv");
    std::fs::write(&csv, "precious").unwrap();
    let job = |tail: &str| {
        exec(&format!(
            "{SURVEY}SAVE TRANSLATE OUTFILE='{csv}' /TYPE=CSV{tail}."
        ))
    };
    let e = job("").unwrap_err();
    assert!(e.contains("exists but REPLACE was not specified"), "{e}");
    assert_eq!(std::fs::read_to_string(&csv).unwrap(), "precious");
    job(" /REPLACE").unwrap();
    assert!(std::fs::read_to_string(&csv).unwrap().contains("Cork"));
}

/// From PSPP's "SAVE TRANSLATE syntax errors", plus IBM's rules.
#[test]
fn mistakes_stop_before_a_file_is_written() {
    let dir = Dir::new("mistakes");
    let csv = dir.path("no.csv");
    for (options, want) in [
        ("/OUTFILE='x'", "OUTFILE may only be specified once"),
        ("/TYPE=CSV /TYPE=TAB", "TYPE may only be specified once"),
        ("/TYPE=BOGUS", "expecting CSV or TAB"),
        ("/TYPE=XLS /VERSION=12", "/TYPE=XLS is not supported yet"),
        ("", "Required subcommand TYPE"),
        ("/TYPE=CSV /MISSING=X", "expecting IGNORE or RECODE"),
        ("/TYPE=CSV /CELLS=X", "expecting VALUES or LABELS"),
        (
            "/TYPE=CSV /TEXTOPTIONS DELIMITER='ab'",
            "DELIMITER string must contain exactly one",
        ),
        (
            "/TYPE=CSV /TEXTOPTIONS DELIMITER='.'",
            "three different characters",
        ),
        ("/TYPE=CSV /TEXTOPTIONS DECIMAL=X", "expecting DOT or COMMA"),
        ("/TYPE=CSV /TEXTOPTIONS BOGUS", "expecting `/'"),
        ("/TYPE=CSV /BOGUS", "at `BOGUS'"),
        ("/TYPE=CSV /RENAME q1", "expecting `='"),
        ("/TYPE=CSV /RENAME q1=", "expecting variable name"),
        (
            "/TYPE=CSV /RENAME (q1=a b)",
            "counts do not match: 1 old, 2 new",
        ),
        ("/TYPE=CSV /RENAME q1=town", "duplicates variable name town"),
        ("/TYPE=CSV /DROP=ALL", "Cannot DROP all"),
        ("/TYPE=CSV /KEEP=nosuch", "unknown variable nosuch"),
        (
            "/TYPE=CSV /ENCODING='xyzzy'",
            "ENCODING='xyzzy' is not supported",
        ),
    ] {
        let e = exec(&format!(
            "{SURVEY}SAVE TRANSLATE /OUTFILE='{csv}' {options}."
        ))
        .unwrap_err();
        assert!(e.contains(want), "{options}: {e}");
        assert!(!std::path::Path::new(&csv).exists(), "{options}");
    }
}

#[test]
fn code_pages_and_utf16_go_out_and_come_back() {
    let dir = Dir::new("encodings");
    for (name, bom, start) in [
        ("1252", "", &b"1,0.1"[..]),
        ("Locale", "", &b"1,0.1"[..]),
        ("UTF16", "", &b"\xff\xfe1\0"[..]),
        ("UTF16BE", "", &b"\xfe\xff\x001"[..]),
        ("UTF16LE", " BOM=NO", &b"1\0,\0"[..]),
        ("UTF8", " BOM=NO", &b"1,0.1"[..]),
    ] {
        let (bytes, _) = dir.save(&format!(
            "{SURVEY}SAVE TRANSLATE OUTFILE='@out.csv' /TYPE=CSV /ENCODING='{name}'{bom}."
        ));
        assert!(bytes.starts_with(start), "{name}: {bytes:?}");
        for spec in ["town A20", "town AUTO"] {
            let out = exec(&format!(
                "GET DATA /TYPE=TXT /FILE='{}' /ENCODING='{name}' /DELIMITERS=',' /QUALIFIER='\"'
  /VARIABLES=q1 F1 spend F8.2 {spec}. LIST.",
                dir.path("out.csv")
            ))
            .unwrap();
            assert!(out.contains(",Málaga"), "{name}: {out}");
            assert_eq!(out.contains("warning"), name == "Locale", "{name}: {out}");
        }
    }
}

#[test]
fn a_letter_the_code_page_lacks_is_reported() {
    let dir = Dir::new("lost");
    let (bytes, out) = dir.save(
        "DATA LIST LIST NOTABLE /t (A20).
BEGIN DATA
日本
END DATA.
SAVE TRANSLATE OUTFILE='@out.csv' /TYPE=CSV /ENCODING='1252'.",
    );
    assert_eq!(bytes, b"??\n");
    assert!(out.contains("2 character(s) don't exist"), "{out}");
}

/// Until 28 Dec 2026 all of these read `caf\u{fffd}` without a word.
#[test]
fn a_windows_file_keeps_its_accents() {
    let dir = Dir::new("windows");
    let file = dir.path("w.txt");
    std::fs::write(&file, b"caf\xe9 1\ntea  2\n").unwrap();
    let get = format!("GET DATA /TYPE=TXT /FILE='{file}'");
    let vars = "/DELIMITERS=' ' /VARIABLES=t A10 n F1. LIST.";
    for script in [
        format!("{get} /ENCODING='Locale' {vars}"),
        format!("{get} /ENCODING='1252' {vars}"),
        format!("{get} {vars}"),
        format!("DATA LIST FILE='{file}' ENCODING='cp1252' NOTABLE /t 1-4 (A) n 6. LIST."),
        format!(
            "FILE HANDLE h /NAME='{file}' /ENCODING='1252'. DATA LIST FILE=h NOTABLE /t 1-4 (A) n 6. LIST."
        ),
        format!(
            "INPUT PROGRAM. DATA LIST FILE='{file}' ENCODING='1252' NOTABLE /t 1-4 (A) n 6. END INPUT PROGRAM. LIST."
        ),
    ] {
        let out = exec(&script).unwrap_or_else(|e| panic!("{e}\n{script}"));
        assert!(
            out.contains("café,1") && out.contains("tea,2"),
            "{script}\n{out}"
        );
        let named = script.contains("1252");
        assert_eq!(
            out.contains("read as windows-1252"),
            !named,
            "{script}\n{out}"
        );
    }
    let out = exec(&format!("{get} /ENCODING='UTF8' {vars}")).unwrap();
    assert!(out.contains("aren't valid UTF-8"), "{out}");
    let e = exec(&format!("{get} /ENCODING='nosuch' {vars}")).unwrap_err();
    assert!(e.contains("ENCODING='nosuch' is not supported"), "{e}");
}
