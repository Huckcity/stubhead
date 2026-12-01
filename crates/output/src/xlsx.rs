//! XLSX workbook export.
//!
//! One worksheet per table.  The table title is the first row, column titles
//! are the header row, numeric cells are stored as real numbers with a number
//! format matching the procedure's display decimals, and footnotes follow the
//! data in column A.  The workbook is written directly as an Open Packaging
//! zip; no spreadsheet library is needed at runtime.

use std::path::Path;

use stubhead_core::{Cell, Error, Result};

use crate::doc::Document;
use crate::xml::{escape_attr, escape_text};
use crate::zip::ZipWriter;

const DECIMAL_FORMATS: u8 = 11; // decimals 0..=10
const FIRST_NUMFMT_ID: u32 = 164;

/// Encodes the document's tables as an XLSX workbook.
pub fn write_xlsx(doc: &Document) -> Result<Vec<u8>> {
    let mut sheets: Vec<Sheet> = Vec::new();
    for table in doc.tables() {
        let name = unique_sheet_name(&sheets, &table.title);
        sheets.push(Sheet {
            name,
            table: table.clone(),
        });
    }
    if sheets.is_empty() {
        sheets.push(Sheet {
            name: "Sheet1".to_string(),
            table: stubhead_core::Table::new("", Vec::new()),
        });
    }

    let mut zip = ZipWriter::new(Vec::new());
    zip.add("[Content_Types].xml", content_types(&sheets).as_bytes())?;
    zip.add("_rels/.rels", ROOT_RELS.as_bytes())?;
    zip.add("xl/workbook.xml", workbook(&sheets).as_bytes())?;
    zip.add(
        "xl/_rels/workbook.xml.rels",
        workbook_rels(&sheets).as_bytes(),
    )?;
    zip.add("xl/styles.xml", styles().as_bytes())?;
    for (index, sheet) in sheets.iter().enumerate() {
        let xml = worksheet(sheet)?;
        zip.add(
            &format!("xl/worksheets/sheet{}.xml", index + 1),
            xml.as_bytes(),
        )?;
    }
    zip.finish()
}

/// Writes the document's tables to `path` as an XLSX workbook.
pub fn write_xlsx_file(path: impl AsRef<Path>, doc: &Document) -> Result<()> {
    let bytes = write_xlsx(doc)?;
    std::fs::write(path, bytes).map_err(|e| Error::other(format!("xlsx: write failed: {e}")))
}

struct Sheet {
    name: String,
    table: stubhead_core::Table,
}

fn content_types(sheets: &[Sheet]) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
<Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>",
    );
    for index in 0..sheets.len() {
        xml.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>",
            index + 1
        ));
    }
    xml.push_str("</Types>");
    xml
}

const ROOT_RELS: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
</Relationships>";

fn workbook(sheets: &[Sheet]) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>",
    );
    for (index, sheet) in sheets.iter().enumerate() {
        xml.push_str(&format!(
            "<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
            escape_attr(&sheet.name),
            index + 1,
            index + 1
        ));
    }
    xml.push_str("</sheets><calcPr calcId=\"191029\"/></workbook>");
    xml
}

fn workbook_rels(sheets: &[Sheet]) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    );
    for index in 0..sheets.len() {
        xml.push_str(&format!(
            "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{}.xml\"/>",
            index + 1,
            index + 1
        ));
    }
    xml.push_str(&format!(
        "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>",
        sheets.len() + 1
    ));
    xml.push_str("</Relationships>");
    xml
}

