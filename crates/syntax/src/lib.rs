//! SPSS syntax engine: tokenizer, parser and command execution.
//!
//! Contract with the rest of the platform:
//! * `run` executes a whole source string against a `core::Session`.
//! * Transformations mutate `session.active_mut()`.
//! * Statistical procedures are delegated to `stubhead_stats::dispatch`.

// Index loops and Default-then-assign are used deliberately where the SPSS
// command tables mirror the specification; keep the correctness lints strict.
#![allow(clippy::needless_range_loop, clippy::field_reassign_with_default)]

use std::collections::HashMap;

use stubhead_core::{
    Column, ColumnValues, Command, Dataset, Error, Format, FormatKind, MissingRules, OutputItem,
    Result, Session, Table, Token, TokenKind, Value, VarType, Variable,
};

pub mod aggregate;
mod auto_format;
pub mod combine;
pub mod commands;
pub mod crosstabs_ext;
mod dates;
pub mod encoding;
pub mod examine_ext;
pub mod excel;
mod excel_write;
pub mod expr;
pub mod factor_matrix;
pub mod files;
pub mod format;
mod fsio;
pub mod grammar;
pub mod impls;
pub mod matrix;
pub mod matrix_lang;
pub mod mrsets;
pub mod npar;
pub mod quick_cluster;
pub mod rank;
pub mod regression_ext;
pub mod spreadsheet;
pub mod tokenizer;
pub mod transforms;
mod translate;

use expr::{Eval, Expr, Val};
use format::format_cell;

/// Execute SPSS source. Output accumulates in `session.output`.
pub fn run(session: &mut Session, source: &str) -> Result<()> {
    let lexed = tokenizer::lex(source)?;
    let commands = split_commands(lexed.tokens);
    let mut rt = Runtime::new(session, lexed.blocks);
    rt.emit_dnl = lexed.dnl_preamble;
    rt.source_lines = lexed.source_lines;
    rt.source_name = infer_cli_source_name();
    rt.exec_commands(&commands)?;
    rt.finish()?;
    if rt.emit_dnl {
        session
            .output
            .insert(0, OutputItem::Text("dnl".to_string()));
    }
    Ok(())
}

fn infer_cli_source_name() -> String {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("run")
        && let Some(path) = args.get(2)
    {
        return std::path::Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(path)
            .to_string();
    }
    String::new()
}

pub(crate) fn csv_escape_diag(raw: &str) -> String {
    if raw.contains(',') || raw.contains('"') || raw.contains('\n') {
        format!("\"{}\"", raw.replace('"', "\"\""))
    } else {
        raw.to_string()
    }
}

/// Split a token stream into commands.  A `BEGIN DATA` block is its own
/// command with an empty name (the token payload carries the block index).
///
/// A command may begin with `+` or `-` (batch syntax marks a new command
/// that way, and SPSS accepts it everywhere); the sign is not part of the
/// name, so it is dropped before the name is taken.
pub fn split_commands(tokens: Vec<Token>) -> Vec<Command> {
    let mut out = Vec::new();
    let mut current: Vec<Token> = Vec::new();
    for token in tokens {
        if matches!(token.kind, TokenKind::End) {
            if let Some(cmd) = command_from(&current) {
                out.push(cmd);
            }
            current.clear();
        } else {
            current.push(token);
        }
    }
    if let Some(cmd) = command_from(&current) {
        out.push(cmd);
    }
    out
}

fn command_from(current: &[Token]) -> Option<Command> {
    let first = current.first()?;
    if matches!(first.kind, TokenKind::Data(_)) {
        return Some(Command {
            name: String::new(),
            line: first.line,
            tokens: current.to_vec(),
        });
    }
    let current = match (&first.kind, current.get(1)) {
        (TokenKind::Punct('+' | '-'), Some(next)) if next.word().is_some() => &current[1..],
        _ => current,
    };
    let first = &current[0];
    Some(match first.word() {
        Some(word) => Command {
            name: word.to_ascii_uppercase(),
            line: first.line,
            tokens: current[1..].to_vec(),
        },
        None => Command {
            name: String::new(),
            line: first.line,
            tokens: current.to_vec(),
        },
    })
}

/// Where the active dataset's cases come from.
#[derive(Clone, Debug, Default)]
pub enum Source {
    #[default]
    None,
    /// Inline data: take the next `BEGIN DATA` block when materializing.
    InlineNext,
    /// A text file on disk (or a file handle).
    TextFile {
        path: String,
        display: String,
        encoding: Option<encoding::TextEncoding>,
    },
    /// Cases are already in the dataset.
    Loaded,
}

#[derive(Clone, Debug)]
pub enum FileMode {
    Text,
    Binary,
}

#[derive(Clone, Debug)]
pub struct FileHandle {
    pub name: String,
    pub path: String,
    pub mode: FileMode,
    pub encoding: Option<encoding::TextEncoding>,
}

/// Delimited (free-format) field parsing configuration.
#[derive(Clone, Debug)]
pub struct Delimited {
    /// How each variable is written in the data. The data are read later than
    /// the command, when `FORMATS` may have changed the print formats.
    pub inputs: Vec<Format>,
    pub soft: String,
    pub hard: String,
    pub quotes: String,
    pub skip: usize,
    pub span: bool,
    /// Number of fields per case established by DATA LIST.
    pub nvars: usize,
    /// `GET DATA` rules: a doubled quote inside a quoted field is one quote,
    /// and with `span` an empty line holds one empty field.
    pub get_data: bool,
}

