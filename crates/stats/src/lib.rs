//! Statistical procedures.
//!
//! `dispatch` maps a parsed command to an M1 procedure. Procedures read the
//! active dataset and push tables into the session's output; they never mutate
//! case data (temporary transformations belong to the syntax engine).

use stubhead_core::{Command, Result, Session, Token, TokenKind};

mod correlations;
mod crosstabs;
mod data;
mod descriptives;
mod dist;
mod frequencies;
mod regression;
mod ttest;

pub fn dispatch(session: &mut Session, command: &Command) -> Result<bool> {
    match command.name.as_str() {
        "DESCRIPTIVES" => {
            descriptives::run(session, command)?;
            Ok(true)
        }
        "FREQUENCIES" => {
            frequencies::run(session, command)?;
            Ok(true)
        }
        "CROSSTABS" => {
            crosstabs::run(session, command)?;
            Ok(true)
        }
        "T-TEST" => {
            ttest::run(session, command)?;
            Ok(true)
        }
        // Some lexers split `T-TEST` into `T`, `-`, `TEST`. Accept that shape
        // so the procedure still runs when the syntax layer hands it over.
        "T" => {
            let Some(tokens) = split_ttest(command) else {
                return Ok(false);
            };
            let stripped = Command {
                name: "T-TEST".into(),
                tokens,
                line: command.line,
            };
            ttest::run(session, &stripped)?;
            Ok(true)
        }
        "CORRELATIONS" => {
            correlations::run(session, command)?;
            Ok(true)
        }
        "REGRESSION" => {
            regression::run(session, command)?;
            Ok(true)
        }
        "CTABLES" => {
            stubhead_ctables::run(session, command)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Strip the `- TEST` prefix a lexer may leave after splitting `T-TEST`.
fn split_ttest(command: &Command) -> Option<Vec<Token>> {
    let mut tokens = command.tokens.iter();
    let dash = tokens.next()?;
    let test = tokens.next()?;
    if matches!(dash.kind, TokenKind::Punct('-')) && test.is_word("TEST") {
        Some(tokens.cloned().collect())
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
