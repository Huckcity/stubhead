//! Statistical procedures.
//!
//! `dispatch` maps a parsed command to a statistical procedure. Procedures read
//! the active dataset and push tables/charts into the session's output; they
//! never mutate case data (temporary transformations belong to the syntax
//! engine).

use stubhead_core::{Command, Result, Session, Token, TokenKind};

mod complex_samples;
mod correlations;
mod coxreg;
mod crosstabs;
mod data;
mod descriptives;
pub mod dist;
mod examine;
mod factor;
mod frequencies;
mod glm;
mod graph;
mod linalg;
mod logistic;
mod means;
mod mixed;
mod oneway;
mod partial_corr;
mod regression;
mod reliability;
mod roc;
mod survival;
mod ttest;
pub mod xtab_measures;

pub use crosstabs::CountRule;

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
        "PARTIAL" | "PARTIAL CORR" => {
            partial_corr::run(session, command)?;
            Ok(true)
        }
        "REGRESSION" => {
            regression::run(session, command)?;
            Ok(true)
        }
        "MEANS" => {
            means::run(session, command)?;
            Ok(true)
        }
        "ONEWAY" => {
            oneway::run(session, command)?;
            Ok(true)
        }
        "EXAMINE" => {
            examine::run(session, command)?;
            Ok(true)
        }
        "GLM" | "UNIANOVA" => {
            glm::run(session, command)?;
            Ok(true)
        }
        "LOGISTIC" | "LOGISTIC REGRESSION" => {
            logistic::run(session, command)?;
            Ok(true)
        }
        "FACTOR" => {
            factor::run(session, command)?;
            Ok(true)
        }
        "GRAPH" => {
            graph::run(session, command)?;
            Ok(true)
        }
        "CTABLES" => {
            stubhead_ctables::run(session, command)?;
            Ok(true)
        }
        "RELIABILITY" => {
            reliability::run(session, command)?;
            Ok(true)
        }
        "KM" => {
            survival::run(session, command)?;
            Ok(true)
        }
        "COXREG" => {
            coxreg::run(session, command)?;
            Ok(true)
        }
        "MIXED" => {
            mixed::run(session, command)?;
            Ok(true)
        }
        "CSDESCRIPTIVES" => {
            complex_samples::run(session, command)?;
            Ok(true)
        }
        "ROC" => {
            roc::run(session, command)?;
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
