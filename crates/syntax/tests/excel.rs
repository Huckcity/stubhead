//! GET DATA /TYPE=XLSX. The rules are IBM's (Command Syntax Reference, GET
//! DATA). `bench/judges/judge_excel.py` compares whole workbooks written by
//! openpyxl and LibreOffice; these tests cover XML those two don't write.

use std::path::PathBuf;

use stubhead_core::{ColumnValues, Dataset, FileAccess, Session};

struct Book(PathBuf);

impl Drop for Book {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

const STYLES: &str = r#"<styleSheet><numFmts><numFmt numFmtId="164" formatCode="[$£-809]#,##0.00"/></numFmts>
<cellStyleXfs><xf numFmtId="9"/></cellStyleXfs>
<cellXfs><xf numFmtId="0"/><xf numFmtId="14"/><xf numFmtId="164"/><xf numFmtId="46"/><xf numFmtId="21"/></cellXfs></styleSheet>"#;

/// A workbook whose sheet "Data" holds `rows`, under `extra` workbook XML.
fn book(tag: &str, rows: &str, extra: &str) -> Book {
    let mut zip = stubhead_output::zip::ZipWriter::new(Vec::new());
    let sheet = format!(
        "<?xml version='1.0'?><x:worksheet xmlns:x='m'><!-- > --><x:sheetData>{rows}</x:sheetData></x:worksheet>"
    );
    for (name, body) in [
        (
            "_rels/.rels",
            r#"<Relationships><Relationship Id="r1" Type="http://x/officeDocument" Target="/xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            &format!(
                "<workbook>{extra}<sheets><sheet name='Plot' sheetId='2' r:id='c'/><sheet name='Data' sheetId='1' r:id='d'/></sheets></workbook>"
            ),
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships><Relationship Id="c" Type="http://x/chartsheet" Target="c.xml"/><Relationship Id="d" Type="http://x/worksheet" Target="s.xml"/><Relationship Id="s" Type="http://x/sharedStrings" Target="ss.xml"/><Relationship Id="t" Type="http://x/styles" Target="st.xml"/></Relationships>"#,
        ),
        ("xl/s.xml", &sheet),
        (
            "xl/ss.xml",
            "<sst><si><t>Age group</t></si><si><r><t>Ta</t></r><r><t>ro</t></r><rPh sb='0'><t>ignored</t></rPh></si></sst>",
        ),
        ("xl/st.xml", STYLES),
    ] {
        zip.add(name, body.as_bytes()).unwrap();
    }
    let path = std::env::temp_dir().join(format!("stubhead-xl-{tag}-{}.xlsx", std::process::id()));
    std::fs::write(&path, zip.finish().unwrap()).unwrap();
    Book(path)
}

fn read(book: &Book, subs: &str) -> Result<(Dataset, String), String> {
    let mut session = Session::new(Dataset::default());
    session.file_access = FileAccess::Allowed;
    let script = format!(
        "GET DATA /TYPE=XLSX /FILE='{}' {subs}.\nEXECUTE.",
        book.0.display()
    );
    stubhead_syntax::run(&mut session, &script).map_err(|e| e.to_string())?;
    let out = stubhead_output::items_to_csv(&session.output);
    Ok((session.datasets[session.active].1.clone(), out))
}

fn nums(data: &Dataset, col: usize) -> Vec<f64> {
    match &data.columns[col].values {
        ColumnValues::Num(v) => v.clone(),
        ColumnValues::Str(v) => panic!("column {col} is a string: {v:?}"),
    }
}

fn texts(data: &Dataset, col: usize) -> Vec<String> {
    match &data.columns[col].values {
        ColumnValues::Str(v) => v.iter().map(|s| s.clone().unwrap_or_default()).collect(),
        ColumnValues::Num(v) => panic!("column {col} is a number: {v:?}"),
    }
}

/// Seconds from 14 October 1582 to 1 January 2027.
const NEW_YEAR_2027: f64 = 14_018_140_800.0;

#[test]
fn cells_without_references_rich_text_and_styles() {
    let b = book(
        "plain",
        "<x:row><x:c t='s'><x:v>0</x:v></x:c><x:c t='inlineStr'><x:is><x:t>When</x:t></x:is></x:c><x:c t='str'><x:v>Paid</x:v></x:c><x:c t='str'><x:v>Hours</x:v></x:c></x:row>\
         <x:row><x:c t='s'><x:v>1</x:v></x:c><x:c s='1'><x:v>46388</x:v></x:c><x:c s='2'><x:v>1234.5</x:v></x:c><x:c s='3'><x:v>1.5</x:v></x:c></x:row>",
        "",
    );
    let (data, out) = read(&b, "/SHEET=NAME 'data'").unwrap();
    let names: Vec<&str> = data.dict.vars.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["Agegroup", "When", "Paid", "Hours"]);
    assert_eq!(data.dict.vars[0].label, "Age group");
    assert_eq!(data.dict.vars[1].label, "");
    assert_eq!(texts(&data, 0), ["Taro"]);
    assert_eq!(nums(&data, 1), [NEW_YEAR_2027]);
    assert_eq!(nums(&data, 2), [1234.5]);
    assert_eq!(nums(&data, 3), [129_600.0]);
    let formats: Vec<&str> = data
        .dict
        .vars
        .iter()
        .map(|v| v.print_format.name())
        .collect();
    assert_eq!(formats, ["A", "DATE", "COMMA", "TIME"]);
    assert!(!out.contains("warning"), "{out}");
}

