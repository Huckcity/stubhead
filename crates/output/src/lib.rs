//! Output engine: exporters for the output IR and the SPV viewer format.
//!
//! * CSV in the shape PSPP's `-O format=csv` produces.
//! * HTML fragments and standalone documents.
//! * XLSX workbooks, one sheet per table.
//! * `.spv` read and write, including the light pivot-table binary member.

use stubhead_core::{OutputItem, Table};

pub mod charts;
pub mod doc;
pub mod html;
pub mod light;
pub mod pdf;
pub mod spv;
pub mod xlsx;
pub mod xml;
pub mod zip;

pub use charts::{chart_to_svg, chart_to_svg_sized};
pub use doc::{DocItem, Document, Heading};
pub use html::{
    cell_text, chart_to_html, document_to_html, html_escape, items_to_html, table_to_html,
};
pub use pdf::{write_pdf, write_pdf_file};
pub use spv::{read_spv, read_spv_file, write_spv, write_spv_file};
pub use xlsx::{write_xlsx, write_xlsx_file};

/// SPSS prints numbers without a leading zero (`.50`, `-.03`) and system
/// missing as `.`.
pub fn spss_number(value: f64, decimals: u8) -> String {
    if !value.is_finite() {
        return ".".to_string();
    }
    let d = decimals as usize;
    let factor = 10f64.powi(d as i32);
    let scaled = (value * factor).abs();
    let rounded = if scaled.is_finite() {
        (scaled + 0.5).floor() / factor * value.signum()
    } else {
        value
    };
    let mut body = format!("{:.*}", d, rounded.abs());
    if rounded.is_sign_negative() && rounded != 0.0 {
        body.insert(0, '-');
    }
    if body.starts_with("0.") {
        body.remove(0);
    } else if body.starts_with("-0.") {
        body.remove(1);
    }
    body
}

/// Render one table as RFC 4180 CSV with a `Table: <title>` header line, the
/// shape PSPP's `-O format=csv` produces.
pub fn table_to_csv(table: &Table) -> String {
    let mut out = String::new();
    out.push_str("Table: ");
    out.push_str(&table.title);
    out.push('\n');
    if !table.column_titles.is_empty() {
        out.push_str(&table.column_titles.join(","));
        out.push('\n');
    }
    for row in &table.rows {
        let line: Vec<String> = row.iter().map(cell_text).map(csv_escape).collect();
        out.push_str(&line.join(","));
        out.push('\n');
    }
    out
}

pub fn items_to_csv(items: &[OutputItem]) -> String {
    let mut out = String::new();
    for item in items {
        match item {
            OutputItem::Table(t) => {
                out.push_str(&table_to_csv(t));
                out.push('\n');
            }
            OutputItem::Text(s) => {
                out.push_str(s);
                out.push('\n');
            }
            OutputItem::Chart(c) => {
                out.push_str("Chart: ");
                out.push_str(&c.title);
                out.push('\n');
            }
            OutputItem::PageBreak => {}
        }
    }
    out
}

fn csv_escape(s: String) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stubhead_core::{Cell, OutputItem, Table};

    #[test]
    fn csv_has_table_header_and_numbers() {
        let mut t = Table::new("Descriptive Statistics", vec!["N".into(), "Mean".into()]);
        t.push_row(vec![Cell::Num(5.0, 0), Cell::Num(2.5, 2)]);
        let csv = table_to_csv(&t);
        assert!(csv.starts_with("Table: Descriptive Statistics\nN,Mean\n"));
        assert!(csv.contains("5,2.50"));
    }

    #[test]
    fn spss_number_style() {
        assert_eq!(spss_number(0.5, 2), ".50");
        assert_eq!(spss_number(-0.031, 2), "-.03");
        assert_eq!(spss_number(0.0, 2), ".00");
        assert_eq!(spss_number(7.07, 2), "7.07");
        assert_eq!(spss_number(500.0, 0), "500");
        assert_eq!(spss_number(f64::NAN, 2), ".");
    }

    #[test]
    fn csv_escapes_commas() {
        let mut t = Table::new("x", vec!["a".into()]);
        t.push_row(vec![Cell::Text("a,b".into())]);
        assert!(table_to_csv(&t).contains("\"a,b\""));
    }

    #[test]
    fn csv_ignores_headings() {
        let doc = Document::new()
            .with(DocItem::text("log line"))
            .with(DocItem::Heading(Heading {
                label: "Section".into(),
                command: None,
                level: 1,
            }));
        let items = doc.to_output_items();
        assert_eq!(items_to_csv(&items), "log line\n");
    }

    #[test]
    fn document_api_round_trips_output_items() {
        let mut t = Table::new("t", vec!["a".into()]);
        t.push_row(vec![Cell::Num(1.0, 0)]);
        let items = vec![OutputItem::Table(t), OutputItem::PageBreak];
        let doc = Document::from(items.clone());
        assert_eq!(doc.to_output_items(), items);
    }
}
