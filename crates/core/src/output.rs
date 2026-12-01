//! Output IR shared by procedures, exporters and the viewer.

use crate::Result;

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    /// Numeric value with the display decimals chosen by the procedure.
    Num(f64, u8),
    Text(String),
    Empty,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Table {
    pub title: String,
    pub column_titles: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    /// SPSS-style footnotes, printed below the table.
    pub footnotes: Vec<String>,
}

impl Table {
    pub fn new(title: impl Into<String>, column_titles: Vec<String>) -> Self {
        Table {
            title: title.into(),
            column_titles,
            rows: Vec::new(),
            footnotes: Vec::new(),
        }
    }

    pub fn push_row(&mut self, row: Vec<Cell>) {
        self.rows.push(row);
    }

    pub fn with_footnote(mut self, note: impl Into<String>) -> Self {
        self.footnotes.push(note.into());
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum OutputItem {
    Table(Table),
    /// Free text, e.g. log lines (`Table: Reading free-form data from INLINE.`)
    Text(String),
    /// Page break / new output page.
    PageBreak,
}

pub trait OutputSink {
    fn emit(&mut self, item: OutputItem) -> Result<()>;
}

#[derive(Clone, Debug, Default)]
pub struct VecSink {
    pub items: Vec<OutputItem>,
}

impl OutputSink for VecSink {
    fn emit(&mut self, item: OutputItem) -> Result<()> {
        self.items.push(item);
        Ok(())
    }
}
