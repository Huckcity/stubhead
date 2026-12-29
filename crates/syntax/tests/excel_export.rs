//! SAVE TRANSLATE /TYPE=XLS /VERSION=12, read back with GET DATA.
//! `bench/judges/judge_excel_export.py` reads the same files with openpyxl.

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
        let dir = std::env::temp_dir().join(format!("stubhead-xls-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }
    /// Run `script` with `@` as this folder.
    fn run(&self, script: &str) -> Result<String, String> {
        exec(&script.replace('@', &format!("{}/", self.0.display())))
    }
    fn ok(&self, script: &str) -> String {
        self.run(script).unwrap_or_else(|e| panic!("{e}\n{script}"))
    }
    /// A part of a workbook in this folder.
    fn part(&self, file: &str, part: &str) -> String {
        let bytes = std::fs::read(self.path(file)).unwrap();
        let zip = stubhead_output::zip::ZipArchive::read(&bytes).unwrap();
        String::from_utf8(zip.get(part).unwrap_or_default().to_vec()).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SURVEY: &str =
    "DATA LIST LIST NOTABLE /q1(F1) spend(F8.2) town(A12) seen(EDATE10) took(TIME8).
BEGIN DATA
1 0.1 'Cork' 28.12.2026 0:05:30
2 1234567.5 'a<b & \"c\"' 01.02.1900 33:30:05
9 , 'Málaga' 31.12.1899 ,
END DATA.
VARIABLE LABELS q1 'Satisfied, overall?'.
VALUE LABELS q1 1 'Yes' 2 'No'.
MISSING VALUES q1 (9).
";

#[test]
fn a_workbook_goes_out_and_comes_back() {
    let dir = Dir::new("round");
    let out = dir.ok(&format!(
        "{SURVEY}SAVE TRANSLATE OUTFILE='@o.xlsx' /TYPE=XLS /VERSION=12 /MAP /REPLACE /FIELDNAMES /CELLS=VALUES.
GET DATA /TYPE=XLSX /FILE='@o.xlsx' /SHEET=NAME 'Sheet1' /READNAMES=ON /DATATYPEMIN PERCENTAGE=60.
LIST."
    ));
    assert!(out.contains("Name in File,Variable"), "{out}");
    assert!(
        out.contains("1 date(s) are outside Excel's calendar"),
        "{out}"
    );
    for want in [
        "Cork,28-DEC-2026",
        "\"a<b & \"\"c\"\"\",01-FEB-1900",
        "33:30:05",
        "Málaga",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }
    let sheet = dir.part("o.xlsx", "xl/worksheets/sheet1.xml");
    // Serial 32, not 33: Excel counts from 1 January 1900 = 1.
    assert!(
        sheet.contains("<v>32</v>") && sheet.contains(">31.12.1899<"),
        "{sheet}"
    );
    assert!(sheet.contains("ref=\"A1:E4\""), "{sheet}");
    assert!(
        !sheet.contains("r=\"B4\""),
        "system-missing is a blank cell: {sheet}"
    );
}

#[test]
fn values_and_labels_on_two_sheets() {
    let dir = Dir::new("append");
    let save = "SAVE TRANSLATE OUTFILE='@o.xlsx' /TYPE=XLS /VERSION=12 /KEEP=q1 spend";
    dir.ok(&format!(
        "{SURVEY}{save} /EXCELOPTIONS SHEET='VALUES' /FIELDNAMES /REPLACE.
{save} /EXCELOPTIONS SHEET=\"LABELS\" /FIELDNAMES VALUE=LABELS /CELLS=LABELS /MISSING=RECODE /APPEND."
    ));
    let first = dir.part("o.xlsx", "xl/worksheets/sheet1.xml");
    let labels = dir.part("o.xlsx", "xl/worksheets/sheet2.xml");
    assert!(first.contains("<v>9</v>"), "{first}");
    assert!(labels.contains(">Satisfied, overall?<") && labels.contains(">Yes<"));
    assert!(!labels.contains("<v>9</v>"), "{labels}");
    // The same name in another case replaces the sheet and leaves the other.
    dir.ok(&format!(
        "{SURVEY}SELECT IF q1 = 2.
{save} /EXCELOPTIONS SHEET='labels' /APPEND."
    ));
    assert_eq!(dir.part("o.xlsx", "xl/worksheets/sheet1.xml"), first);
    let labels = dir.part("o.xlsx", "xl/worksheets/sheet2.xml");
    assert!(labels.contains("ref=\"A1:B1\"") && labels.contains("<v>1234567.5</v>"));
    let book = dir.part("o.xlsx", "xl/workbook.xml");
    assert_eq!(book.matches("<sheet ").count(), 2, "{book}");
    assert!(book.contains("fullCalcOnLoad=\"1\""), "{book}");
}

#[test]
fn unselected_cases_and_an_append_that_starts_the_file() {
    let dir = Dir::new("filter");
    dir.ok(&format!(
        "{SURVEY}COMPUTE f = q1 = 1. FILTER BY f.
SAVE TRANSLATE OUTFILE='@o.xlsx' /TYPE=XLS /VERSION=12 /UNSELECTED=DELETE /EXCELOPTIONS SHEET='S' /APPEND."
    ));
    let sheet = dir.part("o.xlsx", "xl/worksheets/sheet1.xml");
    assert!(sheet.contains("ref=\"A1:F1\""), "{sheet}");
}

#[test]
fn number_formats_keep_the_value() {
    let dir = Dir::new("formats");
    dir.ok(
        "DATA LIST LIST NOTABLE /p(PCT8.1) d(DOLLAR10.2) c(COMMA10.0) e(E12.3) m(MOYR8).
BEGIN DATA
45.5 1234.5 1234 0.000012 'MAR 2025'
END DATA.
SAVE TRANSLATE OUTFILE='@o.xlsx' /TYPE=XLS /VERSION=12.",
    );
    let styles = dir.part("o.xlsx", "xl/styles.xml");
    for code in [
        "0.0&quot;%&quot;",
        "&quot;$&quot;#,##0.00",
        "\"#,##0\"",
        "0.000E+00",
        "mmm yyyy",
    ] {
        assert!(styles.contains(code), "{code}: {styles}");
    }
    let sheet = dir.part("o.xlsx", "xl/worksheets/sheet1.xml");
    assert!(
        sheet.contains("<v>45.5</v>") && sheet.contains("<v>45717</v>"),
        "{sheet}"
    );
}

#[test]
fn mistakes_leave_the_disk_alone() {
    let dir = Dir::new("mistakes");
    std::fs::write(dir.path("have.xlsx"), "precious").unwrap();
    for (file, options, want) in [
        ("no.xlsx", "/TYPE=XLS", "use /TYPE=XLS /VERSION=12"),
        (
            "no.xls",
            "/TYPE=XLS /VERSION=8",
            "/VERSION=8 is not supported",
        ),
        ("no.xlsm", "/TYPE=XLS /VERSION=12", "Name the file .xlsx"),
        (
            "have.xlsx",
            "/TYPE=XLS /VERSION=12",
            "REPLACE was not specified",
        ),
        (
            "have.xlsx",
            "/TYPE=XLS /VERSION=12 /APPEND",
            "needs a sheet name",
        ),
        (
            "have.xlsx",
            "/TYPE=XLS /VERSION=12 /EXCELOPTIONS SHEET='a' /APPEND",
            "isn't an Excel workbook",
        ),
        (
            "have.xlsx",
            "/TYPE=XLS /VERSION=12 /EXCELOPTIONS SHEET='a' /APPEND /REPLACE",
            "Specify one of them",
        ),
        (
            "no.xlsx",
            "/TYPE=XLS /VERSION=12 /EXCELOPTIONS SHEET='a/b'",
            "can't contain",
        ),
        (
            "no.xlsx",
            "/TYPE=XLS /VERSION=12 /EXCELOPTIONS SHEET='a name of thirty-two characters.'",
            "1 to 31",
        ),
        (
            "no.xlsx",
            "/TYPE=XLS /VERSION=12 /EXCELOPTIONS BOGUS",
            "expecting SHEET",
        ),
        ("no.csv", "/TYPE=CSV /APPEND", "only applies to /TYPE=XLS"),
        (
            "no.csv",
            "/TYPE=CSV /VERSION=12",
            "only applies to /TYPE=XLS",
        ),
    ] {
        let e = dir
            .run(&format!(
                "{SURVEY}SAVE TRANSLATE OUTFILE='@{file}' {options}."
            ))
            .unwrap_err();
        assert!(e.contains(want), "{options}: {e}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path("have.xlsx")).unwrap(),
        "precious"
    );
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
}
