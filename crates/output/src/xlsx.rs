//! XLSX workbook export.
//!
//! One worksheet per table.  The table title is the first row, column titles
//! are the header row, numeric cells are stored as real numbers with a number
//! format matching the procedure's display decimals, and footnotes follow the
//! data in column A.  The workbook is written directly as an Open Packaging
//! zip; no spreadsheet library is needed at runtime.

use std::path::Path;

use stubhead_core::{Cell, Chart, ChartKind, Error, Result, Table};

use crate::charts::{chart_kind_label, fmt_tick};
use crate::doc::{DocItem, Document};
use crate::xml::{escape_attr, escape_text};
use crate::zip::ZipWriter;

const DECIMAL_FORMATS: u8 = 11; // decimals 0..=10
const FIRST_NUMFMT_ID: u32 = 164;

/// Encodes the document's tables and chart data sheets as an XLSX workbook.
pub fn write_xlsx(doc: &Document) -> Result<Vec<u8>> {
    let mut sheets: Vec<Sheet> = Vec::new();
    for item in &doc.items {
        match item {
            DocItem::Table(table) => {
                let name = unique_sheet_name(&sheets, &table.title);
                sheets.push(Sheet {
                    name,
                    table: table.clone(),
                });
            }
            DocItem::Chart(chart) => {
                let raw_name = if chart.title.is_empty() {
                    "Chart".to_string()
                } else {
                    format!("Chart - {}", chart.title)
                };
                let name = unique_sheet_name(&sheets, &raw_name);
                sheets.push(Sheet {
                    name,
                    table: chart_to_table(chart),
                });
            }
            _ => {}
        }
    }
    if sheets.is_empty() {
        sheets.push(Sheet {
            name: "Sheet1".to_string(),
            table: Table::new("", Vec::new()),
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
    table: Table,
}

fn infer_decimals(v: f64) -> u8 {
    if v.is_finite() && (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        0
    } else {
        2
    }
}

fn num_cell(v: f64) -> Cell {
    if v.is_finite() {
        Cell::Num(v, infer_decimals(v))
    } else {
        Cell::Empty
    }
}

fn chart_to_table(chart: &Chart) -> Table {
    let kind_label = chart_kind_label(&chart.kind);
    let title = if chart.title.is_empty() {
        format!("{kind_label} Chart")
    } else {
        chart.title.clone()
    };

    let x_hdr = if chart.x_label.is_empty() {
        match chart.kind {
            ChartKind::Bar | ChartKind::Boxplot => "Category",
            ChartKind::Histogram => "Bin",
            ChartKind::Line | ChartKind::Scatter | ChartKind::QqPlot => "X",
        }
        .to_string()
    } else {
        chart.x_label.clone()
    };
    let y_hdr = if chart.y_label.is_empty() {
        match chart.kind {
            ChartKind::Histogram => "Count",
            _ => "Value",
        }
        .to_string()
    } else {
        chart.y_label.clone()
    };

    let mut table = match chart.kind {
        ChartKind::Bar => {
            let mut cols = vec![x_hdr];
            for (i, s) in chart.series.iter().enumerate() {
                if !s.name.is_empty() {
                    cols.push(s.name.clone());
                } else if chart.series.len() == 1 {
                    cols.push(y_hdr.clone());
                } else {
                    cols.push(format!("Series {}", i + 1));
                }
            }
            let mut t = Table::new(title, cols);
            let n_rows = chart
                .series
                .iter()
                .map(|s| s.categories.len().max(s.y.len()))
                .max()
                .unwrap_or(0);
            for r in 0..n_rows {
                let cat = chart
                    .series
                    .iter()
                    .find_map(|s| s.categories.get(r).filter(|c| !c.is_empty()).cloned())
                    .unwrap_or_else(|| (r + 1).to_string());
                let mut row = Vec::with_capacity(1 + chart.series.len());
                row.push(Cell::Text(cat));
                for s in &chart.series {
                    match s.y.get(r) {
                        Some(&v) => row.push(num_cell(v)),
                        None => row.push(Cell::Empty),
                    }
                }
                t.push_row(row);
            }
            t
        }
        ChartKind::Histogram => {
            let has_x = chart.series.first().is_some_and(|s| !s.x.is_empty());
            let mut cols = vec![x_hdr];
            if has_x {
                cols.push("Midpoint".to_string());
            }
            cols.push(y_hdr);
            let mut t = Table::new(title, cols);
            if let Some(s) = chart.series.first() {
                let n = s.y.len().max(s.categories.len()).max(s.x.len());
                for r in 0..n {
                    let bin = s
                        .categories
                        .get(r)
                        .filter(|c| !c.is_empty())
                        .cloned()
                        .unwrap_or_else(|| (r + 1).to_string());
                    let mut row = vec![Cell::Text(bin)];
                    if has_x {
                        row.push(s.x.get(r).copied().map_or(Cell::Empty, num_cell));
                    }
                    row.push(s.y.get(r).copied().map_or(Cell::Empty, num_cell));
                    t.push_row(row);
                }
            }
            t
        }
        ChartKind::Line => {
            let numeric_x = chart.series.iter().all(|s| s.categories.is_empty())
                && chart.series.iter().any(|s| !s.x.is_empty());
            if numeric_x {
                if chart.series.len() <= 1 {
                    let mut t = Table::new(title, vec![x_hdr, y_hdr]);
                    if let Some(s) = chart.series.first() {
                        let n = s.x.len().min(s.y.len());
                        for r in 0..n {
                            t.push_row(vec![num_cell(s.x[r]), num_cell(s.y[r])]);
                        }
                    }
                    t
                } else {
                    let mut t = Table::new(title, vec!["Series".to_string(), x_hdr, y_hdr]);
                    for (si, s) in chart.series.iter().enumerate() {
                        let name = if s.name.is_empty() {
                            format!("Series {}", si + 1)
                        } else {
                            s.name.clone()
                        };
                        let n = s.x.len().min(s.y.len());
                        for r in 0..n {
                            t.push_row(vec![
                                Cell::Text(name.clone()),
                                num_cell(s.x[r]),
                                num_cell(s.y[r]),
                            ]);
                        }
                    }
                    t
                }
            } else {
                let mut cols = vec![x_hdr];
                for (i, s) in chart.series.iter().enumerate() {
                    if !s.name.is_empty() {
                        cols.push(s.name.clone());
                    } else if chart.series.len() == 1 {
                        cols.push(y_hdr.clone());
                    } else {
                        cols.push(format!("Series {}", i + 1));
                    }
                }
                let mut t = Table::new(title, cols);
                let n_rows = chart
                    .series
                    .iter()
                    .map(|s| s.categories.len().max(s.y.len()))
                    .max()
                    .unwrap_or(0);
                for r in 0..n_rows {
                    let cat = chart
                        .series
                        .iter()
                        .find_map(|s| s.categories.get(r).filter(|c| !c.is_empty()).cloned())
                        .unwrap_or_else(|| (r + 1).to_string());
                    let mut row = Vec::with_capacity(1 + chart.series.len());
                    row.push(Cell::Text(cat));
                    for s in &chart.series {
                        row.push(s.y.get(r).copied().map_or(Cell::Empty, num_cell));
                    }
                    t.push_row(row);
                }
                t
            }
        }
        ChartKind::Scatter => {
            if chart.series.len() <= 1 {
                let mut t = Table::new(title, vec![x_hdr, y_hdr]);
                if let Some(s) = chart.series.first() {
                    let n = s.x.len().min(s.y.len());
                    for r in 0..n {
                        t.push_row(vec![num_cell(s.x[r]), num_cell(s.y[r])]);
                    }
                }
                t
            } else {
                let mut t = Table::new(title, vec!["Series".to_string(), x_hdr, y_hdr]);
                for (si, s) in chart.series.iter().enumerate() {
                    let name = if s.name.is_empty() {
                        format!("Series {}", si + 1)
                    } else {
                        s.name.clone()
                    };
                    let n = s.x.len().min(s.y.len());
                    for r in 0..n {
                        t.push_row(vec![
                            Cell::Text(name.clone()),
                            num_cell(s.x[r]),
                            num_cell(s.y[r]),
                        ]);
                    }
                }
                t
            }
        }
        ChartKind::Boxplot => {
            let mut t = Table::new(
                title,
                vec![
                    "Group".to_string(),
                    "Min Whisker".to_string(),
                    "Q1".to_string(),
                    "Median".to_string(),
                    "Q3".to_string(),
                    "Max Whisker".to_string(),
                    "Outliers".to_string(),
                ],
            );
            for (si, s) in chart.series.iter().enumerate() {
                let group = if !s.name.is_empty() {
                    s.name.clone()
                } else if let Some(cat) = s.categories.first().filter(|c| !c.is_empty()) {
                    cat.clone()
                } else {
                    format!("Group {}", si + 1)
                };
                let outliers: Vec<String> =
                    s.x.iter()
                        .copied()
                        .filter(|v| v.is_finite())
                        .map(fmt_tick)
                        .collect();
                let outlier_cell = if outliers.is_empty() {
                    Cell::Empty
                } else {
                    Cell::Text(outliers.join(", "))
                };
                t.push_row(vec![
                    Cell::Text(group),
                    s.y.first().copied().map_or(Cell::Empty, num_cell),
                    s.y.get(1).copied().map_or(Cell::Empty, num_cell),
                    s.y.get(2).copied().map_or(Cell::Empty, num_cell),
                    s.y.get(3).copied().map_or(Cell::Empty, num_cell),
                    s.y.get(4).copied().map_or(Cell::Empty, num_cell),
                    outlier_cell,
                ]);
            }
            t
        }
        ChartKind::QqPlot => {
            if chart.series.len() <= 1 {
                let mut t = Table::new(
                    title,
                    vec![
                        "Theoretical Quantile".to_string(),
                        "Observed Value".to_string(),
                    ],
                );
                if let Some(s) = chart.series.first() {
                    let n = s.x.len().min(s.y.len());
                    for r in 0..n {
                        t.push_row(vec![num_cell(s.x[r]), num_cell(s.y[r])]);
                    }
                }
                t
            } else {
                let mut t = Table::new(
                    title,
                    vec![
                        "Series".to_string(),
                        "Theoretical Quantile".to_string(),
                        "Observed Value".to_string(),
                    ],
                );
                for (si, s) in chart.series.iter().enumerate() {
                    let name = if s.name.is_empty() {
                        format!("Series {}", si + 1)
                    } else {
                        s.name.clone()
                    };
                    let n = s.x.len().min(s.y.len());
                    for r in 0..n {
                        t.push_row(vec![
                            Cell::Text(name.clone()),
                            num_cell(s.x[r]),
                            num_cell(s.y[r]),
                        ]);
                    }
                }
                t
            }
        }
    };

    table.footnotes.push(format!("Chart kind: {kind_label}"));
    if let Some(sub) = chart.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        table.footnotes.push(format!("Subtitle: {sub}"));
    }
    table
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

    #[test]
    fn workbook_exports_chart_data_sheets() {
        use stubhead_core::ChartSeries;
        let chart = Chart::new(ChartKind::Bar, "Group Means", "Group", "Mean")
            .with_subtitle("n = 40")
            .with_series(ChartSeries {
                name: "Score".into(),
                categories: vec!["Control".into(), "Treatment".into()],
                x: vec![],
                y: vec![10.5, 14.25],
            });
        let doc = doc().with(DocItem::Chart(chart));
        let bytes = write_xlsx(&doc).unwrap();
        let archive = ZipArchive::read(&bytes).unwrap();
        assert!(archive.contains("xl/worksheets/sheet1.xml"));
        assert!(archive.contains("xl/worksheets/sheet2.xml"));
        let sheet2 = std::str::from_utf8(archive.get("xl/worksheets/sheet2.xml").unwrap()).unwrap();
        assert!(sheet2.contains("Group Means"));
        assert!(sheet2.contains("Control"));
        assert!(sheet2.contains("<v>10.5</v>"));
        assert!(sheet2.contains("<v>14.25</v>"));
        assert!(sheet2.contains("Chart kind: Bar"));
    }

    #[test]
    fn workbook_exports_boxplot_and_qq_sheets() {
        use stubhead_core::ChartSeries;
        let bp = Chart::new(ChartKind::Boxplot, "Score Spread", "Group", "Score").with_series(
            ChartSeries {
                name: "Cohort A".into(),
                categories: vec![],
                x: vec![-5.0, 48.5],
                y: vec![2.0, 10.0, 16.0, 24.0, 35.0],
            },
        );
        let qq = Chart::new(
            ChartKind::QqPlot,
            "Normal Q-Q",
            "Theoretical Quantiles",
            "Observed Values",
        )
        .with_series(ChartSeries {
            name: "Residuals".into(),
            categories: vec![],
            x: vec![-1.28, 0.0, 1.28],
            y: vec![-2.5, 0.1, 2.6],
        });
        let doc = Document::new()
            .with(DocItem::Chart(bp))
            .with(DocItem::Chart(qq));
        let bytes = write_xlsx(&doc).unwrap();
        let archive = ZipArchive::read(&bytes).unwrap();
        let sheet1 = std::str::from_utf8(archive.get("xl/worksheets/sheet1.xml").unwrap()).unwrap();
        assert!(sheet1.contains("Min Whisker"));
        assert!(sheet1.contains("Max Whisker"));
        assert!(sheet1.contains("Outliers"));
        assert!(sheet1.contains("Cohort A"));
        assert!(sheet1.contains("-5, 48.5"));
        assert!(sheet1.contains("Chart kind: Boxplot"));

        let sheet2 = std::str::from_utf8(archive.get("xl/worksheets/sheet2.xml").unwrap()).unwrap();
        assert!(sheet2.contains("Theoretical Quantile"));
        assert!(sheet2.contains("Observed Value"));
        assert!(sheet2.contains("<v>-1.28</v>"));
        assert!(sheet2.contains("<v>2.6</v>"));
        assert!(sheet2.contains("Chart kind: Q-Q Plot"));
    }
}