impl Default for Delimited {
    fn default() -> Self {
        Delimited {
            inputs: Vec::new(),
            soft: " \t".to_string(),
            hard: ",".to_string(),
            quotes: "'\"".to_string(),
            skip: 0,
            span: true,
            nvars: 0,
            get_data: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FixedField {
    pub name: String,
    pub record: usize,
    pub column: usize,
    pub width: usize,
    pub format: Format,
}

/// A parsed data-reading specification attached to a DATA LIST.
#[derive(Clone, Debug)]
pub enum Reader {
    Delimited(Delimited),
    Fixed(Fixed),
}

/// Column-positioned data: `skip` lines first, then `records` lines a case.
#[derive(Clone, Debug)]
pub struct Fixed {
    pub fields: Vec<FixedField>,
    pub skip: usize,
    pub records: usize,
}

/// A per-case instruction queued by a transformation.
#[derive(Clone, Debug)]
pub enum Instr {
    Compute {
        target: String,
        expr: Expr,
    },
    /// `COMPUTE v(i) = expr` for a VECTOR `v`: the members and the index.
    ComputeVector {
        members: Vec<String>,
        index: Expr,
        expr: Expr,
    },
    If {
        cond: Expr,
        then: Vec<Instr>,
        elifs: Vec<(Expr, Vec<Instr>)>,
        els: Vec<Instr>,
    },
    Loop {
        var: String,
        from: Expr,
        to: Expr,
        by: Expr,
        body: Vec<Instr>,
    },
    Recode(RecodeCmd),
    Count {
        target: String,
        /// Variables and the values counted in them, one entry per group.
        groups: Vec<(Vec<String>, Vec<CountPat>)>,
    },
    AutoCode(AutoCodeCmd),
    Print {
        parts: Vec<PrintPart>,
    },
    PrintSpace {
        expr: Expr,
        line: u32,
    },
    Leave {
        vars: Vec<String>,
    },
}

#[derive(Clone, Debug)]
pub enum PrintPart {
    Text(String),
    /// Variable name, whether it prints tightly without separator, and an optional
    /// explicit output format such as `(F5.2)` or `(CCA10.2)`.
    Var(String, bool, Option<Format>),
}

#[derive(Clone, Debug)]
pub struct RecodeCmd {
    pub sources: Vec<String>,
    pub targets: Option<Vec<String>>,
    /// One group of specifications per source variable (they are usually
    /// identical; SOURCE-target mapping is by position).
    pub specs: Vec<RecodeSpec>,
    /// The mappings produce strings.
    pub string_out: bool,
}

#[derive(Clone, Debug)]
pub struct RecodeSpec {
    pub from: RecodeFrom,
    pub to: RecodeTo,
}

#[derive(Clone, Debug)]
pub enum RecodeFrom {
    Value(Value),
    /// `(CONVERT)`: a string value that parses as a number (or is blank).
    Convert,
    Range(f64, f64),
    Sysmis,
    Missing,
    Else,
}

#[derive(Clone, Debug)]
pub enum RecodeTo {
    Value(Value),
    Copy,
    Sysmis,
    Convert,
}

#[derive(Clone, Debug)]
pub enum CountPat {
    Value(Value),
    Range(f64, f64),
    Sysmis,
    Missing,
}

#[derive(Clone, Debug)]
pub struct AutoCodeCmd {
    pub vars: Vec<String>,
    pub targets: Vec<String>,
    pub descend: bool,
    pub print: bool,
    pub group: bool,
    pub blank_missing: bool,
}

pub struct Macro {
    pub name: String,
    pub params: Vec<MacroParam>,
    pub body: String,
    pub start_line: u32,
    pub end_line: u32,
}

pub struct MacroParam {
    pub name: String,
    pub default: Option<String>,
    pub enclose: Option<(char, char)>,
    pub quote: bool,
}

pub struct Snapshot {
    pub dataset: usize,
    pub data: Dataset,
    pub materialized: bool,
    pub instrs: Vec<Instr>,
    pub source: Source,
    /// Mapping from each case in the temporary dataset back to its original case
    /// index in `data` (the permanent dataset), so procedures like `RANK` and
    /// `DESCRIPTIVES /SAVE` can write new variables back to the permanent file.
    pub orig_cases: Vec<usize>,
}

pub struct Runtime<'a> {
    pub session: &'a mut Session,
    pub blocks: Vec<tokenizer::DataBlock>,
    pub block_cursor: usize,
    /// `BEGIN DATA` blocks whose marker command has executed.
    pub ready_blocks: Vec<usize>,
    pub ready_cursor: usize,
    pub source: Source,
    pub materialized: bool,
    pub instrs: Vec<Instr>,
    pub has_data_source: bool,
    pub macro_bodies: HashMap<String, Vec<Token>>,
    pub prog_scratch: HashMap<String, Val>,
    pub scratch_vars: Vec<transforms::ScratchVar>,
    /// Scratch values per case left by the last pass, so a transformation
    /// after SELECT IF still sees what was computed before it.
    pub scratch_rows: Vec<HashMap<String, Val>>,
    pub settings: HashMap<String, String>,
    pub settings_stack: Vec<HashMap<String, String>>,
    pub handles: HashMap<String, FileHandle>,
    pub saved: HashMap<String, Dataset>,
    pub macros: HashMap<String, Macro>,
    pub temporary: Option<Snapshot>,
    pub emit_dnl: bool,
    pub decimal: char,
    pub last_reader: Option<Reader>,
    pub verbose_meta: bool,
    pub debug_expand: bool,
    pub loop_depth: usize,
    pub split_layered: bool,
    pub default_format: Format,
    pub leadzero: bool,
    pub custom_currency: [String; 5],
    pub source_name: String,
    pub source_lines: Vec<String>,
    pub pending_warnings: Vec<String>,
    /// VECTOR declarations: upper-case name → member variables, in order.
    pub vectors: HashMap<String, Vec<String>>,
    /// Override decimal places for `Sig.` columns set by `OUTPUT MODIFY /TABLECELLS SELECT=[SIGNIFICANCE] FORMAT=...`.
    pub output_sig_decimals: Option<usize>,
}

impl<'a> Runtime<'a> {
    pub fn new(session: &'a mut Session, blocks: Vec<tokenizer::DataBlock>) -> Self {
        dates::set_epoch(None);
        Runtime {
            session,
            blocks,
            block_cursor: 0,
            ready_blocks: Vec::new(),
            ready_cursor: 0,
            source: Source::None,
            materialized: true,
            instrs: Vec::new(),
            has_data_source: false,
            macro_bodies: HashMap::new(),
            prog_scratch: HashMap::new(),
            scratch_vars: Vec::new(),
            scratch_rows: Vec::new(),
            settings: {
                let mut m = HashMap::new();
                m.insert("MEXPAND".to_string(), "ON".to_string());
                m.insert("MPRINT".to_string(), "OFF".to_string());
                m.insert("MITERATE".to_string(), "1000".to_string());
                m.insert("MNEST".to_string(), "50".to_string());
                m
            },
            settings_stack: Vec::new(),
            handles: HashMap::new(),
            saved: HashMap::new(),
            macros: HashMap::new(),
            temporary: None,
            emit_dnl: false,
            decimal: '.',
            last_reader: None,
            verbose_meta: false,
            debug_expand: false,
            loop_depth: 0,
            split_layered: true,
            default_format: Format::f8_2(),
            leadzero: false,
            custom_currency: [
                "-,,, ".to_string(),
                "-,,, ".to_string(),
                "-,,, ".to_string(),
                "-,,, ".to_string(),
                "-,,, ".to_string(),
            ],
            source_name: String::new(),
            source_lines: Vec::new(),
            pending_warnings: Vec::new(),
            vectors: HashMap::new(),
            output_sig_decimals: None,
        }
    }

    /// Emit a PSPP-formatted diagnostic (`file:line: severity: msg`), CSV-quoted if needed.
    pub fn emit_diag(&mut self, line: u32, severity: &str, msg: &str) {
        let prefix = if self.source_name.is_empty() || line == 0 {
            String::new()
        } else {
            format!("{}:{line}: ", self.source_name)
        };
        let full = format!("{prefix}{severity}: {msg}");
        self.session.emit(OutputItem::Text(csv_escape_diag(&full)));
    }

    /// Emit a PSPP-formatted diagnostic with line+column span and caret underline.
    pub fn emit_diag_span(
        &mut self,
        line: u32,
        col_start: usize,
        col_end: usize,
        severity: &str,
        msg: &str,
    ) {
        let loc = if self.source_name.is_empty() || line == 0 {
            String::new()
        } else if col_start == col_end {
            format!("{}:{line}.{col_start}: ", self.source_name)
        } else {
            format!("{}:{line}.{col_start}-{line}.{col_end}: ", self.source_name)
        };
        let mut full = format!("{loc}{severity}: {msg}");
        if line >= 1
            && let Some(src_line) = self.source_lines.get((line - 1) as usize)
        {
            let width = col_end.saturating_sub(col_start) + 1;
            let indent = " ".repeat(col_start.saturating_sub(1));
            let underline = if width <= 1 {
                "^".to_string()
            } else {
                format!("^{}", "~".repeat(width - 1))
            };
            full.push_str(&format!(
                "\n{line:>5} | {src_line}\n      | {indent}{underline}"
            ));
        }
        self.session.emit(OutputItem::Text(csv_escape_diag(&full)));
    }

    pub fn data(&self) -> &Dataset {
        &self.session.datasets[self.session.active].1
    }

    /// Check the names in a parsed expression against the active dictionary
    /// and the declared vectors (see [`expr::resolve`]). `creating` lists
    /// variables the command itself creates, such as a COMPUTE target.
    pub fn resolve_expr(&self, e: &mut Expr, creating: &[String]) -> Result<()> {
        let scope = expr::Scope {
            data: self.data(),
            vectors: &self.vectors,
            scratch: &self.scratch_vars,
            creating,
        };
        expr::resolve(e, &scope)
    }

    /// Check the type of a resolved expression against what the command
    /// needs (see [`expr::check_type`]).
    pub fn check_expr(&self, e: &Expr, creating: &[String], want: expr::Want) -> Result<()> {
        let scope = expr::Scope {
            data: self.data(),
            vectors: &self.vectors,
            scratch: &self.scratch_vars,
            creating,
        };
        expr::check_type(e, &scope, want)
    }

    /// What an assignment to `target` needs: a value of the existing
    /// variable's type, or a number for a variable the command creates.
    pub fn target_want<'t>(&self, target: &'t str) -> expr::Want<'t> {
        match self.var_type_of(target) {
            Some(t) if t.is_string() => expr::Want::Value(expr::Ty::String),
            Some(_) => expr::Want::Value(expr::Ty::Number),
            None => expr::Want::NewVariable(target),
        }
    }

    pub fn data_mut(&mut self) -> &mut Dataset {
        &mut self.session.datasets[self.session.active].1
    }

    /// The name commands print for the active file.
    pub fn active_file_name(&self) -> String {
        match &self.source {
            Source::TextFile { display, .. } => display.clone(),
            Source::InlineNext => "INLINE".to_string(),
            Source::None => "INLINE".to_string(),
            Source::Loaded => "INLINE".to_string(),
        }
    }

