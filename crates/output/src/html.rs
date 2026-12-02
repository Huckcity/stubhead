//! HTML export for the output IR and for whole documents.

use stubhead_core::{Cell, Chart, OutputItem, Table};

use crate::charts::chart_to_svg;
use crate::doc::{DocItem, Document};

pub fn cell_text(cell: &Cell) -> String {
    match cell {
        Cell::Num(v, d) => crate::spss_number(*v, *d),
        Cell::Text(s) => s.clone(),
        Cell::Empty => String::new(),
    }
}

pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Renders one table, including its footnotes, as an HTML fragment.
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
            match cell {
                Cell::Num(..) => {
                    out.push_str("<td class=\"num\">");
                }
                _ => out.push_str("<td>"),
            }
            out.push_str(&html_escape(&cell_text(cell)));
            out.push_str("</td>");
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</tbody>\n</table>\n");
    if !table.footnotes.is_empty() {
        out.push_str("<div class=\"sh-footnotes\"><ol>");
        for note in &table.footnotes {
            out.push_str("<li>");
            out.push_str(&html_escape(note));
            out.push_str("</li>");
        }
        out.push_str("</ol></div>\n");
    }
    out
}

/// Renders one chart as an accessible `<figure class="sh-chart">` wrapping an
/// inline `<svg>` and `<figcaption>`.
pub fn chart_to_html(chart: &Chart) -> String {
    let mut out = String::new();
    out.push_str("<figure class=\"sh-chart\">\n");
    out.push_str(&chart_to_svg(chart));
    out.push_str("\n<figcaption>");
    out.push_str(&html_escape(&chart.title));
    if let Some(sub) = chart.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(" — ");
        out.push_str(&html_escape(sub));
    }
    out.push_str("</figcaption>\n</figure>\n");
    out
}

/// Renders a flat output stream as an HTML fragment.
pub fn items_to_html(items: &[OutputItem]) -> String {
    let mut out = String::new();
    for item in items {
        match item {
            OutputItem::Table(table) => out.push_str(&table_to_html(table)),
            OutputItem::Text(text) => {
                out.push_str("<pre class=\"sh-log\">");
                out.push_str(&html_escape(text));
                out.push_str("</pre>\n");
            }
            OutputItem::Chart(chart) => out.push_str(&chart_to_html(chart)),
            OutputItem::PageBreak => out.push_str("<div class=\"sh-page-break\"></div>\n"),
        }
    }
    out
}

/// Renders a whole document as a standalone HTML page, preserving headings,
/// text, tables, charts, footnotes and page breaks.
pub fn document_to_html(doc: &Document) -> String {
    let mut body = String::new();
    for item in &doc.items {
        match item {
            DocItem::Heading(heading) => {
                let level = heading.level.clamp(1, 4) + 1;
                body.push_str(&format!("<h{level}>"));
                body.push_str(&html_escape(&heading.label));
                body.push_str(&format!("</h{level}>\n"));
            }
            DocItem::Text(text) => {
                body.push_str("<pre class=\"sh-log\">");
                body.push_str(&html_escape(text));
                body.push_str("</pre>\n");
            }
            DocItem::Table(table) => body.push_str(&table_to_html(table)),
            DocItem::Chart(chart) => body.push_str(&chart_to_html(chart)),
            DocItem::PageBreak => body.push_str("<div class=\"sh-page-break\"></div>\n"),
        }
    }

    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<title>Stubhead output</title>\n<style>\n\
body {{ font-family: system-ui, sans-serif; margin: 1.5rem; color: #1c1917; background: #fff; }}\n\
table.sh-table {{ border-collapse: collapse; margin: 1rem 0 2rem; min-width: 40%; max-width: 100%; }}\n\
table.sh-table caption {{ text-align: left; font-weight: 600; padding-bottom: .5rem; }}\n\
table.sh-table th, table.sh-table td {{ border: 1px solid #bbb; padding: .25rem .5rem; }}\n\
table.sh-table th {{ background: #f2f2f2; }}\n\
table.sh-table td.num {{ text-align: right; font-variant-numeric: tabular-nums; }}\n\
.sh-footnotes {{ font-size: .9rem; color: #333; margin-top: -1.5rem; margin-bottom: 2rem; }}\n\
.sh-chart {{ margin: 1.5rem 0 2rem; max-width: 760px; }}\n\
.sh-chart svg {{ display: block; width: 100%; max-width: 100%; height: auto; }}\n\
.sh-chart figcaption {{ font-size: .9rem; color: #57534e; margin-top: .5rem; }}\n\
.sh-log {{ font-family: ui-monospace, monospace; white-space: pre-wrap; }}\n\
.sh-page-break {{ border-top: 1px dashed #999; margin: 2rem 0; }}\n\
</style>\n</head>\n<body>\n{body}</body>\n</html>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Heading;

    fn table() -> Table {
        let mut t = Table::new("T", vec!["A".into(), "B".into()]);
        t.push_row(vec![Cell::Num(1.25, 2), Cell::Text("<script>".into())]);
        t.footnotes.push("note & more".into());
        t
    }

    #[test]
    fn footnotes_and_escaping() {
        let html = table_to_html(&table());
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("sh-footnotes"));
        assert!(html.contains("note &amp; more"));
        assert!(html.contains("1.25"));
    }

    #[test]
    fn document_has_headings_and_multiple_tables() {
        let doc = Document::new()
            .with(DocItem::Heading(Heading {
                label: "First & best".into(),
                command: None,
                level: 1,
            }))
            .with(DocItem::Table(table()))
            .with(DocItem::PageBreak)
            .with(DocItem::Text("log <line>".into()))
            .with(DocItem::Table(table()));
        let html = document_to_html(&doc);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<h2>First &amp; best</h2>"));
        assert_eq!(html.matches("<table class=\"sh-table\">").count(), 2);
        assert!(html.contains("log &lt;line&gt;"));
    }

    #[test]
    fn html_embeds_svg_chart_and_escapes_title() {
        use stubhead_core::{ChartKind, ChartSeries};
        let chart = Chart::new(
            ChartKind::Bar,
            "Revenue <script>alert(1)</script>",
            "Quarter",
            "USD",
        )
        .with_subtitle("2026 & beyond")
        .with_series(ChartSeries {
            name: "Actual".into(),
            categories: vec!["Q1".into(), "Q2".into()],
            x: vec![],
            y: vec![120.0, 150.0],
        });
        let doc = Document::new().with(DocItem::Chart(chart));
        let html = document_to_html(&doc);
        assert!(html.contains("<figure class=\"sh-chart\">"));
        assert!(html.contains("<svg "));
        assert!(html.contains("data-value=\"150\""));
        assert!(!html.contains("<script>"));
        assert!(html.contains("2026 &amp; beyond"));
        assert!(html.contains(".sh-chart svg"));
    }
}
