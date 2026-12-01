//! Exporters for the output IR: CSV (PSPP-compatible), HTML and JSON.

use stubhead_core::{Cell, OutputItem, Table};

fn cell_text(cell: &Cell) -> String {
    match cell {
        Cell::Num(v, d) => format!("{:.1$}", v, *d as usize),
        Cell::Text(s) => s.clone(),
        Cell::Empty => String::new(),
    }
}

/// Render one table as RFC 4180 CSV with a `Table: <title>` header line, the
/// shape PSPP's `-O format=csv` produces.
pub fn table_to_csv(table: &Table) -> String {
    let mut out = String::new();
    out.push_str("Table: ");
    out.push_str(&table.title);
    out.push('\n');
    out.push_str(&table.column_titles.join(","));
    out.push('\n');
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

pub fn table_to_html(table: &Table) -> String {
    let mut out = String::new();
    out.push_str("<table class=\"sh-table\">\n<caption>");
    out.push_str(&html_escape(&table.title));
    out.push_str("</caption>\n<thead><tr>");
    for title in &table.column_titles {
        out.push_str("<th>");
        out.push_str(&html_escape(title));
        out.push_str("</th>");
    }
    out.push_str("</tr></thead>\n<tbody>\n");
    for row in &table.rows {
        out.push_str("<tr>");
        for cell in row {
            let class = match cell {
                Cell::Num(..) => " class=\"num\"",
                _ => "",
            };
            out.push_str(&format!("<td{class}>"));
            out.push_str(&html_escape(&cell_text(cell)));
            out.push_str("</td>");
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</tbody>\n</table>\n");
    out
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_has_table_header_and_numbers() {
        let mut t = Table::new("Descriptive Statistics", vec!["N".into(), "Mean".into()]);
        t.push_row(vec![Cell::Num(5.0, 0), Cell::Num(2.5, 2)]);
        let csv = table_to_csv(&t);
        assert!(csv.starts_with("Table: Descriptive Statistics\nN,Mean\n"));
        assert!(csv.contains("5,2.50"));
    }

    #[test]
    fn csv_escapes_commas() {
        let mut t = Table::new("x", vec!["a".into()]);
        t.push_row(vec![Cell::Text("a,b".into())]);
        assert!(table_to_csv(&t).contains("\"a,b\""));
    }
}