    /// Apply all queued transformations, reading data first if needed.
    pub fn flush(&mut self) -> Result<()> {
        let done = self.flush_keeping_scratch();
        self.scratch_rows.clear();
        done
    }

    /// [`Self::flush`] for a transformation that needs the data now (SELECT
    /// IF): scratch values stay available to it and to what follows.
    pub fn flush_keeping_scratch(&mut self) -> Result<()> {
        if !self.pending_warnings.is_empty() {
            let drained = std::mem::take(&mut self.pending_warnings);
            for w in drained {
                self.session.emit(OutputItem::Text(w));
            }
        }
        if !self.materialized {
            self.read_source()?;
            self.materialized = true;
        }
        if !self.instrs.is_empty() {
            let instrs = std::mem::take(&mut self.instrs);
            ensure_columns(self.data_mut());
            let lag = self.data().clone();
            // Per-case instructions run case by case, in source order; the
            // bulk AUTORECODE instruction splits the sequence.
            let mut segment: Vec<&Instr> = Vec::new();
            for instr in &instrs {
                if matches!(instr, Instr::AutoCode(_)) {
                    self.run_segment(&segment, &lag)?;
                    segment.clear();
                    self.apply_top_instr(instr, &lag)?;
                } else {
                    segment.push(instr);
                }
            }
            self.run_segment(&segment, &lag)?;
        }
        Ok(())
    }

    fn read_source(&mut self) -> Result<()> {
        let source = self.source.clone();
        match source {
            Source::InlineNext => {
                // The inline file is filled by every `BEGIN DATA` block in the
                // source; each data-reading command consumes the next one.
                let idx = self.block_cursor;
                self.block_cursor += 1;
                let (lines, start_line) = self
                    .blocks
                    .get(idx)
                    .map(|b| (b.lines.clone(), b.start_line))
                    .unwrap_or_default();
                let reader = self.last_reader.clone().ok_or_else(|| {
                    Error::semantic("DATA LIST has no field specification".to_string())
                })?;
                let mut data = Dataset::default();
                std::mem::swap(&mut data, self.data_mut());
                let mut warnings = Vec::new();
                read_records(
                    &mut data,
                    &reader,
                    &lines,
                    self.decimal,
                    &self.source_name,
                    start_line,
                    true,
                    &mut warnings,
                )?;
                *self.data_mut() = data;
                infer_unknown_measures(self.data_mut());
                for w in warnings {
                    self.session.emit(OutputItem::Text(w));
                }
            }
            Source::TextFile { path, encoding, .. } => {
                let bytes = fsio::read_bytes(self.session, &path)?;
                let (text, note) = encoding::decode(&bytes, encoding, &path)?;
                if let Some(note) = note {
                    self.emit_diag(0, "warning", &note);
                }
                let lines = text_lines(&text);
                let reader = self.last_reader.clone().ok_or_else(|| {
                    Error::semantic("DATA LIST has no field specification".to_string())
                })?;
                let mut data = Dataset::default();
                std::mem::swap(&mut data, self.data_mut());
                let mut warnings = Vec::new();
                read_records(
                    &mut data,
                    &reader,
                    &lines,
                    self.decimal,
                    &path,
                    1,
                    false,
                    &mut warnings,
                )?;
                *self.data_mut() = data;
                infer_unknown_measures(self.data_mut());
                for w in warnings {
                    self.session.emit(OutputItem::Text(w));
                }
            }
            Source::None | Source::Loaded => {}
        }
        Ok(())
    }

