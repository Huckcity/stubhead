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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChartKind {
    Bar,
    Line,
    Histogram,
    Scatter,
    /// Boxplot: each series is one group with `y = [whisker_lo, q1, median, q3, whisker_hi]`
    /// and optional outlier values in `x`.
    Boxplot,
    /// Normal Q-Q plot: `x` = theoretical normal quantiles, `y` = observed sorted values.
    QqPlot,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ChartSeries {
    pub name: String,
    /// Category or bin labels (used for Bar, Line, Histogram); empty for Scatter.
    pub categories: Vec<String>,
    /// X coordinates (Scatter, numeric Line, or Histogram bin midpoints).
    pub x: Vec<f64>,
    /// Y coordinates (counts, percentages, means, or scatter Y values).
    pub y: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub kind: ChartKind,
    pub title: String,
    pub subtitle: Option<String>,
    pub x_label: String,
    pub y_label: String,
    pub series: Vec<ChartSeries>,
}

impl Chart {
    pub fn new(
        kind: ChartKind,
        title: impl Into<String>,
        x_label: impl Into<String>,
        y_label: impl Into<String>,
    ) -> Self {
        Chart {
            kind,
            title: title.into(),
            subtitle: None,
            x_label: x_label.into(),
            y_label: y_label.into(),
            series: Vec::new(),
        }
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn with_series(mut self, series: ChartSeries) -> Self {
        self.series.push(series);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum OutputItem {
    Table(Table),
    /// Structured chart specification rendered as SVG / HTML / SPV chart member.
    Chart(Chart),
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
