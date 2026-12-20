//! A running session: datasets, output and settings.
//!
//! Procedures and transformations both operate on a `Session`; that keeps the
//! syntax engine and the statistics engine decoupled.

use std::path::{Path, PathBuf};

use crate::{Chart, Dataset, Error, OutputItem, Result, Table};

/// Whether a file operation reads or writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOp {
    Read,
    Write,
}

/// What syntax may do with the filesystem.
///
/// Every file the syntax engine opens (GET, DATA LIST FILE=, MATCH FILES,
/// APPLY DICTIONARY, SYSFILE INFO, MATRIX DATA, MGET, MSAVE, MCONVERT, EXPORT,
/// ...) is checked against this policy first. The hosted workbench (`stubhead
/// run --data`) and the CLI's licence gate deny file access; scripts and tests
/// that build a session directly get [`FileAccess::Allowed`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FileAccess {
    #[default]
    Allowed,
    /// Syntax may not read or write files, except reading `readable`.
    Denied {
        /// Shown to the user after the refused operation.
        reason: String,
        /// Canonical paths syntax may still read (the `--data` dataset).
        readable: Vec<PathBuf>,
    },
}

impl FileAccess {
    /// Deny all file access with `reason`.
    pub fn denied(reason: impl Into<String>) -> Self {
        FileAccess::Denied {
            reason: reason.into(),
            readable: Vec::new(),
        }
    }

    pub fn is_allowed(&self) -> bool {
        matches!(self, FileAccess::Allowed)
    }

    /// `Ok` when syntax may perform `op` on `path`.
    pub fn check(&self, op: FileOp, path: &Path) -> Result<()> {
        let FileAccess::Denied { reason, readable } = self else {
            return Ok(());
        };
        if op == FileOp::Read
            && !readable.is_empty()
            && let Ok(canonical) = std::fs::canonicalize(path)
            && readable.contains(&canonical)
        {
            return Ok(());
        }
        let verb = match op {
            FileOp::Read => "read",
            FileOp::Write => "write",
        };
        Err(Error::Other(format!(
            "cannot {verb} {}: {reason}",
            path.display()
        )))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// Include user-missing values in procedures (SPSS `MISSING=INCLUDE`).
    pub include_user_missing: bool,
    /// Decimal separator for output.
    pub decimal_char: char,
    /// Decimal places of `SET FORMAT` (F8.2 by default). PSPP shows
    /// measures of association with these decimals.
    pub format_decimals: u8,
}

pub struct Session {
    pub datasets: Vec<(String, Dataset)>,
    pub active: usize,
    pub output: Vec<OutputItem>,
    pub log: Vec<String>,
    pub settings: Settings,
    /// Filesystem policy for syntax; see [`FileAccess`].
    pub file_access: FileAccess,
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
                format_decimals: 2,
            },
            file_access: FileAccess::Allowed,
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