fn styles() -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">",
    );
    xml.push_str(&format!("<numFmts count=\"{DECIMAL_FORMATS}\">"));
    for d in 0..DECIMAL_FORMATS {
        let code = if d == 0 {
            "0".to_string()
        } else {
            format!("0.{}", "0".repeat(d as usize))
        };
        xml.push_str(&format!(
            "<numFmt numFmtId=\"{}\" formatCode=\"{}\"/>",
            FIRST_NUMFMT_ID + d as u32,
            code
        ));
    }
    xml.push_str("</numFmts>");
    xml.push_str(
        "<fonts count=\"2\"><font><sz val=\"11\"/><name val=\"Calibri\"/><family val=\"2\"/></font>\
<font><b/><sz val=\"11\"/><name val=\"Calibri\"/><family val=\"2\"/></font></fonts>\
<fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill>\
<fill><patternFill patternType=\"gray125\"/></fill></fills>\
<borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>\
<cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>",
    );
    xml.push_str(&format!(
        "<cellXfs count=\"{}\">",
        2 + DECIMAL_FORMATS as usize
    ));
    xml.push_str("<xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>");
    xml.push_str(
        "<xf numFmtId=\"0\" fontId=\"1\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyFont=\"1\"/>",
    );
    for d in 0..DECIMAL_FORMATS {
        xml.push_str(&format!(
            "<xf numFmtId=\"{}\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\"/>",
            FIRST_NUMFMT_ID + d as u32
        ));
    }
    xml.push_str("</cellXfs><cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles></styleSheet>");
    xml
}

fn worksheet(sheet: &Sheet) -> Result<String> {
    let table = &sheet.table;
    let width = table
        .rows
        .iter()
        .map(Vec::len)
        .chain(std::iter::once(table.column_titles.len()))
        .max()
        .unwrap_or(0);
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">",
    );
    // `cols` must precede `sheetData` in the worksheet schema.
    if width > 0 {
        xml.push_str(&format!(
            "<cols><col min=\"1\" max=\"{width}\" width=\"18\" customWidth=\"1\"/></cols>"
        ));
    }
    xml.push_str("<sheetData>");
    let mut row_number = 1u32;

    // Title row.
    xml.push_str(&format!("<row r=\"{row_number}\">"));
    xml.push_str(&cell_xml(
        row_number,
        0,
        Some(Escaped::Text(table.title.clone())),
        Style::Header,
    )?);
    xml.push_str("</row>");
    row_number += 1;

    // Header row.
    xml.push_str(&format!("<row r=\"{row_number}\">"));
    for (col, title) in table.column_titles.iter().enumerate() {
        xml.push_str(&cell_xml(
            row_number,
            col,
            Some(Escaped::Text(title.clone())),
            Style::Header,
        )?);
    }
    xml.push_str("</row>");
    row_number += 1;

    // Data rows.
    for row in &table.rows {
        xml.push_str(&format!("<row r=\"{row_number}\">"));
        for (col, cell) in row.iter().enumerate() {
            match cell {
                Cell::Empty => {}
                Cell::Num(value, decimals) => {
                    if value.is_finite() {
                        xml.push_str(&cell_xml(
                            row_number,
                            col,
                            Some(Escaped::Number(*value)),
                            Style::Number(*decimals),
                        )?);
                    } else {
                        xml.push_str(&cell_xml(
                            row_number,
                            col,
                            Some(Escaped::Text(".".to_string())),
                            Style::Default,
                        )?);
                    }
                }
                Cell::Text(text) => {
                    xml.push_str(&cell_xml(
                        row_number,
                        col,
                        Some(Escaped::Text(text.clone())),
                        Style::Default,
                    )?);
                }
            }
        }
        xml.push_str("</row>");
        row_number += 1;
    }

    // Footnote rows, each in column A, after one blank row.
    if !table.footnotes.is_empty() {
        row_number += 1;
        for note in &table.footnotes {
            xml.push_str(&format!("<row r=\"{row_number}\">"));
            xml.push_str(&cell_xml(
                row_number,
                0,
                Some(Escaped::Text(note.clone())),
                Style::Default,
            )?);
            xml.push_str("</row>");
            row_number += 1;
        }
    }

    xml.push_str("</sheetData></worksheet>");
    Ok(xml)
}

enum Escaped {
    Text(String),
    Number(f64),
}

enum Style {
    Default,
    Header,
    Number(u8),
}