    fn run_segment(&mut self, segment: &[&Instr], lag: &Dataset) -> Result<()> {
        if segment.is_empty() {
            return Ok(());
        }
        let n = self.data().n_cases();
        // Scratch variables keep their values from one case to the next.
        let mut scratch: HashMap<String, Val> = self
            .scratch_vars
            .iter()
            .map(|v| (v.name.to_ascii_lowercase(), v.initial()))
            .collect();
        let earlier = std::mem::take(&mut self.scratch_rows);
        let mut rows = Vec::new();
        for case in 0..n {
            if let Some(row) = earlier.get(case) {
                scratch.extend(row.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            for instr in segment {
                self.apply_case_instr(instr, case, &mut scratch, lag)?;
            }
            if !scratch.is_empty() {
                rows.push(scratch.clone());
            }
        }
        self.scratch_rows = rows;
        Ok(())
    }

    fn apply_top_instr(&mut self, instr: &Instr, lag: &Dataset) -> Result<()> {
        match instr {
            Instr::AutoCode(cmd) => self.apply_autorecode(cmd, lag),
            Instr::Leave { .. } => Ok(()),
            _ => {
                let n = self.data().n_cases();
                for case in 0..n {
                    let mut scratch = HashMap::new();
                    self.apply_case_instr(instr, case, &mut scratch, lag)?;
                }
                Ok(())
            }
        }
    }

    fn apply_case_instr(
        &mut self,
        instr: &Instr,
        case: usize,
        scratch: &mut HashMap<String, Val>,
        lag: &Dataset,
    ) -> Result<()> {
        match instr {
            Instr::Compute { target, expr } => {
                let value = {
                    let data: &Dataset = self.data();
                    Eval {
                        data,
                        case,
                        scratch,
                        lag: Some(lag),
                        filter_missing: true,
                    }
                    .eval(expr)
                };
                self.assign_target(target, case, value, scratch)
            }
            Instr::ComputeVector {
                members,
                index,
                expr,
            } => {
                let (i, value) = {
                    let data: &Dataset = self.data();
                    let ev = Eval {
                        data,
                        case,
                        scratch,
                        lag: Some(lag),
                        filter_missing: true,
                    };
                    (ev.eval(index).as_num(), ev.eval(expr))
                };
                // PSPP leaves the case alone when the index is out of range.
                if !i.is_nan() && i >= 1.0 && i < members.len() as f64 + 1.0 {
                    self.assign_target(&members[i as usize - 1], case, value, scratch)?;
                }
                Ok(())
            }
            Instr::If {
                cond,
                then,
                elifs,
                els,
            } => {
                let value = {
                    let data: &Dataset = self.data();
                    Eval {
                        data,
                        case,
                        scratch,
                        lag: Some(lag),
                        filter_missing: true,
                    }
                    .eval(cond)
                };
                if expr::truthy(&value) {
                    for nested in then {
                        self.apply_case_instr(nested, case, scratch, lag)?;
                    }
                } else {
                    let mut done = false;
                    for (c, body) in elifs {
                        let v = {
                            let data: &Dataset = self.data();
                            Eval {
                                data,
                                case,
                                scratch,
                                lag: Some(lag),
                                filter_missing: false,
                            }
                            .eval(c)
                        };
                        if expr::truthy(&v) {
                            for nested in body {
                                self.apply_case_instr(nested, case, scratch, lag)?;
                            }
                            done = true;
                            break;
                        }
                    }
                    if !done {
                        for nested in els {
                            self.apply_case_instr(nested, case, scratch, lag)?;
                        }
                    }
                }
                Ok(())
            }
            Instr::Loop {
                var,
                from,
                to,
                by,
                body,
            } => {
                let from_v = {
                    let data: &Dataset = self.data();
                    Eval {
                        data,
                        case,
                        scratch,
                        lag: Some(lag),
                        filter_missing: false,
                    }
                    .eval(from)
                };
                let to_v = {
                    let data: &Dataset = self.data();
                    Eval {
                        data,
                        case,
                        scratch,
                        lag: Some(lag),
                        filter_missing: false,
                    }
                    .eval(to)
                };
                let by_v = {
                    let data: &Dataset = self.data();
                    Eval {
                        data,
                        case,
                        scratch,
                        lag: Some(lag),
                        filter_missing: false,
                    }
                    .eval(by)
                };
                let start = from_v.as_num();
                let end = to_v.as_num();
                let step = by_v.as_num();
                let step = if step == 0.0 || step.is_nan() {
                    1.0
                } else {
                    step
                };
                let mut value = start;
                let mut guard = 0;
                while (step > 0.0 && value <= end) || (step < 0.0 && value >= end) {
                    self.assign_target(var, case, Val::Num(value), scratch)?;
                    for nested in body {
                        self.apply_case_instr(nested, case, scratch, lag)?;
                    }
                    value += step;
                    guard += 1;
                    if guard > 1_000_000 {
                        break;
                    }
                }
                Ok(())
            }
            Instr::Recode(cmd) => self.apply_recode_case(cmd, case, scratch, lag),
            Instr::Count { target, groups } => {
                let mut count = 0.0;
                for (vars, patterns) in groups {
                    for name in vars {
                        let v = Eval {
                            data: self.data(),
                            case,
                            scratch,
                            lag: Some(lag),
                            filter_missing: false,
                        }
                        .eval(&Expr::Var(name.clone()));
                        if patterns
                            .iter()
                            .any(|pat| count_matches(self.data(), name, &v, pat))
                        {
                            count += 1.0;
                        }
                    }
                }
                self.assign_target(target, case, Val::Num(count), scratch)
            }
            Instr::Print { parts } => {
                let mut line = String::new();
                for part in parts {
                    match part {
                        PrintPart::Text(text) => {
                            if !line.is_empty() && !line.ends_with(' ') {
                                line.push(' ');
                            }
                            line.push_str(text);
                        }
                        PrintPart::Var(name, tight, explicit_fmt)
                            if transforms::is_scratch(name) =>
                        {
                            if !*tight && !line.is_empty() && !line.ends_with([' ', '-']) {
                                line.push(' ');
                            }
                            let format = self.scratch_var(name).map(|s| s.format);
                            let format = explicit_fmt.or(format).unwrap_or(Format::f8_2());
                            match scratch.get(&name.to_ascii_lowercase()) {
                                Some(Val::Str(s)) => {
                                    line.push_str(&format!("{s:<w$}", w = format.width as usize))
                                }
                                Some(Val::Num(x)) => line.push_str(&format::format_num(format, *x)),
                                _ => line.push_str(&format::format_num(format, f64::NAN)),
                            }
                        }
                        PrintPart::Var(name, tight, explicit_fmt) => {
                            if let Some(fmt) = explicit_fmt {
                                if let Some(idx) = self.data().dict.by_name(name)
                                    && idx < self.data().columns.len()
                                {
                                    let rendered = match self.data().value(idx, case) {
                                        Some(Value::Num(x)) => {
                                            let cc = match fmt.kind {
                                                FormatKind::Cca => {
                                                    Some(self.custom_currency[0].as_str())
                                                }
                                                FormatKind::Ccb => {
                                                    Some(self.custom_currency[1].as_str())
                                                }
                                                FormatKind::Ccc => {
                                                    Some(self.custom_currency[2].as_str())
                                                }
                                                FormatKind::Ccd => {
                                                    Some(self.custom_currency[3].as_str())
                                                }
                                                FormatKind::Cce => {
                                                    Some(self.custom_currency[4].as_str())
                                                }
                                                _ => None,
                                            };
                                            format::format_num_with_opts(
                                                *fmt,
                                                x,
                                                self.leadzero,
                                                true,
                                                cc,
                                            )
                                        }
                                        _ => format_cell(self.data(), idx, case),
                                    };
                                    line.push_str(&rendered);
                                }
                            } else {
                                if !*tight
                                    && !line.is_empty()
                                    && !line.ends_with(' ')
                                    && !line.ends_with('-')
                                {
                                    line.push(' ');
                                }
                                if let Some(idx) = self.data().dict.by_name(name)
                                    && idx < self.data().columns.len()
                                {
                                    line.push_str(&format_cell(self.data(), idx, case));
                                }
                            }
                        }
                    }
                }
                let has_explicit = parts
                    .iter()
                    .any(|p| matches!(p, PrintPart::Var(_, _, Some(_))));
                let out_line = if has_explicit {
                    line.trim_start().to_string()
                } else {
                    line
                };
                self.session.emit(OutputItem::Text(out_line));
                Ok(())
            }
            Instr::PrintSpace { expr, line } => {
                let val = {
                    let data: &Dataset = self.data();
                    Eval {
                        data,
                        case,
                        scratch,
                        lag: Some(lag),
                        filter_missing: false,
                    }
                    .eval(expr)
                };
                let msg = match val {
                    Val::Sysmis => Some(
                        "EXECUTE: The expression on PRINT SPACE evaluated to the system-missing value."
                            .to_string(),
                    ),
                    Val::Num(x) if x.is_nan() => Some(
                        "EXECUTE: The expression on PRINT SPACE evaluated to the system-missing value."
                            .to_string(),
                    ),
                    Val::Num(x) if x < 0.0 => {
                        let rendered = if x.fract() == 0.0 && x.abs() < 1e15 {
                            format!("{}", x as i64)
                        } else {
                            format!("{x}")
                        };
                        Some(format!(
                            "EXECUTE: The expression on PRINT SPACE evaluated to {rendered}."
                        ))
                    }
                    _ => None,
                };
                if let Some(msg) = msg {
                    if let Some(src_line) = self.source_lines.get(line.saturating_sub(1) as usize)
                        && let Some(sp) = src_line.to_ascii_uppercase().find("SPACE")
                    {
                        let after = sp + 5;
                        let rest = &src_line[after..];
                        let trimmed_start = rest.len() - rest.trim_start().len();
                        let col_start = after + trimmed_start + 1;
                        let body = rest[trimmed_start..].trim_end();
                        let body = body.strip_suffix('.').unwrap_or(body).trim_end();
                        let col_end = col_start + body.len().saturating_sub(1);
                        self.emit_diag_span(*line, col_start, col_end, "warning", &msg);
                    } else {
                        self.emit_diag(*line, "warning", &msg);
                    }
                }
                Ok(())
            }
            Instr::AutoCode(_) | Instr::Leave { .. } => Ok(()),
        }
    }

    pub fn assign_case(&mut self, name: &str, case: usize, value: Val) -> Result<()> {
        let idx = match self.data().dict.by_name(name) {
            Some(i) => i,
            None => {
                let var = match &value {
                    Val::Str(_) => {
                        let w = value.as_str().chars().count().max(1) as u32;
                        let mut v = Variable::new(name, VarType::String(w));
                        v.print_format = Format::a(w as u8);
                        v.write_format = v.print_format;
                        v
                    }
                    _ => Variable::new(name, VarType::Numeric),
                };
                add_variable(self.data_mut(), var, None)
            }
        };
        set_case_value(self.data_mut(), idx, case, value);
        Ok(())
    }

    fn apply_recode_case(
        &mut self,
        cmd: &RecodeCmd,
        case: usize,
        scratch: &mut HashMap<String, Val>,
        lag: &Dataset,
    ) -> Result<()> {
        for (si, source) in cmd.sources.iter().enumerate() {
            let value = {
                let data: &Dataset = self.data();
                Eval {
                    data,
                    case,
                    scratch,
                    lag: Some(lag),
                    filter_missing: false,
                }
                .eval(&Expr::Var(source.clone()))
            };
            let mut result: Option<Val> = None;
            for spec in &cmd.specs {
                if recode_matches(self.data(), source, &value, &spec.from) {
                    result = Some(match &spec.to {
                        RecodeTo::Value(v) => val_of_value(v),
                        RecodeTo::Copy => value.clone(),
                        RecodeTo::Sysmis => Val::Sysmis,
                        RecodeTo::Convert => match value.as_str().trim().parse::<f64>() {
                            Ok(x) => Val::Num(x),
                            Err(_) => Val::Sysmis,
                        },
                    });
                    break;
                }
            }
            let target = match &cmd.targets {
                Some(targets) => {
                    // INTO: a value no mapping covers becomes missing, even
                    // when the target already held something.
                    result.get_or_insert(if cmd.string_out {
                        Val::Str(String::new())
                    } else {
                        Val::Sysmis
                    });
                    targets.get(si)
                }
                None => Some(source),
            };
            if let (Some(target), Some(value)) = (target, result) {
                self.assign_target(target, case, value, scratch)?;
            }
        }
        Ok(())
    }

    fn apply_autorecode(&mut self, cmd: &AutoCodeCmd, _lag: &Dataset) -> Result<()> {
        let n = self.data().n_cases();
        // Gather the distinct observed values per variable, keeping user
        // missing values separate: AUTORECODE codes them too, after all
        // non-missing values.
        let mut per_var: Vec<(Vec<Value>, Vec<Value>)> = Vec::new();
        for name in &cmd.vars {
            let idx = match self.data().dict.by_name(name) {
                Some(i) => i,
                None => {
                    per_var.push((Vec::new(), Vec::new()));
                    continue;
                }
            };
            let var = &self.data().dict.vars[idx];
            let mut non_missing: Vec<Value> = Vec::new();
            let mut missing: Vec<Value> = Vec::new();
            for case in 0..n {
                let v = match self.data().value(idx, case) {
                    Some(v) => v,
                    None => continue,
                };
                if matches!(&v, Value::Num(x) if x.is_nan()) {
                    continue;
                }
                if cmd.blank_missing
                    && let Value::Str(s) = &v
                    && s.trim().is_empty()
                {
                    continue;
                }
                let is_missing = match (&var.var_type, &v) {
                    (stubhead_core::VarType::Numeric, Value::Num(x)) => {
                        var.missing.is_missing_num(*x)
                    }
                    (stubhead_core::VarType::String(_), Value::Str(s)) => {
                        var.missing.is_missing_str(s)
                    }
                    _ => false,
                };
                let target = if is_missing {
                    &mut missing
                } else {
                    &mut non_missing
                };
                if !target.iter().any(|e| values_equal(e, &v)) {
                    target.push(v);
                }
            }
            per_var.push((non_missing, missing));
        }

        // Build maps: value -> new code.  Non-missing values come first in
        // ascending (or descending) order, then user-missing values ascending.
        let mut maps: Vec<Vec<(Value, f64, String)>> = Vec::new();
        let build_entries = |non: &mut Vec<Value>, miss: &mut Vec<Value>, descend: bool| {
            sort_values(non, descend);
            sort_values(miss, false);
            let mut entries: Vec<(Value, f64, String)> = Vec::new();
            for v in non.iter() {
                let code = (entries.len() + 1) as f64;
                entries.push((v.clone(), code, String::new()));
            }
            for v in miss.iter() {
                let code = (entries.len() + 1) as f64;
                entries.push((v.clone(), code, String::new()));
            }
            entries
        };
        if cmd.group {
            let mut all_non: Vec<Value> = Vec::new();
            let mut all_miss: Vec<Value> = Vec::new();
            for (non, miss) in &per_var {
                for v in non {
                    if !all_non.iter().any(|e| values_equal(e, v)) {
                        all_non.push(v.clone());
                    }
                }
                for v in miss {
                    if !all_miss.iter().any(|e| values_equal(e, v)) {
                        all_miss.push(v.clone());
                    }
                }
            }
            // A value that is user-missing for any variable is grouped with
            // the missing values.
            all_non.retain(|v| !all_miss.iter().any(|m| values_equal(m, v)));
            let entries = build_entries(&mut all_non, &mut all_miss, cmd.descend);
            for _ in &per_var {
                maps.push(entries.clone());
            }
        } else {
            let mut lists = per_var.clone();
            for (non, miss) in lists.iter_mut() {
                let entries = build_entries(non, miss, cmd.descend);
                maps.push(entries);
            }
        }

        // In group mode every new variable carries the pooled missing codes.
        let pooled_missing: Option<MissingRules> = if cmd.group {
            let map = maps.first().cloned().unwrap_or_default();
            let mut codes: Vec<f64> = Vec::new();
            for name in cmd.vars.iter() {
                if let Some(idx) = self.data().dict.by_name(name) {
                    let rules = self.data().dict.vars[idx].missing.clone();
                    let collect = |v: &Value| -> Option<f64> {
                        map.iter()
                            .find(|(old, _, _)| values_equal(old, v))
                            .map(|(_, code, _)| *code)
                    };
                    match rules {
                        MissingRules::None => {}
                        MissingRules::One(x) => {
                            if let Some(c) = collect(&Value::Num(x)) {
                                codes.push(c);
                            }
                        }
                        MissingRules::Discrete(list) => {
                            for x in list {
                                if let Some(c) = collect(&Value::Num(x)) {
                                    codes.push(c);
                                }
                            }
                        }
                        MissingRules::Range(lo, hi) => {
                            for (old, code, _) in map.iter() {
                                if let Value::Num(x) = old
                                    && *x >= lo
                                    && *x <= hi
                                {
                                    codes.push(*code);
                                }
                            }
                        }
                        MissingRules::Strings(list) => {
                            for s in list {
                                if let Some(c) = collect(&Value::Str(s)) {
                                    codes.push(c);
                                }
                            }
                        }
                        MissingRules::RangePlus { .. } => {}
                    }
                }
            }
            codes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            codes.dedup();
            Some(match codes.len() {
                0 => MissingRules::None,
                1 => MissingRules::One(codes[0]),
                _ => MissingRules::Discrete(codes),
            })
        } else {
            None
        };
        // Missing values of the source, mapped to the new codes.
        let mut missing_new: Vec<MissingRules> = Vec::new();
        for (vi, name) in cmd.vars.iter().enumerate() {
            let rules = self
                .data()
                .dict
                .by_name(name)
                .map(|i| self.data().dict.vars[i].missing.clone())
                .unwrap_or(MissingRules::None);
            let map = match maps.get(vi) {
                Some(m) => m,
                None => {
                    missing_new.push(MissingRules::None);
                    continue;
                }
            };
            let map_value = |v: &Value| -> Option<f64> {
                map.iter()
                    .find(|(old, _, _)| values_equal(old, v))
                    .map(|(_, code, _)| *code)
            };
            let rules_new = match &rules {
                MissingRules::None => MissingRules::None,
                MissingRules::One(x) => map_value(&Value::Num(*x))
                    .map(MissingRules::One)
                    .unwrap_or(MissingRules::None),
                MissingRules::Discrete(values) => {
                    let mapped: Vec<f64> = values
                        .iter()
                        .filter_map(|x| map_value(&Value::Num(*x)))
                        .collect();
                    match mapped.len() {
                        0 => MissingRules::None,
                        1 => MissingRules::One(mapped[0]),
                        _ => MissingRules::Discrete(mapped),
                    }
                }
                MissingRules::Range(lo, hi) => {
                    match (map_value(&Value::Num(*lo)), map_value(&Value::Num(*hi))) {
                        (Some(a), Some(b)) => MissingRules::Range(a.min(b), a.max(b)),
                        _ => MissingRules::None,
                    }
                }
                MissingRules::RangePlus { lo, hi, discrete } => {
                    match (map_value(&Value::Num(*lo)), map_value(&Value::Num(*hi))) {
                        (Some(a), Some(b)) => {
                            let d = map_value(&Value::Num(*discrete));
                            match d {
                                Some(d) => MissingRules::RangePlus {
                                    lo: a.min(b),
                                    hi: a.max(b),
                                    discrete: d,
                                },
                                None => MissingRules::Range(a.min(b), a.max(b)),
                            }
                        }
                        _ => MissingRules::None,
                    }
                }
                MissingRules::Strings(list) => {
                    let mapped: Vec<f64> = list
                        .iter()
                        .filter_map(|s| map_value(&Value::Str(s.clone())))
                        .collect();
                    match mapped.len() {
                        0 => MissingRules::None,
                        1 => MissingRules::One(mapped[0]),
                        2 => MissingRules::Range(mapped[0], mapped[1]),
                        _ => MissingRules::One(mapped[0]),
                    }
                }
            };
            if cmd.group
                && let Some(pooled) = &pooled_missing
            {
                missing_new.push(pooled.clone());
                continue;
            }
            missing_new.push(rules_new);
        }

        // Create the target variables and fill them.
        for (vi, target) in cmd.targets.iter().enumerate() {
            let mut var = Variable::new(target, VarType::Numeric);
            var.print_format = Format::new(FormatKind::F, 1, 0);
            var.write_format = var.print_format;
            if let Some(src) = cmd.vars.get(vi).and_then(|n| self.data().dict.by_name(n)) {
                var.label = self.data().dict.vars[src].label.clone();
                if self.data().dict.vars[src].var_type.is_string() {
                    var.measure = stubhead_core::Measure::Nominal;
                }
            }
            var.missing = missing_new.get(vi).cloned().unwrap_or(MissingRules::None);
            if let Some(map) = maps.get(vi) {
                let labels: Vec<(Value, String)> = map
                    .iter()
                    .map(|(old, code, _)| {
                        let src_name = cmd.vars.get(vi).map(|s| s.as_str()).unwrap_or("");
                        let label = self.value_label_text(src_name, old);
                        (Value::Num(*code), label)
                    })
                    .collect();
                var.value_labels = Some(stubhead_core::ValueLabelSet { labels });
            }
            let idx = add_variable(self.data_mut(), var, Some(Val::Sysmis));
            self.data_mut().dict.n_cases = n;
            let _ = idx;
        }

        // Print the recoding table(s).
        if cmd.print {
            if cmd.group {
                let mut table = Table::new(
                    "Recoding grouped variables.",
                    vec!["Old Value".into(), "New Value".into(), "Value Label".into()],
                );
                if let Some(map) = maps.first() {
                    for (old, code, _) in map {
                        let src_name = cmd.vars.first().map(|s| s.as_str()).unwrap_or("");
                        table.push_row(vec![
                            cell_text(&self.old_value_text(src_name, old)),
                            cell_text(&code.to_string()),
                            cell_text(&self.value_label_text(src_name, old)),
                        ]);
                    }
                }
                self.session.emit(OutputItem::Table(table));
            } else {
                for vi in 0..cmd.vars.len() {
                    let source = &cmd.vars[vi];
                    let source_name = self
                        .data()
                        .dict
                        .by_name(source)
                        .map(|i| self.data().dict.vars[i].name.clone())
                        .unwrap_or_else(|| source.clone());
                    let target = cmd.targets.get(vi).cloned().unwrap_or_default();
                    let label = self
                        .data()
                        .dict
                        .by_name(source)
                        .map(|i| self.data().dict.vars[i].label.clone())
                        .unwrap_or_default();
                    let title = if label.is_empty() {
                        format!("Recoding {source_name} into {target}.")
                    } else {
                        format!("Recoding {source_name} into {target} ({label}).")
                    };
                    let mut table = Table::new(
                        title,
                        vec!["Old Value".into(), "New Value".into(), "Value Label".into()],
                    );
                    if let Some(map) = maps.get(vi) {
                        for (old, code, _) in map {
                            table.push_row(vec![
                                cell_text(&self.old_value_text(source, old)),
                                cell_text(&code.to_string()),
                                cell_text(&self.value_label_text(source, old)),
                            ]);
                        }
                    }
                    self.session.emit(OutputItem::Table(table));
                }
            }
        }

        // Assign the new codes to every case.
        for (vi, target) in cmd.targets.iter().enumerate() {
            let map = match maps.get(vi) {
                Some(m) => m,
                None => continue,
            };
            let source_idx = match self.data().dict.by_name(&cmd.vars[vi]) {
                Some(i) => i,
                None => continue,
            };
            let values: Vec<Value> = (0..n)
                .filter_map(|c| self.data().value(source_idx, c))
                .collect();
            for (case, v) in values.into_iter().enumerate() {
                let code = map
                    .iter()
                    .find(|(old, _, _)| values_equal(old, &v))
                    .map(|(_, code, _)| *code);
                if let Some(code) = code {
                    self.assign_case(target, case, Val::Num(code))?;
                }
            }
        }
        Ok(())
    }

    fn old_value_text(&self, source: &str, value: &Value) -> String {
        match value {
            Value::Num(x) => match self.data().dict.by_name(source) {
                Some(i) => format::format_num(self.data().dict.vars[i].print_format, *x),
                None => format!("{x}"),
            },
            Value::Str(s) => s.trim_end().trim_start().to_string(),
        }
    }

    fn value_label_text(&self, source: &str, value: &Value) -> String {
        let idx = match self.data().dict.by_name(source) {
            Some(i) => i,
            None => return self.old_value_text(source, value),
        };
        let var = &self.data().dict.vars[idx];
        match value {
            Value::Num(x) => var
                .value_labels
                .as_ref()
                .and_then(|vl| vl.get_num(*x))
                .map(|s| s.to_string())
                .unwrap_or_else(|| format::format_num(var.print_format, *x)),
            Value::Str(s) => var
                .value_labels
                .as_ref()
                .and_then(|vl| vl.get_str(s))
                .map(|l| l.to_string())
                .unwrap_or_else(|| s.trim_end().trim_start().to_string()),
        }
    }

    pub fn end_temporary(&mut self) {
        if let Some(snapshot) = self.temporary.take() {
            self.session.datasets[snapshot.dataset].1 = snapshot.data;
            if snapshot.dataset == self.session.active {
                self.materialized = snapshot.materialized;
                self.instrs = snapshot.instrs;
                self.source = snapshot.source;
            }
        }
    }

    pub fn finish(&mut self) -> Result<()> {
        Ok(())
    }
}

fn cell_text(s: &str) -> stubhead_core::Cell {
    stubhead_core::Cell::Text(s.to_string())
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Num(x), Value::Num(y)) => (x - y).abs() < 1e-12 || (x.is_nan() && y.is_nan()),
        (Value::Str(x), Value::Str(y)) => x.trim_end() == y.trim_end(),
        _ => false,
    }
}

