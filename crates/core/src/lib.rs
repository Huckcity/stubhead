//! Frozen contracts for the Stubhead platform.
//!
//! Only the orchestrator may change this crate. Workstreams build against it and
//! propose changes through `docs/WORKSTREAMS.md`.

pub mod error;
pub mod format;
pub mod model;
pub mod output;
pub mod session;
pub mod syntax;

pub use error::{Error, Result};
pub use format::{Format, FormatKind};
pub use model::{
    Alignment, Column, ColumnValues, Dataset, Dictionary, Measure, MissingRules, MrLabelSource,
    MrSet, MrSetKind, Role, Value, ValueLabelSet, VarType, Variable,
};
pub use output::{Cell, Chart, ChartKind, ChartSeries, OutputItem, OutputSink, Table, VecSink};
pub use session::{FileAccess, FileOp, Session, Settings};
pub use syntax::{Command, Token, TokenKind};