#[test]
fn the_1904_calendar() {
    // The flag stays set when an extension block repeats the element.
    let b = book(
        "1904",
        "<x:row><x:c s='1'><x:v>44926</x:v></x:c></x:row>",
        "<workbookPr date1904='1'/><x15:workbookPr chartTrackingRefBase='1'/>",
    );
    let (data, _) = read(&b, "/READNAMES=OFF").unwrap();
    assert_eq!(data.dict.vars[0].name, "V1");
    assert_eq!(nums(&data, 0), [NEW_YEAR_2027]);
}

#[test]
fn what_is_lost_is_reported() {
    let rows = "<x:row r='1'><x:c r='A1' t='str'><x:v>q</x:v></x:c><x:c r='B1' t='str'><x:v>f</x:v></x:c></x:row>\
        <x:row r='2'><x:c r='A2'><x:v>1</x:v></x:c><x:c r='B2'><x:f>A2*2</x:f></x:c></x:row>\
        <x:row r='3'><x:c r='A3' t='str'><x:v>n/a</x:v></x:c><x:c r='B3' t='s'><x:v/></x:c></x:row>\
        <x:row r='4'><x:c r='A4'><x:v>3</x:v></x:c><x:c r='B4' t='e'><x:v>#DIV/0!</x:v></x:c></x:row>\
        <x:row r='5'><x:c r='A5' t='str'><x:v>4</x:v></x:c><x:c r='B5' t='n'><x:v>9</x:v></x:c></x:row>";
    let b = book("lost", rows, "");
    // Mixed types make a string, as before SPSS 24.
    let (data, out) = read(&b, "").unwrap();
    assert_eq!(texts(&data, 0), ["1", "n/a", "3", "4"]);
    assert!(
        out.contains("column A (q) holds more than one type"),
        "{out}"
    );
    assert!(
        out.contains("1 formula cell(s) hold no saved result") && out.contains("B2"),
        "{out}"
    );
    let b_col = nums(&data, 1);
    assert!(
        b_col[..3].iter().all(|x| x.is_nan()) && b_col[3] == 9.0,
        "{b_col:?}"
    );
    assert!(
        out.contains("column B (f) aren't numbers") && out.contains("B4"),
        "{out}"
    );
    // Half the values are numbers, which 60 percent isn't.
    let (data, _) = read(&b, "/DATATYPEMIN PERCENTAGE=60").unwrap();
    assert_eq!(texts(&data, 0), ["1", "n/a", "3", "4"]);
    // A number held as text joins the numbers once the column is numeric.
    let (data, out) = read(
        &b,
        "/CELLRANGE=RANGE 'A4:A5' /READNAMES=OFF /DATATYPEMIN=51",
    )
    .unwrap();
    assert_eq!(texts(&data, 0), ["3", "4"], "{out}");
}

#[test]
fn refusals() {
    let b = book("refuse", "<x:row><x:c><x:v>1</x:v></x:c></x:row>", "");
    for (subs, want) in [
        ("/SHEET=NAME 'nope'", "Its sheets are: Plot, Data"),
        ("/SHEET=INDEX 1", "isn't a worksheet"),
        ("/SHEET=INDEX 9", "has no sheet number 9"),
        ("/READNAMES=ON", "has variable names but no data"),
        ("/CELLRANGE=RANGE 'C5:D9'", "is empty"),
        ("/CELLRANGE=RANGE 'C5'", "expecting a range"),
        ("/DATATYPEMIN PERCENTAGE=50", "above 50"),
        ("/HIDDEN=YES", "expecting IGNORE"),
        ("/BOGUS", "at `BOGUS'"),
    ] {
        let e = read(&b, subs).unwrap_err();
        assert!(e.contains(want), "{subs}: {e}");
    }
    for (bytes, want) in [
        (&b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"[..], "password"),
        (b"id,age\n1,2\n", "isn't an Excel workbook"),
        (b"", "isn't an Excel workbook"),
    ] {
        std::fs::write(&b.0, bytes).unwrap();
        let e = read(&b, "").unwrap_err();
        assert!(e.contains(want), "{e}");
    }
}

/// Cut or altered files give an error or a dataset, never a panic.
#[test]
fn damaged_files_do_not_panic() {
    let b = book(
        "damaged",
        "<x:row><x:c><x:v>1</x:v></x:c><x:c t='s'><x:v>1</x:v></x:c></x:row>",
        "",
    );
    let good = std::fs::read(&b.0).unwrap();
    for at in 0..good.len() {
        let mut bad = good.clone();
        bad[at] ^= 0x55;
        std::fs::write(&b.0, &bad).unwrap();
        let _ = read(&b, "/READNAMES=OFF");
        std::fs::write(&b.0, &good[..at]).unwrap();
        assert!(read(&b, "/READNAMES=OFF").is_err(), "cut at {at}");
    }
}