fn val_of_value(v: &Value) -> Val {
    match v {
        Value::Num(x) => Val::Num(*x),
        Value::Str(s) => Val::Str(s.clone()),
    }
}

fn sort_values(values: &mut [Value], descend: bool) {
    values.sort_by(|a, b| {
        let ord = match (a, b) {
            (Value::Num(x), Value::Num(y)) => x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal),
            (Value::Str(x), Value::Str(y)) => x.trim_end().cmp(y.trim_end()),
            _ => std::cmp::Ordering::Equal,
        };
        if descend { ord.reverse() } else { ord }
    });
}

fn user_missing(data: &Dataset, name: &str, value: &Val) -> bool {
    let rules = data.dict.by_name(name).map(|i| &data.dict.vars[i].missing);
    match (value, rules) {
        (Val::Sysmis, _) => true,
        (Val::Num(x), Some(rules)) => rules.is_missing_num(*x),
        (Val::Str(s), Some(rules)) => rules.is_missing_str(s),
        _ => false,
    }
}

fn count_matches(data: &Dataset, name: &str, value: &Val, pat: &CountPat) -> bool {
    match pat {
        CountPat::Value(v) => same_value(value, v),
        CountPat::Range(lo, hi) => in_range(value, *lo, *hi),
        CountPat::Sysmis => value.is_sysmis(),
        CountPat::Missing => user_missing(data, name, value),
    }
}

