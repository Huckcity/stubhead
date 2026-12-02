//! A running session: datasets, output and settings.
//!
//! Procedures and transformations both operate on a `Session`; that keeps the
//! syntax engine and the statistics engine decoupled.

use crate::{Chart, Dataset, OutputItem, Result, Table};

#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// Include user-missing values in procedures (SPSS `MISSING=INCLUDE`).
    pub include_user_missing: bool,
    /// Decimal separator for output.
    pub decimal_char: char,
}

pub struct Session {
    pub datasets: Vec<(String, Dataset)>,
    pub active: usize,
    pub output: Vec<OutputItem>,
    pub log: Vec<String>,
    pub settings: Settings,
}

impl Session {
    pub fn new(dataset: Dataset) -> Self {
        Session {
            datasets: vec![("$DATASET1".to_string(), dataset)],
            active: 0,
            output: Vec::new(),
            log: Vec::new(),
            settings: Settings {
                include_user_missing: false,
                decimal_char: '.',
            },
        }
    }

    pub fn active(&self) -> &Dataset {
        &self.datasets[self.active].1
    }

    pub fn active_mut(&mut self) -> &mut Dataset {
        &mut self.datasets[self.active].1
    }

    pub fn emit(&mut self, item: OutputItem) {
        self.output.push(item);
    }

    pub fn table(&mut self, table: Table) {
        self.output.push(OutputItem::Table(table));
    }

    pub fn chart(&mut self, chart: Chart) {
        self.output.push(OutputItem::Chart(chart));
    }

    pub fn text(&mut self, text: impl Into<String>) {
        self.output.push(OutputItem::Text(text.into()));
    }

    pub fn note(&mut self, text: impl Into<String>) {
        self.log.push(text.into());
    }

    pub fn take_output(&mut self) -> Vec<OutputItem> {
        std::mem::take(&mut self.output)
    }

    /// Register a new dataset and make it active.
    pub fn add_dataset(&mut self, name: impl Into<String>, dataset: Dataset) {
        self.datasets.push((name.into(), dataset));
        self.active = self.datasets.len() - 1;
    }

    pub fn select_dataset(&mut self, name: &str) -> Result<()> {
        let wanted = name.trim_matches('\'').to_ascii_uppercase();
        if let Some(idx) = self
            .datasets
            .iter()
            .position(|(n, _)| n.eq_ignore_ascii_case(&wanted))
        {
            self.active = idx;
            Ok(())
        } else {
            Err(crate::Error::semantic(format!("dataset {name} not found")))
        }
    }
}
