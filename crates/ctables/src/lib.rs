//! Custom Tables (`CTABLES`) stub-and-banner table engine.
//!
//! Parses and executes SPSS `CTABLES` commands (stubs, banners, stacking `+`,
//! nesting `>`, crossing `BY`, totals/subtotals, summary statistics,
//! `PCOMPUTE` net boxes, weights, and column-proportion significance tests).

use stubhead_core::{Command, Error, Result, Session};

pub fn run(_session: &mut Session, _command: &Command) -> Result<()> {
    Err(Error::semantic("CTABLES not yet implemented"))
}