fn same_value(value: &Val, v: &Value) -> bool {
    match (value, v) {
        (Val::Num(x), Value::Num(y)) => (x - y).abs() < 1e-12,
        (Val::Str(x), Value::Str(y)) => x.trim_end() == y.trim_end(),
        _ => false,
    }
}

/// A single value is a range with equal ends.
fn in_range(value: &Val, lo: f64, hi: f64) -> bool {
    match value {
        Val::Num(x) if lo == hi => (x - lo).abs() < 1e-12,
        Val::Num(x) => *x >= lo && *x <= hi,
        _ => false,
    }
}

fn recode_matches(data: &Dataset, name: &str, value: &Val, from: &RecodeFrom) -> bool {
    match from {
        RecodeFrom::Else => true,
        RecodeFrom::Convert => match value {
            Val::Str(s) => s.trim().is_empty() || s.trim().parse::<f64>().is_ok(),
            Val::Num(_) => true,
            Val::Sysmis => false,
        },
        RecodeFrom::Sysmis => value.is_sysmis(),
        RecodeFrom::Missing => user_missing(data, name, value),
        RecodeFrom::Value(v) => same_value(value, v),
        RecodeFrom::Range(lo, hi) => in_range(value, *lo, *hi),
    }
}

// ---------------------------------------------------------------------------
// Dataset helpers

pub fn ensure_columns(data: &mut Dataset) {
    let n = data.dict.n_cases;
    for (idx, col) in data.columns.iter_mut().enumerate() {
        let is_str = matches!(data.dict.vars[idx].var_type, VarType::String(_));
        match &mut col.values {
            ColumnValues::Num(v) => {
                if v.len() < n {
                    v.resize(n, f64::NAN);
                }
            }
            ColumnValues::Str(v) => {
                if v.len() < n {
                    v.resize(n, None);
                }
            }
        }
        if is_str && let ColumnValues::Num(v) = &mut col.values {
            v.resize(n, f64::NAN);
        }
    }
}

pub fn add_variable(data: &mut Dataset, var: Variable, fill: Option<Val>) -> usize {
    let n = data.dict.n_cases;
    let idx = data.dict.vars.len();
    data.dict.vars.push(var.clone());
    let values = match var.var_type {
        VarType::Numeric => {
            let mut v = vec![f64::NAN; n];
            if let Some(Val::Num(x)) = &fill {
                v = vec![*x; n];
            }
            ColumnValues::Num(v)
        }
        VarType::String(w) => {
            let empty = match &fill {
                Some(Val::Str(s)) => Some(s.clone()),
                _ => None,
            };
            let mut v: Vec<Option<String>> = vec![empty.clone(); n];
            let _ = w;
            v.truncate(n);
            ColumnValues::Str(v)
        }
    };
    data.columns.push(Column { values });
    idx
}

