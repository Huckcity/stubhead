//! Document model for the SPV/XLSX/HTML exporters.
//!
//! [`stubhead_core::Table`] has no notion of headings or page breaks, so the
//! output engine uses [`Document`] for the full viewer document and can convert
//! to and from a plain `Vec<OutputItem>` for sinks that only know the core IR.

use stubhead_core::{Chart, OutputItem, Table};

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Heading {
    pub label: String,
    /// Locale-invariant procedure id, e.g. `Descriptives`.
    pub command: Option<String>,
    /// 1 for a section heading directly below the document root.
    pub level: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DocItem {
    Heading(Heading),
    Text(String),
    Table(Table),
    Chart(Chart),
    PageBreak,
}

impl DocItem {
    pub fn heading(level: u8, label: impl Into<String>) -> Self {
        DocItem::Heading(Heading {
            label: label.into(),
            command: None,
            level,
        })
    }

    pub fn text(text: impl Into<String>) -> Self {
        DocItem::Text(text.into())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    pub items: Vec<DocItem>,
}

impl Document {
    pub fn new() -> Self {
        Document { items: Vec::new() }
    }

    pub fn push(&mut self, item: DocItem) {
        self.items.push(item);
    }

    pub fn with(mut self, item: DocItem) -> Self {
        self.items.push(item);
        self
    }

    pub fn tables(&self) -> impl Iterator<Item = &Table> {
        self.items.iter().filter_map(|item| match item {
            DocItem::Table(table) => Some(table),
            _ => None,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Builds a document from a flat output stream.  Tables and text are
    /// appended in order; page breaks are preserved.
    pub fn from_output_items(items: &[OutputItem]) -> Self {
        let mut doc = Document::new();
        for item in items {
            doc.items.push(match item {
                OutputItem::Table(t) => DocItem::Table(t.clone()),
                OutputItem::Chart(c) => DocItem::Chart(c.clone()),
                OutputItem::Text(s) => DocItem::Text(s.clone()),
                OutputItem::PageBreak => DocItem::PageBreak,
            });
        }
        doc
    }

    /// Drops headings and returns the plain output stream.
    pub fn to_output_items(&self) -> Vec<OutputItem> {
        let mut out = Vec::new();
        for item in &self.items {
            match item {
                DocItem::Table(t) => out.push(OutputItem::Table(t.clone())),
                DocItem::Chart(c) => out.push(OutputItem::Chart(c.clone())),
                DocItem::Text(s) => out.push(OutputItem::Text(s.clone())),
                DocItem::PageBreak => out.push(OutputItem::PageBreak),
                DocItem::Heading(_) => {}
            }
        }
        out
    }

    /// Splits the document at page breaks, returning one document per page.
    pub fn pages(&self) -> Vec<Document> {
        let mut pages = Vec::new();
        let mut current = Document::new();
        for item in &self.items {
            match item {
                DocItem::PageBreak => {
                    if !current.items.is_empty() {
                        pages.push(current);
                        current = Document::new();
                    }
                }
                other => current.items.push(other.clone()),
            }
        }
        if !current.items.is_empty() {
            pages.push(current);
        }
        pages
    }
}

impl From<Vec<OutputItem>> for Document {
    fn from(items: Vec<OutputItem>) -> Self {
        Document::from_output_items(&items)
    }
}

impl From<&[OutputItem]> for Document {
    fn from(items: &[OutputItem]) -> Self {
        Document::from_output_items(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stubhead_core::Cell;

    #[test]
    fn converts_output_items_both_ways() {
        let mut table = Table::new("t", vec!["a".into()]);
        table.push_row(vec![Cell::Num(1.0, 0)]);
        let items = vec![
            OutputItem::Text("hello".into()),
            OutputItem::Table(table.clone()),
            OutputItem::PageBreak,
        ];
        let doc = Document::from_output_items(&items);
        assert_eq!(doc.to_output_items(), items);
    }

    #[test]
    fn page_split() {
        let doc = Document::new()
            .with(DocItem::text("a"))
            .with(DocItem::PageBreak)
            .with(DocItem::text("b"));
        let pages = doc.pages();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[1].items, vec![DocItem::text("b")]);
    }
}