fn style_index(style: &Style) -> usize {
    match style {
        Style::Default => 0,
        Style::Header => 1,
        Style::Number(decimals) => 2 + (*decimals).min(DECIMAL_FORMATS - 1) as usize,
    }
}

fn cell_xml(row: u32, col: usize, value: Option<Escaped>, style: Style) -> Result<String> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    let reference = format!("{}{}", column_name(col), row);
    let style = style_index(&style);
    Ok(match value {
        Escaped::Number(v) => format!("<c r=\"{reference}\" s=\"{style}\"><v>{v}</v></c>"),
        Escaped::Text(text) => format!(
            "<c r=\"{reference}\" s=\"{style}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
            escape_text(&text)
        ),
    })
}

fn column_name(mut col: usize) -> String {
    let mut name = String::new();
    loop {
        let rem = col % 26;
        name.insert(0, (b'A' + rem as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    name
}

fn unique_sheet_name(sheets: &[Sheet], title: &str) -> String {
    let base = sanitize_sheet_name(title);
    let mut candidate = base.clone();
    let mut suffix = 2;
    while sheets
        .iter()
        .any(|sheet| sheet.name.eq_ignore_ascii_case(&candidate))
    {
        let suffix_text = format!(" ({suffix})");
        let max = 31usize.saturating_sub(suffix_text.len());
        let mut trimmed: String = base.chars().take(max).collect();
        trimmed.push_str(&suffix_text);
        candidate = trimmed;
        suffix += 1;
    }
    candidate
}

fn sanitize_sheet_name(title: &str) -> String {
    let mut out: String = title
        .chars()
        .map(|c| match c {
            '[' | ']' | ':' | '*' | '?' | '/' | '\\' => '_',
            c if (c as u32) < 0x20 => ' ',
            c => c,
        })
        .collect();
    out = out.trim().trim_matches('\'').to_string();
    out = out.chars().take(31).collect();
    if out.is_empty() {
        out = "Table".to_string();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::{DocItem, Heading};
    use crate::zip::ZipArchive;
    use stubhead_core::Table;

    fn doc() -> Document {
        let mut t = Table::new("Means", vec!["N".into(), "Mean".into()]);
        t.push_row(vec![Cell::Num(3.0, 0), Cell::Num(2.5, 2)]);
        t.push_row(vec![Cell::Text("x".into()), Cell::Empty]);
        t.footnotes.push("a. note".into());
        Document::new()
            .with(DocItem::Heading(Heading {
                label: "H".into(),
                command: None,
                level: 1,
            }))
            .with(DocItem::Table(t))
    }

    #[test]
    fn workbook_has_expected_parts() {
        let bytes = write_xlsx(&doc()).unwrap();
        let archive = ZipArchive::read(&bytes).unwrap();
        for part in [
            "[Content_Types].xml",
            "_rels/.rels",
            "xl/workbook.xml",
            "xl/_rels/workbook.xml.rels",
            "xl/styles.xml",
            "xl/worksheets/sheet1.xml",
        ] {
            assert!(archive.contains(part), "missing {part}");
        }
        let sheet = std::str::from_utf8(archive.get("xl/worksheets/sheet1.xml").unwrap()).unwrap();
        assert!(sheet.contains("<v>3</v>"));
        assert!(sheet.contains("<v>2.5</v>"));
        assert!(sheet.contains("t=\"inlineStr\""));
        assert!(sheet.contains("a. note"));
    }

    #[test]
    fn sheet_names_are_unique_and_valid() {
        let mut doc = doc();
        if let Some(DocItem::Table(t)) = doc.items.last_mut() {
            t.title = "a/b:c?[d]".into();
        }
        let bytes = write_xlsx(&doc).unwrap();
        let archive = ZipArchive::read(&bytes).unwrap();
        let workbook = std::str::from_utf8(archive.get("xl/workbook.xml").unwrap()).unwrap();
        assert!(workbook.contains("a_b_c__d_"));
    }
}