pub fn set_case_value(data: &mut Dataset, idx: usize, case: usize, value: Val) {
    let n = data.dict.n_cases;
    ensure_columns(data);
    if case >= n {
        return;
    }
    if idx >= data.columns.len() {
        return;
    }
    match &mut data.columns[idx].values {
        ColumnValues::Num(v) => {
            if v.len() <= case {
                v.resize(case + 1, f64::NAN);
            }
            v[case] = match value {
                Val::Num(x) => x,
                Val::Sysmis => f64::NAN,
                Val::Str(_) => f64::NAN,
            };
        }
        ColumnValues::Str(v) => {
            if v.len() <= case {
                v.resize(case + 1, None);
            }
            v[case] = match value {
                Val::Str(s) => Some(s),
                _ => None,
            };
        }
    }
}

pub fn remove_variables(data: &mut Dataset, names: &[usize]) {
    let mut keep = vec![true; data.dict.vars.len()];
    for &idx in names {
        if idx < keep.len() {
            keep[idx] = false;
        }
    }
    let mut vars = Vec::new();
    let mut cols = Vec::new();
    for (i, v) in std::mem::take(&mut data.dict.vars).into_iter().enumerate() {
        if keep.get(i).copied().unwrap_or(false) {
            vars.push(v);
            cols.push(data.columns[i].clone());
        } else {
            data.deleted.push(v);
        }
    }
    data.dict.vars = vars;
    data.columns = cols;
    // Fix dictionary references.
    let remap: Vec<Option<usize>> = {
        let mut map = Vec::with_capacity(keep.len());
        let mut next = 0;
        for k in keep {
            if k {
                map.push(Some(next));
                next += 1;
            } else {
                map.push(None);
            }
        }
        map
    };
    data.dict.weight = data
        .dict
        .weight
        .and_then(|i| remap.get(i).copied().flatten());
    data.dict.filter = data
        .dict
        .filter
        .and_then(|i| remap.get(i).copied().flatten());
    data.dict.split = data
        .dict
        .split
        .iter()
        .filter_map(|&i| remap.get(i).copied().flatten())
        .collect();
}

pub fn retain_cases(data: &mut Dataset, keep: &[bool]) {
    let n = data.dict.n_cases;
    for col in &mut data.columns {
        match &mut col.values {
            ColumnValues::Num(v) => {
                v.resize(n, f64::NAN);
                let mut k = 0;
                v.retain(|_| {
                    let keep_it = keep.get(k).copied().unwrap_or(false);
                    k += 1;
                    keep_it
                });
            }
            ColumnValues::Str(v) => {
                v.resize(n, None);
                let mut k = 0;
                v.retain(|_| {
                    let keep_it = keep.get(k).copied().unwrap_or(false);
                    k += 1;
                    keep_it
                });
            }
        }
    }
    data.dict.n_cases = keep.iter().filter(|b| **b).count();
}

// ---------------------------------------------------------------------------
// Data reading

/// The lines of a text file.
pub(crate) fn text_lines(text: &str) -> Vec<String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    // The newline that ends the last record does not start another one:
    // `split` would read a phantom all-blank case.
    let body = text.strip_suffix('\n').unwrap_or(&text);
    if body.is_empty() && text.is_empty() {
        Vec::new()
    } else {
        body.split('\n').map(str::to_string).collect()
    }
}

pub(crate) fn infer_unknown_measures(data: &mut Dataset) {
    for (idx, var) in data.dict.vars.iter_mut().enumerate() {
        if var.measure != stubhead_core::Measure::Unknown {
            continue;
        }
        if !var.is_numeric() {
            var.measure = stubhead_core::Measure::Nominal;
            continue;
        }
        if matches!(
            var.print_format.kind,
            FormatKind::Dollar
                | FormatKind::Cca
                | FormatKind::Ccb
                | FormatKind::Ccc
                | FormatKind::Ccd
                | FormatKind::Cce
                | FormatKind::Date
                | FormatKind::Adate
                | FormatKind::Edate
                | FormatKind::SDate
                | FormatKind::JDate
                | FormatKind::QYr
                | FormatKind::MoYr
                | FormatKind::WkYr
                | FormatKind::DateTime
                | FormatKind::YmdHms
                | FormatKind::Time
                | FormatKind::DTime
                | FormatKind::MTime
        ) {
            var.measure = stubhead_core::Measure::Scale;
            continue;
        }
        let mut distinct: Vec<i64> = Vec::new();
        let mut is_scale = false;
        if let Some(col) = data.columns.get(idx)
            && let ColumnValues::Num(vals) = &col.values
        {
            for &x in vals {
                if x.is_nan() {
                    continue;
                }
                if x < 0.0 || x.fract() != 0.0 || !x.is_finite() {
                    is_scale = true;
                    break;
                }
                let xi = x as i64;
                if !distinct.contains(&xi) {
                    distinct.push(xi);
                    if distinct.len() >= 24 {
                        is_scale = true;
                        break;
                    }
                }
            }
        }
        var.measure = if is_scale {
            stubhead_core::Measure::Scale
        } else {
            stubhead_core::Measure::Nominal
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn read_records(
    data: &mut Dataset,
    reader: &Reader,
    lines: &[String],
    decimal: char,
    source_name: &str,
    start_line: u32,
    is_inline: bool,
    warnings: &mut Vec<String>,
) -> Result<()> {
    match reader {
        Reader::Delimited(delim) => read_delimited(
            data,
            delim,
            lines,
            decimal,
            source_name,
            start_line,
            is_inline,
            warnings,
        ),
        Reader::Fixed(fixed) => read_fixed(
            data,
            fixed,
            lines,
            decimal,
            source_name,
            start_line,
            warnings,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn read_delimited(
    data: &mut Dataset,
    delim: &Delimited,
    lines: &[String],
    decimal: char,
    source_name: &str,
    start_line: u32,
    is_inline: bool,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let mut cases: Vec<Vec<Option<String>>> = Vec::new();
    let mut current: Vec<Option<String>> = Vec::new();
    let nvars = if delim.nvars > 0 {
        delim.nvars
    } else {
        data.dict.vars.len()
    };
    for (line_no, line) in lines.iter().enumerate() {
        if line_no < delim.skip {
            continue;
        }
        let src_line = start_line + line_no as u32;
        if line.trim().is_empty() {
            if delim.span && delim.get_data {
                current.push(None);
                if current.len() == nvars {
                    cases.push(std::mem::take(&mut current));
                }
                continue;
            }
            if delim.span {
                continue;
            }
            // One line is one case, so a blank one is a case of missing values.
            if nvars > 0 && !data.dict.vars.is_empty() {
                if nvars > 1 && is_inline {
                    let vname = &data.dict.vars[0].name;
                    let prefix = if source_name.is_empty() || start_line == 0 {
                        String::new()
                    } else {
                        format!("{source_name}:{src_line}: ")
                    };
                    let msg = format!(
                        "{prefix}warning: Missing value(s) for all variables from {vname} onward.  These will be filled with the system-missing value or blanks, as appropriate."
                    );
                    warnings.push(csv_escape_diag(&msg));
                }
                cases.push(vec![None; nvars]);
            }
            continue;
        }
        let (mut fields, missing_delim) = split_delimited_with_warn(line, delim);
        if missing_delim {
            let prefix = if source_name.is_empty() || start_line == 0 {
                String::new()
            } else {
                format!("{source_name}:{src_line}: ")
            };
            warnings.push(csv_escape_diag(&format!(
                "{prefix}warning: Missing delimiter following quoted string."
            )));
        }
        if delim.span {
            for field in fields {
                current.push(field);
                if current.len() == nvars {
                    cases.push(std::mem::take(&mut current));
                }
            }
        } else {
            if is_inline && fields.len() + 1 < nvars && fields.len() < data.dict.vars.len() {
                let vname = &data.dict.vars[fields.len()].name;
                let prefix = if source_name.is_empty() || start_line == 0 {
                    String::new()
                } else {
                    format!("{source_name}:{src_line}: ")
                };
                let msg = format!(
                    "{prefix}warning: Missing value(s) for all variables from {vname} onward.  These will be filled with the system-missing value or blanks, as appropriate."
                );
                warnings.push(csv_escape_diag(&msg));
            }
            fields.resize(nvars, None);
            cases.push(fields);
        }
    }
    if delim.span && !current.is_empty() && current.len() >= nvars {
        cases.push(current);
    }

    let mut misfits: Vec<(usize, String)> = vec![(0, String::new()); data.dict.vars.len()];
    for case in cases {
        let mut nums: Vec<f64> = Vec::with_capacity(nvars);
        let mut strs: Vec<Option<String>> = Vec::with_capacity(nvars);
        for (idx, var) in data.dict.vars.iter().enumerate() {
            let raw = case.get(idx).cloned().flatten();
            match &var.var_type {
                VarType::Numeric => {
                    let input = delim.inputs.get(idx).copied().unwrap_or(var.print_format);
                    let (v, _) = match raw.as_deref() {
                        Some(s) => format::parse_formatted_value(s, input, decimal),
                        None => (f64::NAN, None),
                    };
                    if let Some(s) = raw.as_deref().filter(|s| v.is_nan() && is_misfit(s)) {
                        note_misfit(&mut misfits[idx], s);
                    }
                    nums.push(v);
                    strs.push(None);
                }
                VarType::String(w) => {
                    nums.push(f64::NAN);
                    let mut s = raw.unwrap_or_default();
                    if let Some(space) = s.find(' ') {
                        let _ = space;
                    }
                    let taken: String = s.chars().take(*w as usize).collect();
                    s = taken;
                    strs.push(Some(s));
                }
            }
        }
        data.dict.n_cases += 1;
        for (idx, var) in data.dict.vars.iter().enumerate() {
            match var.var_type {
                VarType::Numeric => {
                    if let ColumnValues::Num(v) = &mut data.columns[idx].values {
                        v.push(nums[idx]);
                    }
                }
                VarType::String(_) => {
                    if let ColumnValues::Str(v) = &mut data.columns[idx].values {
                        v.push(strs[idx].clone());
                    }
                }
            }
        }
    }
    let formats = (0..misfits.len()).map(|i| delim.inputs.get(i).copied());
    warn_misfits(data, &misfits, formats, warnings);
    Ok(())
}

/// Whether a field that read as system-missing held something else.
fn is_misfit(field: &str) -> bool {
    !matches!(field.trim(), "" | ".")
}

/// Count a field that isn't valid in its format, and keep the first.
fn note_misfit(seen: &mut (usize, String), field: &str) {
    if seen.0 == 0 {
        seen.1 = field.trim().to_string();
    }
    seen.0 += 1;
}

/// One warning per variable. PSPP prints one per value.
fn warn_misfits(
    data: &Dataset,
    misfits: &[(usize, String)],
    formats: impl Iterator<Item = Option<Format>>,
    warnings: &mut Vec<String>,
) {
    for ((var, (n, first)), format) in data.dict.vars.iter().zip(misfits).zip(formats) {
        if *n > 0 {
            let format = format.unwrap_or(var.print_format).name();
            warnings.push(csv_escape_diag(&format!(
                "warning: {n} value(s) of {} aren't valid as format {format} and were read as system-missing. The first is `{first}'.",
                var.name
            )));
        }
    }
}

fn read_fixed(
    data: &mut Dataset,
    fixed: &Fixed,
    lines: &[String],
    decimal: char,
    source_name: &str,
    start_line: u32,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let Fixed {
        fields,
        skip,
        records,
    } = fixed;
    let records = (*records).max(1);
    let mut line_idx = *skip;
    let mut misfits: Vec<(usize, String)> = vec![(0, String::new()); data.dict.vars.len()];
    while line_idx + records <= lines.len() {
        let mut nums = vec![f64::NAN; data.dict.vars.len()];
        let mut strs: Vec<Option<String>> = vec![None; data.dict.vars.len()];
        for field in fields {
            let rec_offset = line_idx + field.record - 1;
            let record_line = &lines[rec_offset];
            let chars: Vec<char> = record_line.chars().collect();
            let start = field.column.saturating_sub(1);
            let end = (start + field.width).min(chars.len());
            let text: String = if start < chars.len() {
                chars[start..end].iter().collect()
            } else {
                String::new()
            };
            if let Some(idx) = data.dict.by_name(&field.name) {
                match data.dict.vars[idx].var_type {
                    VarType::Numeric => {
                        let (val, warn_reason) =
                            format::parse_formatted_value(&text, field.format, decimal);
                        if let Some(reason) = warn_reason {
                            let src_line = start_line + rec_offset as u32;
                            let col_start = field.column;
                            let col_end = field.column + field.width.saturating_sub(1);
                            let prefix = if source_name.is_empty() || start_line == 0 {
                                String::new()
                            } else {
                                format!(
                                    "{source_name}:{src_line}.{col_start}-{src_line}.{col_end}: "
                                )
                            };
                            let msg = format!(
                                "{prefix}warning: Data for variable {} is not valid as format {}: {reason}",
                                field.name,
                                field.format.name()
                            );
                            warnings.push(csv_escape_diag(&msg));
                        } else if val.is_nan() && is_misfit(&text) {
                            note_misfit(&mut misfits[idx], &text);
                        }
                        nums[idx] = val;
                    }
                    VarType::String(_) => {
                        strs[idx] = Some(text.trim_end().to_string());
                    }
                }
            }
        }
        data.dict.n_cases += 1;
        for idx in 0..data.dict.vars.len() {
            match data.dict.vars[idx].var_type {
                VarType::Numeric => {
                    if let ColumnValues::Num(v) = &mut data.columns[idx].values {
                        v.push(nums[idx]);
                    }
                }
                VarType::String(_) => {
                    if let ColumnValues::Str(v) = &mut data.columns[idx].values {
                        v.push(strs[idx].clone());
                    }
                }
            }
        }
        line_idx += records;
    }
    let formats = data.dict.vars.iter().map(|v| {
        let field = fields.iter().find(|f| f.name.eq_ignore_ascii_case(&v.name));
        field.map(|f| f.format)
    });
    warn_misfits(data, &misfits, formats, warnings);
    Ok(())
}

/// Split a line of delimited data into fields.
pub fn split_delimited(line: &str, delim: &Delimited) -> Vec<Option<String>> {
    split_delimited_with_warn(line, delim).0
}

fn split_delimited_with_warn(line: &str, delim: &Delimited) -> (Vec<Option<String>>, bool) {
    let mut fields = Vec::new();
    let mut missing_delim = false;
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    let soft: Vec<char> = delim.soft.chars().collect();
    let hard: Vec<char> = delim.hard.chars().collect();
    let quote_chars: Vec<char> = delim.quotes.chars().collect();
    let is_soft = |c: char| soft.contains(&c);
    let is_hard = |c: char| hard.contains(&c);
    let is_quote = |c: char| quote_chars.contains(&c);

    while i < chars.len() {
        while i < chars.len() && is_soft(chars[i]) {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if is_hard(chars[i]) {
            // A hard delimiter at field start: empty field.
            fields.push(Some(String::new()));
            i += 1;
            continue;
        }
        let mut field = String::new();
        if is_quote(chars[i]) {
            let q = chars[i];
            i += 1;
            while i < chars.len() {
                if chars[i] == q {
                    if !(delim.get_data && chars.get(i + 1) == Some(&q)) {
                        break;
                    }
                    i += 1;
                }
                field.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            fields.push(Some(field));
            if i < chars.len() && !is_hard(chars[i]) && !is_soft(chars[i]) {
                missing_delim = true;
                continue;
            }
            while i < chars.len() && is_soft(chars[i]) {
                i += 1;
            }
            if i < chars.len() && is_hard(chars[i]) {
                i += 1;
            }
            continue;
        }
        while i < chars.len()
            && !is_hard(chars[i])
            && !(is_soft(chars[i]) && !hard.is_empty() && false)
        {
            if is_soft(chars[i]) && hard.is_empty() {
                break;
            }
            if is_soft(chars[i]) && !hard.is_empty() {
                // Soft delimiters inside a hard-delimited field are part of
                // the field for explicit delimiters, but separate fields for
                // whitespace-only input.
                break;
            }
            field.push(chars[i]);
            i += 1;
        }
        if i < chars.len() && is_hard(chars[i]) {
            i += 1;
        }
        fields.push(Some(field.trim().to_string()));
    }
    (fields, missing_delim)
}
