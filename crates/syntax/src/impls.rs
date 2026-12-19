//! Implementations of the individual SPSS commands.

use std::collections::HashMap;

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, Dictionary, Error, Format, FormatKind, Measure,
    MissingRules, OutputItem, Result, Table, Token, TokenKind, Value, VarType, Variable,
};

use crate::commands::{
    Cur, default_input_width, output_format_from_input, parse_format_word, parse_var_list,
    spec_string,
};
use crate::expr::{self, Eval, Expr, Val};
use crate::format::{format_cell, format_num};
use crate::{
    AutoCodeCmd, CountPat, Delimited, FileHandle, FileMode, FixedField, Instr, PrintPart, Reader,
    RecodeCmd, RecodeFrom, RecodeSpec, RecodeTo, Runtime, Source, add_variable, ensure_columns,
    remove_variables, retain_cases, set_case_value,
};

impl<'a> Runtime<'a> {
    pub fn ensure_variable(
        &mut self,
        name: &str,
        var_type: VarType,
        format: Option<Format>,
    ) -> usize {
        if let Some(idx) = self.data().dict.by_name(name) {
            if let Some(f) = format {
                let var = &mut self.data_mut().dict.vars[idx];
                var.print_format = f;
                var.write_format = f;
            }
            return idx;
        }
        let mut var = Variable::new(name, var_type.clone());
        match var_type {
            VarType::Numeric => {
                var.measure = Measure::Unknown;
                if let Some(f) = format {
                    var.print_format = f;
                    var.write_format = f;
                }
            }
            VarType::String(w) => {
                var.measure = Measure::Nominal;
                var.alignment = stubhead_core::Alignment::Left;
                var.print_format = Format::a(w.min(255) as u8);
                var.write_format = var.print_format;
            }
        }
        add_variable(self.data_mut(), var, None)
    }

    // ------------------------------------------------------------------
    // DATA LIST

    pub fn data_list(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        // The command is `DATA LIST`; the `LIST` token belongs to its name.
        cur.match_id("LIST");
        let mut delimited = false;
        let mut free = false;
        let mut notable = false;
        let mut table_opt: Option<bool> = None;
        let mut explicit = false;
        let mut skip = 0usize;
        let mut file_ref: Option<String> = None;
        let mut delim_cfg = Delimited {
            soft: " \t".to_string(),
            hard: if self.decimal == ',' {
                String::new()
            } else {
                ",".to_string()
            },
            quotes: "'\"".to_string(),
            skip: 0,
            span: false,
            nvars: 0,
        };

        loop {
            if cur.at_end() {
                break;
            }
            if cur.peek_punct('/') {
                cur.next();
                break;
            }
            if cur.match_punct('(') {
                // Explicit delimiter list.
                explicit = true;
                delimited = true;
                let mut hard = String::new();
                loop {
                    if cur.match_punct(')') {
                        break;
                    }
                    if let Some(s) = cur.string() {
                        hard.push_str(s);
                        continue;
                    }
                    if let Some(w) = cur.word() {
                        let upper = w.to_ascii_uppercase();
                        if upper == "TAB" {
                            hard.push('\t');
                        } else if upper == "COMMA" {
                            hard.push(',');
                        } else if upper == "SPACE" {
                            hard.push(' ');
                        }
                        continue;
                    }
                    if cur.match_punct(',') {
                        continue;
                    }
                    break;
                }
                delim_cfg = Delimited {
                    soft: String::new(),
                    hard,
                    quotes: String::new(),
                    skip,
                    span: false,
                    nvars: 0,
                };
                continue;
            }
            if cur.match_id("FILE") {
                cur.match_assign();
                if let Some(s) = cur.string() {
                    file_ref = Some(s.to_string());
                } else if let Some(w) = cur.word() {
                    file_ref = Some(w.to_string());
                }
                continue;
            }
            if cur.match_id("ENCODING") {
                cur.match_assign();
                let _ = cur.string();
                continue;
            }
            if cur.match_id("FIXED") {
                continue;
            }
            if cur.match_id("FREE") {
                delimited = true;
                free = true;
                continue;
            }
            if cur.match_id("LIST") {
                delimited = true;
                continue;
            }
            if cur.match_id("TABLE") {
                table_opt = Some(true);
                continue;
            }
            if cur.match_id("NOTABLE") {
                notable = true;
                table_opt = Some(false);
                continue;
            }
            if cur.match_id("SKIP") {
                cur.match_assign();
                skip = cur.number().unwrap_or(0.0) as usize;
                continue;
            }
            if cur.match_id("RECORDS") {
                cur.match_assign();
                let _ = cur.number();
                continue;
            }
            break;
        }

        if delimited {
            delim_cfg.skip = skip;
            delim_cfg.span = free;
            if !explicit {
                delim_cfg.hard = if self.decimal == ',' {
                    String::new()
                } else {
                    ",".to_string()
                };
                delim_cfg.soft = " \t".to_string();
                delim_cfg.quotes = "'\"".to_string();
            }
            let fields = self.parse_free_vars(&mut cur)?;
            delim_cfg.nvars = fields.len();
            let show_table = table_opt.unwrap_or(!free) && !notable;
            if fields.is_empty() {
                return Err(Error::syntax(
                    cmd.line,
                    1,
                    "DATA LIST has no variables".to_string(),
                ));
            }
            let mut dict = Dictionary::default();
            let mut columns = Vec::new();
            let mut reader_pairs: Vec<(String, Format)> = Vec::new();
            for (name, input, output) in &fields {
                let mut var = Variable::new(name.clone(), crate::commands::var_type_public(*input));
                var.print_format = *output;
                var.write_format = *output;
                match var.var_type {
                    VarType::Numeric => {
                        var.measure = if is_date_format(input) {
                            Measure::Nominal
                        } else {
                            Measure::Unknown
                        }
                    }
                    VarType::String(_) => {
                        var.measure = Measure::Nominal;
                        var.alignment = stubhead_core::Alignment::Left;
                    }
                }
                columns.push(column_for(&var));
                dict.vars.push(var);
                reader_pairs.push((name.clone(), *input));
            }
            self.install_dataset(dict, columns);
            self.last_reader = Some(Reader::Delimited(delim_cfg));
            self.set_source(file_ref);
            if show_table {
                let title = format!("Reading free-form data from {}.", self.active_file_name());
                let mut table = Table::new(title, vec!["Variable".into(), "Format".into()]);
                for (name, input) in &reader_pairs {
                    table.push_row(vec![
                        Cell::Text(name.clone()),
                        Cell::Text(spec_string(*input)),
                    ]);
                }
                self.session.emit(OutputItem::Table(table));
            }
            Ok(())
        } else {
            let fixed = self.parse_fixed_vars(&mut cur)?;
            if fixed.is_empty() {
                return Err(Error::syntax(
                    cmd.line,
                    1,
                    "DATA LIST has no variables".to_string(),
                ));
            }
            let records = fixed.iter().map(|f| f.record).max().unwrap_or(1).max(1);
            let mut dict = Dictionary::default();
            let mut columns = Vec::new();
            let mut seen: Vec<String> = Vec::new();
            for field in &fixed {
                if seen.iter().any(|n| n.eq_ignore_ascii_case(&field.name)) {
                    continue;
                }
                seen.push(field.name.clone());
                let mut var = Variable::new(field.name.clone(), var_type_from_format(field.format));
                var.print_format = output_format_from_input(field.format);
                var.write_format = var.print_format;
                match var.var_type {
                    VarType::Numeric => {
                        var.measure = if is_date_format(&field.format) {
                            Measure::Nominal
                        } else {
                            Measure::Unknown
                        }
                    }
                    VarType::String(_) => {
                        var.measure = Measure::Nominal;
                        var.alignment = stubhead_core::Alignment::Left;
                    }
                }
                columns.push(column_for(&var));
                dict.vars.push(var);
            }
            self.install_dataset(dict, columns);
            self.last_reader = Some(Reader::Fixed(fixed.clone()));
            self.set_source(file_ref);
            if !notable {
                let title = format!(
                    "Reading {} record{} from {}.",
                    records,
                    if records == 1 { "" } else { "s" },
                    self.active_file_name()
                );
                let mut table = Table::new(
                    title,
                    vec![
                        "Variable".into(),
                        "Record".into(),
                        "Columns".into(),
                        "Format".into(),
                    ],
                );
                for field in &fixed {
                    let first = field.column;
                    let last = field.column + field.width.saturating_sub(1);
                    table.push_row(vec![
                        Cell::Text(field.name.clone()),
                        Cell::Text(field.record.to_string()),
                        Cell::Text(format!("{first}-{last}")),
                        Cell::Text(spec_string(field.format)),
                    ]);
                }
                self.session.emit(OutputItem::Table(table));
            }
            Ok(())
        }
    }

    fn parse_free_vars(&mut self, cur: &mut Cur) -> Result<Vec<(String, Format, Format)>> {
        let mut fields: Vec<(String, Format, Format)> = Vec::new();
        let mut pending: Vec<String> = Vec::new();
        let def_fmt = self.default_format;
        while !cur.at_end() {
            if cur.match_punct('/') {
                for name in pending.drain(..) {
                    fields.push((name, default_free_input(), def_fmt));
                }
                continue;
            }
            if cur.match_punct('(') {
                let mut spec = None;
                if let Some(w) = cur.word() {
                    spec = Some(parse_format_word(w)?);
                }
                while !cur.at_end() && !cur.match_punct(')') {
                    cur.next();
                }
                if let Some(mut input) = spec {
                    if input.width == 0 {
                        input.width = default_input_width(input.kind).max(1);
                    }
                    if input.kind == FormatKind::N {
                        input.kind = FormatKind::F;
                    }
                    let output = output_format_from_input(input);
                    for name in pending.drain(..) {
                        fields.push((name, input, output));
                    }
                }
                continue;
            }
            if cur.match_punct('*') {
                for name in pending.drain(..) {
                    fields.push((name, default_free_input(), def_fmt));
                }
                continue;
            }
            if let Some(w) = cur.word() {
                let word = w.to_string();
                if cur.match_id("TO") {
                    let end = cur.word().unwrap_or("");
                    pending.push(format!("\u{1}{word}\u{1}{end}"));
                } else {
                    pending.push(word);
                }
                continue;
            }
            cur.next();
        }
        for name in pending.drain(..) {
            fields.push((name, default_free_input(), def_fmt));
        }
        // Expand `A TO B` placeholders into variable names preserving zero-padding.
        let mut expanded: Vec<(String, Format, Format)> = Vec::new();
        for (name, input, output) in fields {
            if name.starts_with('\u{1}') {
                let parts: Vec<&str> = name.split('\u{1}').filter(|s| !s.is_empty()).collect();
                if parts.len() == 2 {
                    for expanded_name in crate::commands::range_names(parts[0], parts[1]) {
                        expanded.push((expanded_name, input, output));
                    }
                    continue;
                }
            }
            expanded.push((name, input, output));
        }
        Ok(expanded)
    }

    fn parse_fixed_vars(&mut self, cur: &mut Cur) -> Result<Vec<FixedField>> {
        let mut fields: Vec<FixedField> = Vec::new();
        let mut record = 0usize;
        let mut column = 1usize;
        let mut at_section_start = true;
        while !cur.at_end() {
            if cur.match_punct('/') {
                at_section_start = true;
                column = 1;
                if let Some(n) = cur.number() {
                    record = n as usize;
                    at_section_start = false;
                } else {
                    record += 1;
                }
                continue;
            }
            if at_section_start && let Some(n) = cur.number() {
                record = n as usize;
                at_section_start = false;
                continue;
            }
            at_section_start = false;
            // Collect a name group.
            let mut names: Vec<String> = Vec::new();
            while let Some(w) = cur.peek_word().map(str::to_string) {
                if w.eq_ignore_ascii_case("TO") {
                    break;
                }
                cur.next();
                if cur.match_id("TO") {
                    let end = cur.word().unwrap_or("");
                    let a = trailing_number(&w).unwrap_or(1);
                    let b = trailing_number(end).unwrap_or(a);
                    let prefix: String =
                        w.trim_end_matches(|c: char| c.is_ascii_digit()).to_string();
                    if a <= b && b - a < 10000 {
                        for i in a..=b {
                            names.push(format!("{prefix}{i}"));
                        }
                    } else {
                        names.push(w);
                        names.push(end.to_string());
                    }
                } else {
                    names.push(w);
                }
                if cur.peek_punct('(')
                    || matches!(cur.peek().map(|t| &t.kind), Some(TokenKind::Number(_)))
                {
                    break;
                }
                if cur.at_end() || cur.peek_punct('/') {
                    break;
                }
            }
            if names.is_empty() {
                cur.next();
                continue;
            }
            // Optional placement.
            let mut explicit: Option<(usize, usize)> = None; // (start, total width)
            if let Some(n) = cur.number() {
                let start = n as usize;
                if cur.match_punct('-') {
                    let end = cur.number().unwrap_or(start as f64) as usize;
                    explicit = Some((start, end.saturating_sub(start) + 1));
                } else {
                    explicit = Some((start, 1));
                }
            }
            // Optional format.
            let mut format: Option<Format> = None;
            let mut format_had_width = false;
            if cur.match_punct('(') {
                let mut spec = Format::new(FormatKind::F, 1, 0);
                if let Some(w) = cur.word() {
                    spec = parse_format_word(w)?;
                }
                while !cur.at_end() && !cur.match_punct(')') {
                    cur.next();
                }
                format_had_width = spec.width > 0;
                if spec.width == 0 && explicit.is_none() {
                    spec.width = default_input_width(spec.kind).max(1);
                }
                format = Some(spec);
            }
            let count = names.len();
            let per_total = explicit.map(|(_, w)| w);
            let start_col = explicit.map(|(s, _)| s).unwrap_or(column);
            let base_format = format.unwrap_or(Format::new(FormatKind::F, 1, 0));
            for (i, name) in names.iter().enumerate() {
                let width = match per_total {
                    Some(total) if count > 1 => (total / count).max(1),
                    Some(total) if !format_had_width || base_format.width <= 1 => total.max(1),
                    _ => base_format.width.max(1) as usize,
                };
                let fmt_width = if base_format.width == 0 {
                    width
                } else {
                    base_format.width as usize
                };
                let use_width = if format_had_width && base_format.width > 1 {
                    fmt_width
                } else {
                    width
                };
                let mut field_format = base_format;
                field_format.width = use_width.min(255) as u8;
                let col = start_col + i * use_width;
                fields.push(FixedField {
                    name: name.clone(),
                    record: record.max(1),
                    column: col,
                    width: use_width,
                    format: field_format,
                });
                column = col + use_width;
            }
        }
        Ok(fields)
    }

    fn install_dataset(&mut self, dict: Dictionary, columns: Vec<stubhead_core::Column>) {
        let name = self.session.datasets[self.session.active].0.clone();
        self.session.datasets[self.session.active] = (
            name,
            Dataset {
                dict,
                columns,
                deleted: Vec::new(),
            },
        );
        self.instrs.clear();
        self.materialized = false;
        self.has_data_source = true;
        self.temporary = None;
        self.ready_blocks.clear();
        self.ready_cursor = 0;
    }

    fn set_source(&mut self, file_ref: Option<String>) {
        match file_ref {
            None => {
                self.source = Source::InlineNext;
            }
            Some(reference) => {
                let key = reference.to_ascii_uppercase();
                if let Some(handle) = self.handles.get(&key) {
                    self.source = Source::TextFile {
                        path: handle.path.clone(),
                        display: handle.name.clone(),
                    };
                } else {
                    self.source = Source::TextFile {
                        path: reference.clone(),
                        display: reference,
                    };
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Files

    pub fn get(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        if cur.match_id("DATA") {
            return self.get_data(cmd, &mut cur);
        }
        cur.match_punct('/');
        if cur.match_id("FILE") || matches!(cur.peek().map(|t| &t.kind), Some(TokenKind::Str(_))) {
            cur.match_assign();
            let path = match cur.string() {
                Some(s) => s.to_string(),
                None => match cur.word() {
                    Some(w) => w.to_string(),
                    None => return Err(Error::semantic("GET FILE requires a file".to_string())),
                },
            };
            let dataset = if let Some(saved) = self.saved.get(&path) {
                saved.clone()
            } else if let Some(saved) = self.saved.get(&norm_path(&path)) {
                saved.clone()
            } else {
                crate::fsio::read_sav(self.session, &path)?
            };
            let name = self.session.datasets[self.session.active].0.clone();
            self.session.datasets[self.session.active] = (name, dataset);
            self.source = Source::Loaded;
            self.materialized = true;
            self.has_data_source = true;
            self.instrs.clear();
            return Ok(());
        }
        Ok(())
    }

    fn get_data(&mut self, cmd: &Command, cur: &mut Cur) -> Result<()> {
        let mut dtype = String::new();
        let mut file_ref: Option<String> = None;
        let mut firstcase: usize = 1;
        let mut delimiters = String::from(",");
        let mut explicit_delims = false;
        let mut qualifiers = String::from("'\"");
        let mut vars: Vec<(String, Format)> = Vec::new();
        let mut sheet_index: Option<usize> = None;
        let mut sheet_name: Option<String> = None;
        let mut cell_range: Option<((usize, usize), (usize, usize))> = None;
        let mut readnames = true;

        while !cur.at_end() {
            cur.match_punct('/');
            let Some(sub) = cur.word() else {
                cur.next();
                continue;
            };
            cur.match_assign();
            match sub.to_ascii_uppercase().as_str() {
                "TYPE" => {
                    if let Some(w) = cur.word() {
                        dtype = w.to_ascii_uppercase();
                    }
                }
                "FILE" => {
                    if let Some(s) = cur.string() {
                        file_ref = Some(s.to_string());
                    } else if let Some(w) = cur.word() {
                        file_ref = Some(w.to_string());
                    }
                }
                "SHEET" => {
                    if cur.match_id("INDEX") {
                        cur.match_assign();
                        if let Some(n) = cur.number() {
                            sheet_index = Some(n as usize);
                        }
                    } else if cur.match_id("NAME") {
                        cur.match_assign();
                        if let Some(s) = cur.string() {
                            sheet_name = Some(s.to_string());
                        } else if let Some(w) = cur.word() {
                            sheet_name = Some(w.to_string());
                        }
                    }
                    while !cur.at_end() && !cur.peek_punct('/') {
                        cur.next();
                    }
                }
                "CELLRANGE" => {
                    if cur.match_id("RANGE") {
                        cur.match_assign();
                        if let Some(s) = cur.string() {
                            cell_range = crate::spreadsheet::parse_cell_range(s);
                        }
                    } else if cur.match_id("FULL") {
                        cell_range = None;
                    }
                    while !cur.at_end() && !cur.peek_punct('/') {
                        cur.next();
                    }
                }
                "READNAMES" => {
                    if let Some(w) = cur.word() {
                        readnames = !w.eq_ignore_ascii_case("OFF");
                    }
                }
                "FIRSTCASE" => {
                    if let Some(n) = cur.number() {
                        firstcase = (n as usize).max(1);
                    }
                }
                "DELIMITERS" => {
                    explicit_delims = true;
                    delimiters.clear();
                    while !cur.at_end() && !cur.peek_punct('/') {
                        if let Some(s) = cur.string() {
                            delimiters.push_str(s);
                        } else if let Some(w) = cur.word() {
                            match w.to_ascii_uppercase().as_str() {
                                "TAB" => delimiters.push('\t'),
                                "SPACE" => delimiters.push(' '),
                                "COMMA" => delimiters.push(','),
                                _ => {}
                            }
                        } else {
                            cur.next();
                        }
                    }
                }
                "QUALIFIER" | "QUALIFIERS" => {
                    if let Some(s) = cur.string() {
                        qualifiers = s.to_string();
                    }
                }
                "VARIABLES" => {
                    while !cur.at_end() && !cur.peek_punct('/') {
                        let Some(name) = cur.word() else {
                            cur.next();
                            continue;
                        };
                        let fmt = if let Some(fw) = cur.peek_word()
                            && let Ok(f) = parse_format_word(fw)
                        {
                            cur.next();
                            f
                        } else {
                            self.default_format
                        };
                        vars.push((name.to_string(), fmt));
                    }
                }
                "IMPORTCASE" | "IMPORTCASES" => {
                    while !cur.at_end() && !cur.peek_punct('/') {
                        cur.next();
                    }
                    if let Some(src_line) =
                        self.source_lines.get(cmd.line.saturating_sub(1) as usize)
                        && let Some(pos) = src_line.to_ascii_lowercase().find("importcase")
                    {
                        let rest = &src_line[pos..];
                        let rel_end = rest
                            .find('/')
                            .or_else(|| rest.find('.'))
                            .unwrap_or(rest.len());
                        let trimmed_len = rest[..rel_end].trim_end().len();
                        let col_start = pos + 1;
                        let col_end = pos + trimmed_len.max(1);
                        self.emit_diag_span(
                            cmd.line,
                            col_start,
                            col_end,
                            "warning",
                            "GET DATA: Ignoring obsolete IMPORTCASES subcommand.  (N OF CASES or SAMPLE may be used to substitute.).",
                        );
                    } else {
                        self.emit_diag(
                            cmd.line,
                            "warning",
                            "GET DATA: Ignoring obsolete IMPORTCASES subcommand.  (N OF CASES or SAMPLE may be used to substitute.).",
                        );
                    }
                }
                _ => {
                    while !cur.at_end() && !cur.peek_punct('/') {
                        cur.next();
                    }
                }
            }
        }

        let is_ods = dtype == "ODS"
            || (dtype == "$1"
                && file_ref
                    .as_deref()
                    .is_some_and(|p| p.to_ascii_lowercase().ends_with(".ods")));
        if is_ods && let Some(path) = file_ref {
            let resolved = self
                .handles
                .get(&path.to_ascii_uppercase())
                .map(|h| h.path.clone())
                .unwrap_or(path);
            let opts = crate::spreadsheet::SpreadsheetOptions {
                path: resolved,
                sheet_index,
                sheet_name,
                cell_range,
                readnames,
            };
            let bytes = crate::fsio::read_bytes(self.session, &opts.path)?;
            let (ds, warnings) = crate::spreadsheet::read_ods(&opts, &bytes)?;
            let name = self.session.datasets[self.session.active].0.clone();
            self.session.datasets[self.session.active] = (name, ds);
            self.source = Source::Loaded;
            self.materialized = true;
            self.has_data_source = true;
            self.instrs.clear();
            self.pending_warnings = warnings;
            return Ok(());
        }

        if dtype == "TXT" && !vars.is_empty() {
            let mut dict = Dictionary::default();
            let mut columns = Vec::new();
            for (name, fmt) in &vars {
                let mut var = Variable::new(name.clone(), crate::commands::var_type_public(*fmt));
                var.print_format = *fmt;
                var.write_format = *fmt;
                if var.var_type.is_string() {
                    var.measure = Measure::Nominal;
                    var.alignment = stubhead_core::Alignment::Left;
                } else {
                    var.measure = Measure::Unknown;
                }
                columns.push(column_for(&var));
                dict.vars.push(var);
            }
            let delim_cfg = Delimited {
                soft: if explicit_delims {
                    String::new()
                } else {
                    " \t".to_string()
                },
                hard: delimiters,
                quotes: qualifiers,
                skip: firstcase.saturating_sub(1),
                span: false,
                nvars: vars.len(),
            };
            self.install_dataset(dict, columns);
            self.last_reader = Some(Reader::Delimited(delim_cfg));
            self.set_source(file_ref);
        }
        Ok(())
    }

    pub fn export_por(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        let mut path: Option<String> = None;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("OUTFILE") || cur.match_id("FILE") {
                cur.match_assign();
                if let Some(s) = cur.string() {
                    path = Some(s.to_string());
                }
            } else {
                cur.next();
            }
        }
        if let Some(p) = path {
            let ds = self.data().clone();
            crate::fsio::write_por(self.session, &p, &ds)?;
            self.saved.insert(p.clone(), ds.clone());
            self.saved.insert(norm_path(&p), ds);
        }
        Ok(())
    }

    /// `SAVE` / `XSAVE`: write the active dataset to an SPSS system file.
    ///
    /// `/RENAME`, `/KEEP`, `/DROP` and `/UNSELECTED=DELETE` shape only the file
    /// being written; the active dataset is left as it was, as in SPSS.
    /// Subcommands apply in the order given, so a `/KEEP` after `/RENAME` uses
    /// the new names. The write goes through [`crate::fsio`], so the session's
    /// file policy (hosted runs, unlicensed release builds) refuses it before a
    /// byte is written. A later `GET` in the same run sees the saved copy.
    pub fn save(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        let mut to_save = self.data().clone();
        let mut path: Option<String> = None;
        let mut version: u32 = 3;
        let mut compression: Option<crate::fsio::Compression> = None;
        let mut delete_unselected = false;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("OUTFILE") || cur.match_id("FILE") {
                cur.match_assign();
                path = match cur.string() {
                    Some(s) => Some(s.to_string()),
                    None => cur.word().map(|w| self.handle_path(w)),
                };
            } else if cur.match_id("VERSION") {
                cur.match_assign();
                if let Some(n) = cur.number() {
                    version = n as u32;
                }
            } else if cur.match_id("RENAME") {
                cur.match_assign();
                let pairs = parse_rename_pairs(&to_save, &mut cur)?;
                rename_variables(&mut to_save, &pairs)?;
            } else if cur.match_id("KEEP") {
                cur.match_assign();
                let listed = parse_var_list(&to_save, &mut cur, false)?;
                keep_variables(&mut to_save, &listed);
            } else if cur.match_id("DROP") {
                cur.match_assign();
                let listed = parse_var_list(&to_save, &mut cur, false)?;
                if listed.len() == to_save.dict.vars.len() {
                    return Err(Error::semantic(format!(
                        "{} /DROP would remove every variable; the file was not written",
                        cmd.name
                    )));
                }
                remove_variables(&mut to_save, &listed);
                prune_mrsets(&mut to_save);
            } else if cur.match_id("UNSELECTED") {
                cur.match_assign();
                if cur.match_id("DELETE") {
                    delete_unselected = true;
                } else if cur.match_id("RETAIN") {
                    delete_unselected = false;
                }
            } else if cur.match_id("COMPRESSED") {
                compression = Some(crate::fsio::Compression::Bytecode);
            } else if cur.match_id("UNCOMPRESSED") {
                compression = Some(crate::fsio::Compression::None);
            } else if cur.match_id("ZCOMPRESSED") {
                compression = Some(crate::fsio::Compression::Zlib);
            } else if cur.match_id("PASSWORD") {
                return Err(Error::semantic(format!(
                    "{} /PASSWORD (encrypted system files) is not supported; the file was not written",
                    cmd.name
                )));
            } else {
                cur.next();
            }
        }
        let path = path
            .ok_or_else(|| Error::semantic(format!("{} requires OUTFILE='file.sav'", cmd.name)))?;
        if delete_unselected && self.data().dict.filter.is_some() {
            let keep = self.case_keep(self.data().dict.filter);
            retain_cases(&mut to_save, &keep);
        }
        if version == 2 {
            // SPSS v2 format truncates variable names to 8-byte short names (lowercase
            // with `_a`, `_b`, ... deduplication suffixes).
            let mut used: Vec<String> = Vec::new();
            for var in &mut to_save.dict.vars {
                let base: String = var.name.to_ascii_lowercase().chars().take(8).collect();
                let short = if !used.contains(&base) {
                    base
                } else {
                    let prefix: String = var.name.to_ascii_lowercase().chars().take(6).collect();
                    let mut chosen = base;
                    for ch in b'a'..=b'z' {
                        let cand = format!("{prefix}_{}", ch as char);
                        if !used.contains(&cand) {
                            chosen = cand;
                            break;
                        }
                    }
                    chosen
                };
                used.push(short.clone());
                var.name = short;
            }
        }
        let compression = compression.unwrap_or_else(|| crate::fsio::default_compression(&path));
        crate::fsio::write_system_file(self.session, &path, &to_save, compression)?;
        self.saved.insert(path.clone(), to_save.clone());
        self.saved.insert(norm_path(&path), to_save);
        Ok(())
    }

    /// The path a `FILE HANDLE` name stands for, or the word itself.
    fn handle_path(&self, word: &str) -> String {
        self.handles
            .get(&word.to_ascii_uppercase())
            .map(|h| h.path.clone())
            .unwrap_or_else(|| word.to_string())
    }

    pub fn file_handle(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        if cur.match_id("LABEL") {
            let mut label = String::new();
            while let Some(tok) = cur.next() {
                match &tok.kind {
                    TokenKind::Str(s) => label.push_str(s),
                    TokenKind::Word(w) => {
                        if !label.is_empty() {
                            label.push(' ');
                        }
                        label.push_str(w);
                    }
                    _ => {}
                }
            }
            self.data_mut().dict.file_label = label;
            return Ok(());
        }
        cur.match_id("HANDLE");
        let name = match cur.word() {
            Some(w) => w.to_string(),
            None => return Ok(()),
        };
        let mut path = name.clone();
        let mut mode = FileMode::Text;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("NAME") {
                cur.match_assign();
                if let Some(s) = cur.string() {
                    path = s.to_string();
                } else if let Some(w) = cur.word() {
                    path = w.to_string();
                }
            } else if cur.match_id("MODE") {
                cur.match_assign();
                if let Some(w) = cur.word()
                    && w.eq_ignore_ascii_case("BINARY")
                {
                    mode = FileMode::Binary;
                }
            } else {
                cur.next();
            }
        }
        self.handles
            .insert(name.to_ascii_uppercase(), FileHandle { name, path, mode });
        Ok(())
    }

    pub fn include(&mut self, _cmd: &Command) -> Result<()> {
        Err(Error::semantic("INCLUDE is not available in Stubhead"))
    }

    // ------------------------------------------------------------------
    // Output commands

    pub fn list(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        let mut vars: Vec<usize> = Vec::new();
        let mut numbered = false;
        let mut have_vars = false;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("VARIABLES") {
                cur.match_assign();
                vars = parse_var_list(self.data(), &mut cur, true)?;
                have_vars = true;
            } else if cur.match_id("FORMAT") {
                cur.match_assign();
                if cur.match_id("NUMBERED") {
                    numbered = true;
                } else {
                    cur.match_id("UNNUMBERED");
                }
            } else if cur.match_id("CASES") {
                cur.match_assign();
                while !cur.at_end() && !cur.peek_punct('/') {
                    cur.next();
                }
            } else if !have_vars {
                let group = parse_var_list(self.data(), &mut cur, true)?;
                if !group.is_empty() {
                    vars.extend(group);
                    have_vars = true;
                } else {
                    cur.next();
                }
            } else {
                cur.next();
            }
        }
        if vars.is_empty() {
            vars = (0..self.data().dict.vars.len()).collect();
        }
        let splits: Vec<usize> = self.data().dict.split.clone();
        let filter = self.data().dict.filter;
        let keep = self.case_keep(filter);
        if splits.is_empty() {
            self.emit_list(&vars, numbered, &keep);
        } else {
            for group in split_groups(self.data(), &splits, &keep) {
                self.emit_split_values(&splits, &group);
                self.emit_list(&vars, numbered, &group);
            }
        }
        Ok(())
    }

    fn case_keep(&self, filter: Option<usize>) -> Vec<bool> {
        let data = self.data();
        (0..data.n_cases())
            .map(|case| match filter {
                None => true,
                Some(idx) => match data.columns.get(idx).map(|c| &c.values) {
                    Some(ColumnValues::Num(v)) => {
                        let x = v.get(case).copied().unwrap_or(f64::NAN);
                        !x.is_nan() && x != 0.0
                    }
                    _ => true,
                },
            })
            .collect()
    }

    fn emit_list(&mut self, vars: &[usize], numbered: bool, keep: &[bool]) {
        let data = self.data();
        let mut columns: Vec<String> = Vec::new();
        if numbered {
            columns.push("Case Number".to_string());
        }
        for &idx in vars {
            columns.push(data.dict.vars[idx].name.clone());
        }
        let mut table = Table::new("Data List", columns);
        let mut case_no = 0usize;
        for (case, &kept) in keep.iter().take(data.n_cases()).enumerate() {
            if !kept {
                continue;
            }
            case_no += 1;
            let mut row: Vec<Cell> = Vec::new();
            if numbered {
                row.push(Cell::Num(case_no as f64, 0));
            }
            for &idx in vars {
                let numeric = data.dict.vars[idx].var_type.is_numeric();
                let missing = numeric
                    && data
                        .columns
                        .get(idx)
                        .map(|c| matches!(&c.values, ColumnValues::Num(v) if v.get(case).copied().unwrap_or(f64::NAN).is_nan()))
                        .unwrap_or(false);
                let mut text = format_cell(data, idx, case);
                if self.decimal == ',' && numeric && !missing {
                    text = text.replace('.', ",");
                }
                row.push(Cell::Text(text));
            }
            table.push_row(row);
        }
        self.session.emit(OutputItem::Table(table));
    }

    fn emit_split_values(&mut self, splits: &[usize], keep: &[bool]) {
        let data = self.data();
        let case = keep.iter().position(|k| *k).unwrap_or(0);
        let mut table = Table::new("Split Values", vec!["Variable".into(), "Value".into()]);
        for &idx in splits {
            table.push_row(vec![
                Cell::Text(data.dict.vars[idx].name.clone()),
                Cell::Text(split_value_text(data, idx, &format_cell(data, idx, case))),
            ]);
        }
        self.session.emit(OutputItem::Table(table));
    }

    pub fn print(&mut self, cmd: &Command) -> Result<()> {
        if cmd.tokens.is_empty() {
            self.flush()?;
            return Ok(());
        }
        let mut cur = Cur::new(&cmd.tokens);
        if cur.match_id("SPACE") {
            if cur.match_id("OUTFILE") {
                cur.match_assign();
                cur.next();
            }
            if !cur.at_end()
                && let Ok(expr) = expr::parse(cur.rest())
            {
                self.instrs.push(Instr::PrintSpace {
                    expr,
                    line: cmd.line,
                });
            }
            return Ok(());
        }
        cur.match_id("EJECT");
        let mut parts: Vec<PrintPart> = Vec::new();
        while !cur.at_end() {
            cur.match_punct('/');
            // One variable list: variables, literals and optional formats.
            let mut group: Vec<(PrintPart, bool)> = Vec::new();
            let mut tight = false;
            while !cur.at_end() && !cur.peek_punct('/') {
                if cur.match_id("OUTFILE") {
                    cur.match_assign();
                    cur.next();
                    continue;
                }
                if let Some(s) = cur.string() {
                    group.push((PrintPart::Text(s.to_string()), false));
                    continue;
                }
                if cur.match_punct('(') {
                    if let Some(fw) = cur.peek_word()
                        && let Ok(fmt) = parse_format_word(fw)
                    {
                        cur.next();
                        // Apply this format to the preceding unformatted variables in the group.
                        for (part, formatted) in group.iter_mut().rev() {
                            if *formatted {
                                break;
                            }
                            if let PrintPart::Var(_, _, ref mut fslot) = *part {
                                *fslot = Some(fmt);
                                *formatted = true;
                            } else {
                                break;
                            }
                        }
                    }
                    while !cur.at_end() && !cur.match_punct(')') {
                        cur.next();
                    }
                    continue;
                }
                if let Some(w) = cur.peek_word() {
                    let upper = w.to_ascii_uppercase();
                    if is_format_word(&upper) {
                        cur.next();
                        tight = true;
                        continue;
                    }
                    cur.next();
                    group.push((PrintPart::Var(w.to_string(), false, None), false));
                    continue;
                }
                let tok_number = matches!(cur.peek().map(|t| &t.kind), Some(TokenKind::Number(_)));
                if tok_number {
                    // Range format such as `1-2`: consume and mark the group.
                    cur.next();
                    if cur.match_punct('-') {
                        cur.next();
                    }
                    tight = true;
                    continue;
                }
                cur.next();
            }
            for (part, _) in group {
                match part {
                    PrintPart::Var(name, _, fmt) => parts.push(PrintPart::Var(name, tight, fmt)),
                    other => parts.push(other),
                }
            }
        }
        self.instrs.push(Instr::Print { parts });
        Ok(())
    }

    pub fn echo(&mut self, cmd: &Command) -> Result<()> {
        let mut text = String::new();
        for tok in &cmd.tokens {
            match &tok.kind {
                TokenKind::Str(s) => text.push_str(s),
                TokenKind::Word(w) => {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(w);
                }
                TokenKind::Punct(c) => text.push(*c),
                _ => {}
            }
        }
        self.session.emit(OutputItem::Text(text));
        Ok(())
    }

    pub fn show(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        let mut rows: Vec<Vec<Cell>> = Vec::new();
        while !cur.at_end() {
            cur.match_punct('/');
            if let Some(w) = cur.word() {
                let upper = w.to_ascii_uppercase();
                if upper == "N" {
                    let n = if self.has_data_source {
                        self.flush()?;
                        self.data().n_cases() as f64
                    } else {
                        f64::NAN
                    };
                    let value = if n.is_nan() {
                        "Unknown".to_string()
                    } else {
                        format!("{}", n)
                    };
                    rows.push(vec![Cell::Text("N".to_string()), Cell::Text(value)]);
                } else if let Some(cc_idx) = custom_currency_index(&upper) {
                    rows.push(vec![
                        Cell::Text(upper.clone()),
                        Cell::Text(self.custom_currency[cc_idx].clone()),
                    ]);
                } else if let Some(value) = self.settings.get(&upper) {
                    rows.push(vec![Cell::Text(upper.clone()), Cell::Text(value.clone())]);
                }
            } else {
                cur.next();
            }
        }
        if rows.is_empty() {
            return Ok(());
        }
        let mut table = Table::new("Settings", Vec::new());
        for row in rows {
            table.push_row(row);
        }
        self.session.emit(OutputItem::Table(table));
        Ok(())
    }

    pub fn host(&mut self, _cmd: &Command) -> Result<()> {
        Err(Error::semantic("HOST is not available in Stubhead"))
    }

    pub fn set(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        while !cur.at_end() {
            cur.match_punct('/');
            if let Some(name) = cur.peek_word() {
                let upper = name.to_ascii_uppercase();
                if self.settings.contains_key(&upper)
                    && cur
                        .peek_at(1)
                        .map(|t| matches!(t.kind, TokenKind::Punct('=')))
                        .unwrap_or(false)
                {
                    cur.next();
                    cur.next();
                    let value = match cur.peek().map(|t| t.kind.clone()) {
                        Some(TokenKind::Word(w)) => {
                            cur.next();
                            Some(w.to_ascii_uppercase())
                        }
                        Some(TokenKind::Number(n)) => {
                            cur.next();
                            Some(format!("{}", n as i64))
                        }
                        Some(TokenKind::Str(s)) => {
                            cur.next();
                            Some(s.to_ascii_uppercase())
                        }
                        _ => None,
                    };
                    if let Some(value) = value {
                        self.settings.insert(upper, value);
                    }
                    continue;
                }
            }
            if cur.match_id("DECIMAL") {
                cur.match_assign();
                if let Some(w) = cur.word() {
                    if w.eq_ignore_ascii_case("COMMA") {
                        self.decimal = ',';
                        self.session.settings.decimal_char = ',';
                    } else {
                        self.decimal = '.';
                        self.session.settings.decimal_char = '.';
                    }
                }
            } else if cur.match_id("FORMAT") {
                cur.match_assign();
                if let Some(w) = cur.word()
                    && let Ok(f) = parse_format_word(w)
                {
                    self.default_format = f;
                }
            } else if cur.match_id("LEADZERO") {
                cur.match_assign();
                if let Some(w) = cur.word() {
                    self.leadzero = w.eq_ignore_ascii_case("ON") || w.eq_ignore_ascii_case("YES");
                }
            } else if let Some(w) = cur.peek_word()
                && let Some(cc_idx) = custom_currency_index(&w.to_ascii_uppercase())
            {
                cur.next();
                cur.match_assign();
                if let Some(s) = cur.string() {
                    self.custom_currency[cc_idx] = s.to_string();
                }
            } else {
                cur.next();
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // DISPLAY

    pub fn display(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        let mut kind = String::new();
        let mut vars: Option<Vec<usize>> = None;
        if let Some(w) = cur.word() {
            kind = w.to_ascii_uppercase();
        }
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("VARIABLES") {
                cur.match_assign();
                vars = Some(parse_var_list(self.data(), &mut cur, false)?);
            } else {
                cur.next();
            }
        }
        match kind.as_str() {
            "DICTIONARY" => {
                if !self.materialized
                    && matches!(self.source, Source::InlineNext)
                    && self.ready_blocks.contains(&self.block_cursor)
                {
                    self.flush()?;
                }
                let indices = vars.unwrap_or_else(|| (0..self.data().dict.vars.len()).collect());
                self.display_dictionary(&indices);
                Ok(())
            }
            "MACROS" => {
                let mut list: Vec<(&str, u32, u32)> = self
                    .macros
                    .values()
                    .map(|m| (m.name.as_str(), m.start_line, m.end_line))
                    .collect();
                list.sort_by_key(|a| a.0.to_ascii_lowercase());
                let mut table = Table::new(
                    "Macros",
                    vec!["Name".to_string(), "Source Location".to_string()],
                );
                let src = self.source_name.clone();
                for (name, s, e) in list {
                    let loc = if s == e {
                        if src.is_empty() {
                            format!("{s}")
                        } else {
                            format!("{src}:{s}")
                        }
                    } else if src.is_empty() {
                        format!("{s}-{e}")
                    } else {
                        format!("{src}:{s}-{e}")
                    };
                    table.push_row(vec![Cell::Text(name.to_string()), Cell::Text(loc)]);
                }
                self.session.emit(OutputItem::Table(table));
                Ok(())
            }
            "SCRATCH" => {
                if self.scratch_vars.is_empty() {
                    self.emit_diag(cmd.line, "note", "DISPLAY: No variables to display.");
                } else {
                    let mut table = Table::new("Variables", vec!["Name".to_string()]);
                    for name in &self.scratch_vars {
                        table.push_row(vec![Cell::Text(name.clone())]);
                    }
                    self.session.emit(OutputItem::Table(table));
                }
                Ok(())
            }
            "VARIABLES" => {
                let indices = vars.unwrap_or_else(|| (0..self.data().dict.vars.len()).collect());
                self.display_variables_short(&indices);
                Ok(())
            }
            "NAMES" => {
                let mut table = Table::new("Variables", vec!["Name".into()]);
                let data = self.data();
                for (idx, var) in data.dict.vars.iter().enumerate() {
                    if idx < data.columns.len() {
                        table.push_row(vec![Cell::Text(var.name.clone())]);
                    }
                }
                self.session.emit(OutputItem::Table(table));
                Ok(())
            }
            "INDEX" => {
                let mut table = Table::new("Variables", vec!["Name".into(), "Position".into()]);
                let data = self.data();
                for (idx, var) in data.dict.vars.iter().enumerate() {
                    table.push_row(vec![
                        Cell::Text(var.name.clone()),
                        Cell::Text((idx + 1).to_string()),
                    ]);
                }
                self.session.emit(OutputItem::Table(table));
                Ok(())
            }
            "LABELS" => {
                let mut table = Table::new(
                    "Variables",
                    vec!["Name".into(), "Position".into(), "Label".into()],
                );
                let data = self.data();
                for (idx, var) in data.dict.vars.iter().enumerate() {
                    table.push_row(vec![
                        Cell::Text(var.name.clone()),
                        Cell::Text((idx + 1).to_string()),
                        Cell::Text(var.label.clone()),
                    ]);
                }
                self.session.emit(OutputItem::Table(table));
                Ok(())
            }
            "FILE" => {
                let label = self.data().dict.file_label.clone();
                let mut table = Table::new("File Label", Vec::new());
                table.push_row(vec![
                    Cell::Text("Label".to_string()),
                    Cell::Text(if label.is_empty() {
                        "(none)".to_string()
                    } else {
                        label
                    }),
                ]);
                self.session.emit(OutputItem::Table(table));
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn display_dictionary(&mut self, indices: &[usize]) {
        let data = self.data().clone();
        let any_label = indices
            .iter()
            .any(|&i| i < data.dict.vars.len() && !data.dict.vars[i].label.is_empty());
        let mut titles = vec!["Name".to_string(), "Position".to_string()];
        if any_label {
            titles.push("Label".to_string());
        }
        titles.push("Measurement Level".to_string());
        titles.push("Role".to_string());
        titles.push("Width".to_string());
        titles.push("Alignment".to_string());
        titles.push("Print Format".to_string());
        titles.push("Write Format".to_string());
        let mut table = Table::new("Variables", titles);
        for &idx in indices {
            let var = match data.dict.vars.get(idx) {
                Some(v) => v,
                None => continue,
            };
            let mut row = vec![
                Cell::Text(var.name.clone()),
                Cell::Text((idx + 1).to_string()),
            ];
            if any_label {
                row.push(Cell::Text(var.label.clone()));
            }
            row.push(Cell::Text(measure_name(var.measure)));
            row.push(Cell::Text(role_name(var.role)));
            row.push(Cell::Text(var.var_type.width().to_string()));
            row.push(Cell::Text(alignment_name(var.alignment)));
            row.push(Cell::Text(spec_string(var.print_format)));
            row.push(Cell::Text(spec_string(var.write_format)));
            table.push_row(row);
        }
        self.session.emit(OutputItem::Table(table));

        // Value labels table.
        let mut label_rows: Vec<Vec<Cell>> = Vec::new();
        for &idx in indices {
            let var = match data.dict.vars.get(idx) {
                Some(v) => v,
                None => continue,
            };
            let labels = match &var.value_labels {
                Some(l) if !l.labels.is_empty() => l,
                _ => continue,
            };
            let var_text = if var.label.is_empty() {
                var.name.clone()
            } else {
                var.label.clone()
            };
            for (i, (value, label)) in labels.labels.iter().enumerate() {
                let value_text = match value {
                    Value::Num(x) => format_num(var.print_format, *x),
                    Value::Str(s) => s.trim_end().trim_start().to_string(),
                };
                label_rows.push(vec![
                    Cell::Text(if i == 0 {
                        var_text.clone()
                    } else {
                        String::new()
                    }),
                    Cell::Text(value_text),
                    Cell::Text(label.clone()),
                ]);
            }
        }
        if !label_rows.is_empty() {
            let mut table = Table::new(
                "Value Labels",
                vec!["Variable Value".into(), String::new(), "Label".into()],
            );
            for row in label_rows {
                table.push_row(row);
            }
            self.session.emit(OutputItem::Table(table));
        }
    }

    fn display_variables_short(&mut self, indices: &[usize]) {
        let data = self.data();
        let any_missing = indices.iter().any(|&idx| {
            data.dict
                .vars
                .get(idx)
                .map(|v| !matches!(v.missing, MissingRules::None))
                .unwrap_or(false)
        });
        let mut titles = vec![
            "Name".to_string(),
            "Position".to_string(),
            "Print Format".to_string(),
            "Write Format".to_string(),
        ];
        if any_missing {
            titles.push("Missing Values".to_string());
        }
        let mut table = Table::new("Variables", titles);
        for &idx in indices {
            let var = match data.dict.vars.get(idx) {
                Some(v) => v,
                None => continue,
            };
            let mut row = vec![
                Cell::Text(var.name.clone()),
                Cell::Text((idx + 1).to_string()),
                Cell::Text(spec_string(var.print_format)),
                Cell::Text(spec_string(var.write_format)),
            ];
            if any_missing {
                row.push(Cell::Text(missing_text(var)));
            }
            table.push_row(row);
        }
        self.session.emit(OutputItem::Table(table));
    }

    // ------------------------------------------------------------------
    // Transformations

    pub fn compute(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        let target = match cur.word() {
            Some(w) => w.to_string(),
            None => return Err(Error::semantic("COMPUTE requires a target".to_string())),
        };
        if let Some(instr) = self.vector_assignment(&target, &mut cur, "COMPUTE")? {
            self.instrs.push(instr);
            return Ok(());
        }
        cur.match_assign();
        let mut expr = expr::parse(cur.rest())?;
        self.resolve_expr(&mut expr, std::slice::from_ref(&target))?;
        if target.starts_with('#') {
            if !self
                .scratch_vars
                .iter()
                .any(|s| s.eq_ignore_ascii_case(&target))
            {
                self.scratch_vars.push(target.clone());
            }
        } else if self.data().dict.by_name(&target).is_none() {
            let mut var = Variable::new(target.clone(), VarType::Numeric);
            var.print_format = Format::f8_2();
            var.write_format = var.print_format;
            let idx = add_variable(self.data_mut(), var, Some(Val::Num(0.0)));
            let _ = idx;
        }
        self.instrs.push(Instr::Compute { target, expr });
        Ok(())
    }

    /// `name(index) = expr` where `name` is a VECTOR: the assignment as an
    /// instruction, or `None` when `name` is not followed by `(` (an ordinary
    /// target). An unknown vector is an error rather than a new variable.
    fn vector_assignment(&self, name: &str, cur: &mut Cur, command: &str) -> Result<Option<Instr>> {
        if !cur.peek_punct('(') {
            return Ok(None);
        }
        let members = self
            .vectors
            .get(&name.to_ascii_uppercase())
            .filter(|m| m.iter().all(|v| self.data().dict.by_name(v).is_some()))
            .cloned()
            .ok_or_else(|| {
                Error::semantic(format!("{command}: there is no vector named {name}."))
            })?;
        cur.match_punct('(');
        let start = cur.save();
        let mut depth = 1;
        let mut end = start;
        while let Some(tok) = cur.next() {
            match tok.kind {
                TokenKind::Punct('(') => depth += 1,
                TokenKind::Punct(')') => {
                    depth -= 1;
                    if depth == 0 {
                        end = cur.save() - 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        if depth != 0 {
            return Err(Error::semantic(format!(
                "{command}: expecting `)` after the index of vector {name}."
            )));
        }
        let mut index = expr::parse(&cur_tokens(cur.tokens(), start, end))?;
        self.resolve_expr(&mut index, &[])?;
        if !cur.match_assign() {
            return Err(Error::semantic(format!("{command}: expecting `=`.")));
        }
        let mut expr = expr::parse(cur.rest())?;
        self.resolve_expr(&mut expr, &[])?;
        Ok(Some(Instr::ComputeVector {
            members,
            index,
            expr,
        }))
    }

    pub fn if_cmd(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        let mut cond = if cur.match_punct('(') {
            let start = cur.save();
            let mut depth = 1;
            let mut end = start;
            while let Some(tok) = cur.next() {
                match tok.kind {
                    TokenKind::Punct('(') => depth += 1,
                    TokenKind::Punct(')') => {
                        depth -= 1;
                        if depth == 0 {
                            end = cur.save() - 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            expr::parse(&cur_tokens(&cmd.tokens, start, end))?
        } else {
            let rest = cur.rest().to_vec();
            expr::parse(&rest)?
        };
        self.resolve_expr(&mut cond, &[])?;
        // Optional target assignment.
        let mut then = Vec::new();
        if !cur.at_end()
            && let Some(target) = cur.word()
        {
            if let Some(instr) = self.vector_assignment(target, &mut cur, "IF")? {
                then.push(instr);
            } else if cur.match_assign() {
                let mut expr = expr::parse(cur.rest())?;
                self.resolve_expr(&mut expr, &[target.to_string()])?;
                if self.data().dict.by_name(target).is_none() && !target.starts_with('#') {
                    let mut var = Variable::new(target, VarType::Numeric);
                    var.print_format = Format::f8_2();
                    var.write_format = var.print_format;
                    add_variable(self.data_mut(), var, Some(Val::Num(0.0)));
                }
                then.push(Instr::Compute {
                    target: target.to_string(),
                    expr,
                });
            }
        }
        self.instrs.push(Instr::If {
            cond,
            then,
            elifs: Vec::new(),
            els: Vec::new(),
        });
        Ok(())
    }

    pub fn recode(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        // Source variables in dictionary order, as PSPP's parse_variables:
        // an unknown name used to make RECODE a silent no-op, and `a TO b`
        // was expanded by name pattern rather than by the dictionary.
        let mut sources: Vec<String> = Vec::new();
        while let Some(w) = cur.peek_word() {
            let word = w.to_string();
            cur.next();
            let dict = &self.data().dict;
            let start = dict.by_name(&word).ok_or_else(|| {
                Error::semantic(format!("RECODE: {word} is not a variable name."))
            })?;
            if cur.match_id("TO") {
                let end_w = cur.word().ok_or_else(|| {
                    Error::semantic("RECODE: expecting a variable name after TO.".to_string())
                })?;
                let end = dict.by_name(end_w).ok_or_else(|| {
                    Error::semantic(format!("RECODE: {end_w} is not a variable name."))
                })?;
                if start > end {
                    return Err(Error::semantic(format!(
                        "RECODE: {word} TO {end_w} is not valid syntax since {word} is after {end_w} in the dictionary."
                    )));
                }
                for i in start..=end {
                    sources.push(dict.vars[i].name.clone());
                }
            } else {
                sources.push(dict.vars[start].name.clone());
            }
            cur.match_punct(',');
        }
        let mut specs: Vec<RecodeSpec> = Vec::new();
        let convert = false;
        while cur.match_punct('(') {
            if cur.match_id("CONVERT") {
                cur.match_punct(')');
                specs.push(RecodeSpec {
                    from: RecodeFrom::Convert,
                    to: RecodeTo::Convert,
                });
                continue;
            }
            // Collect the from list up to `=`.
            let mut from_tokens: Vec<Token> = Vec::new();
            let mut depth = 0i32;
            let mut has_assign = false;
            while let Some(tok) = cur.peek() {
                match &tok.kind {
                    TokenKind::Punct('(') => depth += 1,
                    TokenKind::Punct(')') => {
                        if depth == 0 {
                            break;
                        }
                        depth -= 1;
                    }
                    TokenKind::Punct('=') if depth == 0 => {
                        has_assign = true;
                        break;
                    }
                    _ => {}
                }
                from_tokens.push(tok.clone());
                cur.next();
            }
            let to_tokens = if has_assign {
                cur.next(); // '='
                let mut to = Vec::new();
                let mut depth = 0i32;
                while let Some(tok) = cur.peek() {
                    match &tok.kind {
                        TokenKind::Punct('(') => depth += 1,
                        TokenKind::Punct(')') => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                        }
                        _ => {}
                    }
                    to.push(tok.clone());
                    cur.next();
                }
                to
            } else {
                Vec::new()
            };
            cur.match_punct(')');
            let froms = parse_recode_froms(&from_tokens);
            let to = parse_recode_to(&to_tokens)?;
            for from in froms {
                specs.push(RecodeSpec {
                    from,
                    to: to.clone(),
                });
            }
        }
        let mut targets: Option<Vec<String>> = None;
        if cur.match_id("INTO") {
            let mut list = Vec::new();
            while !cur.at_end() && !cur.peek_punct('/') {
                if let Some(w) = cur.word() {
                    list.push(w.to_string());
                } else {
                    cur.next();
                }
            }
            targets = Some(list);
        }
        if let Some(list) = &targets {
            for name in list.iter() {
                if self.data().dict.by_name(name).is_none() {
                    let spec_value_is_str = specs
                        .iter()
                        .any(|s| matches!(s.to, RecodeTo::Value(Value::Str(_))));
                    if spec_value_is_str {
                        let mut var = Variable::new(name.clone(), VarType::String(8));
                        var.print_format = Format::a(8);
                        var.write_format = var.print_format;
                        var.alignment = stubhead_core::Alignment::Left;
                        var.measure = Measure::Nominal;
                        add_variable(self.data_mut(), var, None);
                    } else {
                        let mut var = Variable::new(name.clone(), VarType::Numeric);
                        var.print_format = Format::f8_2();
                        var.write_format = var.print_format;
                        add_variable(self.data_mut(), var, Some(Val::Sysmis));
                    }
                }
            }
        }
        self.instrs.push(Instr::Recode(RecodeCmd {
            sources,
            targets,
            specs,
            convert,
        }));
        Ok(())
    }

    pub fn count(&mut self, cmd: &Command) -> Result<()> {
        let mut rest = cmd.tokens.clone();
        loop {
            if rest.is_empty() {
                break;
            }
            if matches!(rest.first().map(|t| &t.kind), Some(TokenKind::Punct('/'))) {
                rest.remove(0);
            }
            let mut cur = Cur::new(&rest);
            let target = match cur.word() {
                Some(w) => w.to_string(),
                None => break,
            };
            cur.match_assign();
            // Variable list up to the pattern group.
            let mut vars: Vec<String> = Vec::new();
            while let Some(w) = cur.peek_word() {
                let word = w.to_string();
                cur.next();
                vars.push(word);
                if cur.peek_punct('(') {
                    break;
                }
            }
            let mut patterns = Vec::new();
            if cur.match_punct('(') {
                let mut group: Vec<Token> = Vec::new();
                let mut depth = 1;
                while let Some(tok) = cur.next() {
                    match &tok.kind {
                        TokenKind::Punct('(') => depth += 1,
                        TokenKind::Punct(')') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    group.push(tok.clone());
                }
                patterns = parse_count_patterns(&group);
            }
            if self.data().dict.by_name(&target).is_none() {
                let mut var = Variable::new(target.clone(), VarType::Numeric);
                var.print_format = Format::f8_2();
                var.write_format = var.print_format;
                add_variable(self.data_mut(), var, Some(Val::Num(0.0)));
            }
            self.instrs.push(Instr::Count {
                target,
                vars,
                patterns,
            });
            // Advance to the next group.
            let mut pos = cur.save();
            while pos < rest.len() && !matches!(rest[pos].kind, TokenKind::Punct('/')) {
                pos += 1;
            }
            if pos >= rest.len() {
                break;
            }
            rest = rest[pos + 1..].to_vec();
        }
        Ok(())
    }

    pub fn autorecode(&mut self, cmd: &Command) -> Result<()> {
        if self.temporary.is_some() {
            if let Some(src_line) = self.source_lines.get(cmd.line.saturating_sub(1) as usize)
                && let Some(pos) = src_line.to_ascii_lowercase().find("autorecode")
            {
                self.emit_diag_span(
                    cmd.line,
                    pos + 1,
                    pos + 10,
                    "warning",
                    "AUTORECODE: AUTORECODE ignores TEMPORARY.  Temporary transformations will be made permanent.",
                );
            } else {
                self.emit_diag(
                    cmd.line,
                    "warning",
                    "AUTORECODE: AUTORECODE ignores TEMPORARY.  Temporary transformations will be made permanent.",
                );
            }
            self.temporary = None;
        }
        // Bring the dictionary up to date so the source list resolves against
        // variables created earlier in the script (STRING, COMPUTE, …).
        self.flush()?;
        let toks = &cmd.tokens;
        let mut cur = Cur::new(toks);
        cur.match_id("VARIABLES");
        cur.match_assign();

        // The source list runs up to INTO (optionally preceded by `/`).
        let src_start = cur.save();
        let into_at = toks[src_start..]
            .iter()
            .position(|t| matches!(&t.kind, TokenKind::Word(w) if w.eq_ignore_ascii_case("INTO")))
            .map(|i| src_start + i)
            .ok_or_else(|| Error::semantic("AUTORECODE: expecting INTO".to_string()))?;
        let mut src_end = into_at;
        if src_end > src_start && matches!(&toks[src_end - 1].kind, TokenKind::Punct('/')) {
            src_end -= 1;
        }
        let mut src_cur = Cur::new(&toks[src_start..src_end]);
        let src_idx = parse_var_list(self.data(), &mut src_cur, true)?;
        if !src_cur.at_end() {
            return Err(Error::semantic(
                "AUTORECODE: syntax error in the source variable list".to_string(),
            ));
        }
        if src_idx.is_empty() {
            return Err(Error::semantic(
                "AUTORECODE: expecting a variable name before INTO".to_string(),
            ));
        }
        let mut vars: Vec<String> = Vec::new();
        for &i in &src_idx {
            let name = self.data().dict.vars[i].name.clone();
            if vars.iter().any(|v| v.eq_ignore_ascii_case(&name)) {
                return Err(Error::semantic(format!(
                    "AUTORECODE: variable {name} appears twice in variable list."
                )));
            }
            if name.starts_with('#') {
                return Err(Error::semantic(format!(
                    "AUTORECODE: scratch variable {name} not allowed here."
                )));
            }
            vars.push(name);
        }

        cur.restore(into_at + 1);
        cur.match_assign();
        // Targets are new names; `A1 TO A3` names a numbered sequence, as on
        // DATA LIST.
        let mut targets: Vec<String> = Vec::new();
        while let Some(w) = cur.peek_word() {
            let word = w.to_string();
            cur.next();
            if cur.match_id("TO") {
                let end = cur.word().ok_or_else(|| {
                    Error::semantic("AUTORECODE: variable name expected after TO".to_string())
                })?;
                let prefix = word.trim_end_matches(|c: char| c.is_ascii_digit());
                let end_prefix = end.trim_end_matches(|c: char| c.is_ascii_digit());
                let (Some(a), Some(b)) = (trailing_number(&word), trailing_number(end)) else {
                    return Err(Error::semantic(format!(
                        "AUTORECODE: {word} TO {end} needs names ending in numbers."
                    )));
                };
                if !prefix.eq_ignore_ascii_case(end_prefix) || a > b {
                    return Err(Error::semantic(format!(
                        "AUTORECODE: {word} TO {end} is not a numbered range."
                    )));
                }
                let width = word.len() - prefix.len();
                for i in a..=b {
                    targets.push(format!("{prefix}{i:0width$}"));
                }
            } else {
                targets.push(word);
            }
        }
        if targets.len() != vars.len() {
            return Err(Error::semantic(format!(
                "AUTORECODE: Source variable count ({}) does not match target variable count ({}).",
                vars.len(),
                targets.len()
            )));
        }
        for (i, name) in targets.iter().enumerate() {
            if self.data().dict.by_name(name).is_some()
                || targets[..i].iter().any(|t| t.eq_ignore_ascii_case(name))
            {
                return Err(Error::semantic(format!(
                    "AUTORECODE: Target variable {name} duplicates existing variable {name}."
                )));
            }
        }

        let mut descend = false;
        let mut print = false;
        let mut group = false;
        let mut blank_missing = false;
        while cur.match_punct('/') {
            if cur.match_kw("DESCENDING") {
                descend = true;
            } else if cur.match_kw("ASCENDING") {
                descend = false;
            } else if cur.match_kw("PRINT") {
                print = true;
            } else if cur.match_kw("GROUP") {
                group = true;
            } else if cur.match_kw("BLANK") {
                cur.match_assign();
                if cur.match_kw("MISSING") {
                    blank_missing = true;
                } else if cur.match_kw("VALID") {
                    blank_missing = false;
                } else {
                    return Err(Error::semantic(
                        "AUTORECODE: /BLANK needs VALID or MISSING".to_string(),
                    ));
                }
            } else {
                let found = cur.peek_word().unwrap_or("").to_string();
                return Err(Error::semantic(format!(
                    "AUTORECODE: unknown subcommand {found}; expecting DESCENDING, PRINT, GROUP or BLANK"
                )));
            }
        }
        if !cur.at_end() {
            return Err(Error::semantic(
                "AUTORECODE: syntax error expecting end of command".to_string(),
            ));
        }
        if group {
            let first_str = matches!(
                self.data().dict.vars[src_idx[0]].var_type,
                VarType::String(_)
            );
            if let Some(&bad) = src_idx.iter().find(|&&i| {
                matches!(self.data().dict.vars[i].var_type, VarType::String(_)) != first_str
            }) {
                return Err(Error::semantic(format!(
                    "AUTORECODE: /GROUP needs all string or all numeric variables; {} differs from {}.",
                    self.data().dict.vars[bad].name,
                    self.data().dict.vars[src_idx[0]].name
                )));
            }
        }
        self.instrs.push(Instr::AutoCode(AutoCodeCmd {
            vars,
            targets,
            descend,
            print,
            group,
            blank_missing,
        }));
        // AUTORECODE reads the data immediately so /PRINT output appears even
        // without a following procedure.
        self.flush()?;
        Ok(())
    }

    pub fn select_if(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("IF");
        let mut expr = expr::parse(cur.rest())?;
        self.resolve_expr(&mut expr, &[])?;
        self.flush()?;
        let lag = self.data().clone();
        let n = self.data().n_cases();
        let mut keep = Vec::with_capacity(n);
        for case in 0..n {
            let scratch = HashMap::new();
            let value = {
                let data: &Dataset = self.data();
                Eval {
                    data,
                    case,
                    scratch: &scratch,
                    lag: Some(&lag),
                    filter_missing: false,
                }
                .eval(&expr)
            };
            keep.push(expr::truthy(&value));
        }
        retain_cases(self.data_mut(), &keep);
        if let Some(snap) = &mut self.temporary
            && snap.dataset == self.session.active
        {
            let mut k = 0;
            snap.orig_cases.retain(|_| {
                let keep_it = keep.get(k).copied().unwrap_or(false);
                k += 1;
                keep_it
            });
        }
        Ok(())
    }

    pub fn filter(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("BY");
        if cur.at_end()
            || cur
                .peek_word()
                .map(|w| w.eq_ignore_ascii_case("OFF"))
                .unwrap_or(false)
        {
            self.data_mut().dict.filter = None;
            return Ok(());
        }
        if let Some(w) = cur.word() {
            if w.eq_ignore_ascii_case("OFF") {
                self.data_mut().dict.filter = None;
                return Ok(());
            }
            let idx = self.data().dict.by_name(w);
            self.data_mut().dict.filter = idx;
        }
        Ok(())
    }

    pub fn weight(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("BY");
        if let Some(w) = cur.word() {
            if w.eq_ignore_ascii_case("OFF") {
                self.data_mut().dict.weight = None;
                return Ok(());
            }
            self.data_mut().dict.weight = self.data().dict.by_name(w);
        }
        Ok(())
    }

    pub fn missing_values(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        if let Some(w) = cur.peek_word()
            && matches!(
                w.to_ascii_uppercase().as_str(),
                "VAL" | "VALU" | "VALUE" | "VALUES"
            )
        {
            cur.next();
        }
        loop {
            if cur.at_end() {
                break;
            }
            cur.match_punct('/');
            let mut names: Vec<String> = Vec::new();
            loop {
                if cur.at_end() || cur.peek_punct('(') {
                    break;
                }
                if cur.peek_punct('/') {
                    cur.next();
                    continue;
                }
                let word = match cur.word() {
                    Some(w) => w.to_string(),
                    None => {
                        cur.next();
                        continue;
                    }
                };
                if cur.match_id("TO") {
                    let end_name = cur.word().unwrap_or("");
                    names.extend(crate::commands::range_names(&word, end_name));
                } else {
                    names.push(word);
                }
            }
            if !cur.match_punct('(') {
                break;
            }
            let mut group: Vec<Token> = Vec::new();
            let mut depth = 1;
            while let Some(tok) = cur.next() {
                match &tok.kind {
                    TokenKind::Punct('(') => depth += 1,
                    TokenKind::Punct(')') => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                group.push(tok.clone());
            }
            let spec = parse_missing_spec(&group);
            for name in &names {
                if let Some(idx) = self.data().dict.by_name(name) {
                    self.data_mut().dict.vars[idx].missing = spec.clone();
                }
            }
            if names.is_empty() {
                break;
            }
        }
        Ok(())
    }

    pub fn apply_dictionary(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("DICTIONARY");
        let mut from_path: Option<String> = None;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("FROM") {
                cur.match_assign();
                if let Some(s) = cur.string() {
                    from_path = Some(s.to_string());
                } else if let Some(w) = cur.word() {
                    from_path = Some(w.to_string());
                }
            } else {
                cur.next();
            }
        }
        let Some(path) = from_path else {
            return Ok(());
        };
        let src = if let Some(saved) = self.saved.get(&path) {
            saved.clone()
        } else if let Some(saved) = self.saved.get(&norm_path(&path)) {
            saved.clone()
        } else {
            crate::fsio::read_sav(self.session, &path)?
        };
        for sv in &src.dict.vars {
            if let Some(idx) = self.data().dict.by_name(&sv.name) {
                let dst_is_num = self.data().dict.vars[idx].var_type.is_numeric();
                if dst_is_num == sv.var_type.is_numeric() {
                    let dst = &mut self.data_mut().dict.vars[idx];
                    if !sv.label.is_empty() {
                        dst.label = sv.label.clone();
                    }
                    if sv.value_labels.is_some() {
                        dst.value_labels = sv.value_labels.clone();
                    }
                    dst.missing = sv.missing.clone();
                    dst.print_format = sv.print_format;
                    dst.write_format = sv.write_format;
                    dst.measure = sv.measure;
                    dst.alignment = sv.alignment;
                } else {
                    let dst_ty = if dst_is_num { "numeric" } else { "string" };
                    let src_ty = if sv.var_type.is_numeric() {
                        "numeric"
                    } else {
                        "string"
                    };
                    let msg = format!(
                        "APPLY DICTIONARY: Variable {} is {dst_ty} in target file, but {src_ty} in source file.",
                        sv.name
                    );
                    self.emit_diag(cmd.line, "warning", &msg);
                }
            }
        }
        Ok(())
    }

    pub fn sysfile_info(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("INFO");
        cur.match_punct('/');
        cur.match_id("FILE");
        cur.match_assign();
        let path = if let Some(s) = cur.string() {
            s.to_string()
        } else if let Some(w) = cur.word() {
            w.to_string()
        } else {
            return Err(Error::semantic("SYSFILE INFO requires a file".to_string()));
        };
        let ds = if let Some(saved) = self.saved.get(&path) {
            saved.clone()
        } else if let Some(saved) = self.saved.get(&norm_path(&path)) {
            saved.clone()
        } else {
            crate::fsio::read_sav(self.session, &path)?
        };
        let mut info = Table::new("File Information", vec!["File".into(), path]);
        info.push_row(vec![
            Cell::Text("Variables".into()),
            Cell::Num(ds.dict.vars.len() as f64, 0),
        ]);
        info.push_row(vec![
            Cell::Text("Cases".into()),
            Cell::Num(ds.n_cases() as f64, 0),
        ]);
        info.push_row(vec![
            Cell::Text("Type".into()),
            Cell::Text("SPSS System File".into()),
        ]);
        let weight_str = match ds.dict.weight {
            Some(wi) => ds.dict.vars[wi].name.clone(),
            None => "Not weighted".into(),
        };
        info.push_row(vec![Cell::Text("Weight".into()), Cell::Text(weight_str)]);
        self.session.emit(OutputItem::Table(info));

        let saved_active = self.data().clone();
        *self.data_mut() = ds;
        let indices: Vec<usize> = (0..self.data().dict.vars.len()).collect();
        self.display_dictionary(&indices);
        *self.data_mut() = saved_active;
        Ok(())
    }

    pub fn add_cmd(&mut self, cmd: &Command) -> Result<()> {
        if cmd
            .tokens
            .first()
            .and_then(|t| t.word())
            .is_some_and(|w| w.eq_ignore_ascii_case("VALUE") || w.eq_ignore_ascii_case("VAL"))
        {
            let sub = Command {
                name: "VALUE".to_string(),
                tokens: cmd.tokens[1..].to_vec(),
                line: cmd.line,
            };
            return self.set_value_labels(&sub, false);
        }
        Ok(())
    }

    /// VALUE LABELS: each listed variable's labels are replaced by the new set.
    pub fn value_labels(&mut self, cmd: &Command) -> Result<()> {
        self.set_value_labels(cmd, true)
    }

    /// VALUE LABELS (`replace`) or ADD VALUE LABELS (keep the other labels).
    /// Either way a value that already has a label gets the new one.
    fn set_value_labels(&mut self, cmd: &Command, replace: bool) -> Result<()> {
        let mut rest = cmd.tokens.clone();
        if rest.first().and_then(|t| t.word()).is_some_and(|w| {
            matches!(
                w.to_ascii_uppercase().as_str(),
                "LAB" | "LABE" | "LABEL" | "LABELS"
            )
        }) {
            rest.remove(0);
        }
        loop {
            if rest.is_empty() {
                break;
            }
            if matches!(rest.first().map(|t| &t.kind), Some(TokenKind::Punct('/'))) {
                rest.remove(0);
            }
            let mut cur = Cur::new(&rest);
            let mut targets: Vec<String> = Vec::new();
            while let Some(w) = cur.peek_word() {
                let word = w.to_string();
                cur.next();
                if cur.match_id("TO") {
                    let end = cur.word().unwrap_or("");
                    targets.extend(crate::commands::range_names(&word, end));
                } else {
                    targets.push(word);
                }
            }
            let mut labels: Vec<(Value, String)> = Vec::new();
            while !cur.at_end() && !cur.peek_punct('/') {
                let value = match cur.peek().map(|t| t.kind.clone()) {
                    Some(TokenKind::Number(n)) => {
                        cur.next();
                        Value::Num(n)
                    }
                    Some(TokenKind::Str(s)) => {
                        cur.next();
                        Value::Str(s)
                    }
                    Some(TokenKind::Punct('-')) => {
                        cur.next();
                        let n = cur.number().unwrap_or(0.0);
                        Value::Num(-n)
                    }
                    Some(TokenKind::Word(w)) => {
                        let upper = w.to_ascii_uppercase();
                        if upper == "THRU" {
                            cur.next();
                            continue;
                        }
                        cur.next();
                        Value::Str(w)
                    }
                    _ => {
                        cur.next();
                        continue;
                    }
                };
                let label = cur.string().unwrap_or("").to_string();
                labels.push((value, label));
            }
            for name in &targets {
                if let Some(idx) = self.data().dict.by_name(name) {
                    let var_fmt = self.data().dict.vars[idx].print_format;
                    let is_date = matches!(
                        var_fmt.kind,
                        FormatKind::Date
                            | FormatKind::Adate
                            | FormatKind::Edate
                            | FormatKind::SDate
                            | FormatKind::DateTime
                            | FormatKind::YmdHms
                    );
                    let mut all = if replace {
                        Default::default()
                    } else {
                        self.data().dict.vars[idx]
                            .value_labels
                            .clone()
                            .unwrap_or_default()
                    };
                    for (val, lbl) in &labels {
                        let converted = if is_date
                            && let Value::Str(s) = val
                            && let Some(secs) = crate::format::parse_date_string(s, var_fmt.kind)
                        {
                            Value::Num(secs)
                        } else {
                            val.clone()
                        };
                        all.set(converted, lbl.clone());
                    }
                    self.data_mut().dict.vars[idx].value_labels = Some(all);
                }
            }
            let mut pos = cur.save();
            while pos < rest.len() && !matches!(rest[pos].kind, TokenKind::Punct('/')) {
                pos += 1;
            }
            if pos >= rest.len() {
                break;
            }
            rest = rest[pos + 1..].to_vec();
        }
        Ok(())
    }

    pub fn variable_labels(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        if let Some(w) = cur.peek_word() {
            let upper = w.to_ascii_uppercase();
            if matches!(upper.as_str(), "LEV" | "LEVE" | "LEVEL" | "LEVELS") {
                cur.next();
                while !cur.at_end() {
                    cur.match_punct('/');
                    let vars = parse_var_list(self.data(), &mut cur, false)?;
                    if vars.is_empty() {
                        cur.next();
                        continue;
                    }
                    if !cur.match_punct('(') {
                        continue;
                    }
                    let measure = cur.word().map(|m| match m.to_ascii_uppercase().as_str() {
                        "SCALE" | "SCA" | "SCAL" => Measure::Scale,
                        "ORDINAL" | "ORD" | "ORDI" | "ORDIN" | "ORDINA" => Measure::Ordinal,
                        "NOMINAL" | "NOM" | "NOMI" | "NOMIN" | "NOMINA" => Measure::Nominal,
                        _ => Measure::Unknown,
                    });
                    while !cur.at_end() && !cur.match_punct(')') {
                        cur.next();
                    }
                    if let Some(measure) = measure {
                        for idx in vars {
                            self.data_mut().dict.vars[idx].measure = measure;
                        }
                    }
                }
                return Ok(());
            }
            if matches!(upper.as_str(), "LAB" | "LABE" | "LABEL" | "LABELS") {
                cur.next();
            }
        }
        loop {
            if cur.at_end() {
                break;
            }
            cur.match_punct('/');
            let name = match cur.word() {
                Some(w) => w.to_string(),
                None => break,
            };
            let label = cur.string().unwrap_or("").to_string();
            if let Some(idx) = self.data().dict.by_name(&name) {
                self.data_mut().dict.vars[idx].label = label;
            }
        }
        Ok(())
    }

    pub fn formats(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        while !cur.at_end() {
            cur.match_punct('/');
            let vars = parse_var_list(self.data(), &mut cur, false)?;
            if vars.is_empty() {
                cur.next();
                continue;
            }
            if !cur.match_punct('(') {
                continue;
            }
            let mut format = Format::f8_2();
            if let Some(w) = cur.word() {
                format = parse_format_word(w)?;
                if format.width == 0 {
                    format.width = default_input_width(format.kind).max(1);
                }
            }
            while !cur.at_end() && !cur.match_punct(')') {
                cur.next();
            }
            for idx in vars {
                let var = &mut self.data_mut().dict.vars[idx];
                var.print_format = format;
                var.write_format = format;
            }
        }
        Ok(())
    }

    pub fn rename(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("VARIABLES");
        let mut pairs: Vec<(usize, String)> = Vec::new();
        while !cur.at_end() {
            if cur.match_punct('/') {
                continue;
            }
            if cur.match_punct('(') {
                let old = parse_var_list(self.data(), &mut cur, false)?;
                cur.match_assign();
                let mut new_names: Vec<String> = Vec::new();
                while !cur.at_end() && !cur.peek_punct(')') {
                    if let Some(w) = cur.word() {
                        if w.eq_ignore_ascii_case("TO") {
                            continue;
                        }
                        new_names.push(w.to_string());
                    } else {
                        cur.next();
                    }
                }
                cur.match_punct(')');
                for (i, idx) in old.iter().enumerate() {
                    if let Some(name) = new_names.get(i) {
                        pairs.push((*idx, name.clone()));
                    }
                }
            } else {
                let old = match cur.word() {
                    Some(w) => w.to_string(),
                    None => break,
                };
                if !cur.match_assign() {
                    continue;
                }
                let new = cur.word().unwrap_or("").to_string();
                if let Some(idx) = self.data().dict.by_name(&old) {
                    pairs.push((idx, new));
                }
            }
        }
        for (idx, name) in pairs {
            if idx < self.data().dict.vars.len() {
                self.data_mut().dict.vars[idx].name = name;
            }
        }
        Ok(())
    }

    pub fn delete_variables(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        if let Some(w) = cur.peek_word()
            && matches!(
                w.to_ascii_uppercase().as_str(),
                "VAR" | "VARS" | "VARI" | "VARIA" | "VARIAB" | "VARIABL" | "VARIABLE" | "VARIABLES"
            )
        {
            cur.next();
        }
        let vars = parse_var_list(self.data(), &mut cur, false)?;
        remove_variables(self.data_mut(), &vars);
        Ok(())
    }

    pub fn sort_cases(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("CASES");
        cur.match_id("BY");
        // PSPP's parse_sort_criteria: a direction applies to every variable
        // listed since the previous direction (`BY a b (D)` sorts both down).
        let mut keys: Vec<(usize, bool)> = Vec::new();
        while !cur.at_end() {
            cur.match_punct('/');
            let vars = parse_var_list(self.data(), &mut cur, true)
                .map_err(|e| Error::semantic(format!("SORT CASES: {e}")))?;
            if vars.is_empty() {
                return Err(Error::semantic(
                    "SORT CASES: expecting a variable name.".to_string(),
                ));
            }
            let mut ascend = true;
            if cur.match_punct('(') {
                let dir = cur.word().map(str::to_ascii_uppercase);
                ascend = match dir.as_deref() {
                    Some("A" | "UP") => true,
                    Some("D" | "DOWN") => false,
                    _ => {
                        return Err(Error::semantic(
                            "SORT CASES: expecting A or D in parentheses.".to_string(),
                        ));
                    }
                };
                if !cur.match_punct(')') {
                    return Err(Error::semantic("SORT CASES: expecting `)`.".to_string()));
                }
            }
            for idx in vars {
                if keys.iter().any(|&(k, _)| k == idx) {
                    let name = self.data().dict.vars[idx].name.clone();
                    self.emit_diag(
                        cmd.line,
                        "warning",
                        &format!("Variable {name} specified twice in sort criteria."),
                    );
                } else {
                    keys.push((idx, ascend));
                }
            }
        }
        if keys.is_empty() {
            return Ok(());
        }
        let n = self.data().n_cases();
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| {
            for &(idx, ascend) in &keys {
                let ord = compare_cases(self.data(), idx, a, b);
                if ord != std::cmp::Ordering::Equal {
                    return if ascend { ord } else { ord.reverse() };
                }
            }
            std::cmp::Ordering::Equal
        });
        reorder_cases(self.data_mut(), &order);
        if let Some(snap) = &mut self.temporary
            && snap.dataset == self.session.active
        {
            snap.orig_cases = order
                .iter()
                .filter_map(|&i| snap.orig_cases.get(i).copied())
                .collect();
        }
        Ok(())
    }

    pub fn numeric(&mut self, cmd: &Command) -> Result<()> {
        self.declare_vars(cmd, false)
    }

    pub fn string(&mut self, cmd: &Command) -> Result<()> {
        self.declare_vars(cmd, true)
    }

    fn declare_vars(&mut self, cmd: &Command, string: bool) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        while !cur.at_end() {
            cur.match_punct('/');
            // Names, optionally with TO ranges.
            let mut names: Vec<String> = Vec::new();
            loop {
                if cur.at_end() || cur.peek_punct('(') {
                    break;
                }
                let w = match cur.word() {
                    Some(w) => w.to_string(),
                    None => break,
                };
                if cur.match_id("TO") {
                    let end = cur.word().unwrap_or("");
                    let a = trailing_number(&w).unwrap_or(1);
                    let b = trailing_number(end).unwrap_or(a);
                    let prefix: String =
                        w.trim_end_matches(|c: char| c.is_ascii_digit()).to_string();
                    for i in a..=b {
                        names.push(format!("{prefix}{i}"));
                    }
                } else {
                    names.push(w);
                }
            }
            let mut format = if string { Format::a(8) } else { Format::f8_2() };
            if cur.match_punct('(') {
                if let Some(w) = cur.word() {
                    format = parse_format_word(w)?;
                    if format.width == 0 {
                        format.width = if string { 1 } else { 8 };
                    }
                }
                while !cur.at_end() && !cur.match_punct(')') {
                    cur.next();
                }
            }
            for name in names {
                let var_type = if string {
                    VarType::String(format.width.max(1) as u32)
                } else {
                    VarType::Numeric
                };
                self.ensure_variable(&name, var_type, Some(format));
            }
        }
        Ok(())
    }

    pub fn vector(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        while !cur.at_end() {
            cur.match_punct('/');
            let mut names: Vec<String> = Vec::new();
            while let Some(w) = cur.peek_word() {
                if self.vectors.contains_key(&w.to_ascii_uppercase())
                    && self
                        .vectors
                        .get(&w.to_ascii_uppercase())
                        .is_some_and(|m| m.iter().all(|v| self.data().dict.by_name(v).is_some()))
                {
                    return Err(Error::semantic(format!(
                        "VECTOR: A vector named {w} already exists."
                    )));
                }
                if names.iter().any(|n| n.eq_ignore_ascii_case(w)) {
                    return Err(Error::semantic(format!(
                        "VECTOR: Vector name {w} is given twice."
                    )));
                }
                names.push(w.to_string());
                cur.next();
                cur.match_punct(',');
            }
            if names.is_empty() {
                break;
            }
            if cur.match_assign() {
                // Long form: `VECTOR v = a TO d`.
                if names.len() > 1 {
                    return Err(Error::semantic(
                        "VECTOR: Only a single vector name may be specified when a list of variables is given."
                            .to_string(),
                    ));
                }
                let idxs = parse_var_list(self.data(), &mut cur, true)
                    .map_err(|e| Error::semantic(format!("VECTOR: {e}")))?;
                if idxs.is_empty() {
                    return Err(Error::semantic(
                        "VECTOR: expecting variable names after `=`.".to_string(),
                    ));
                }
                let members: Vec<String> = idxs
                    .iter()
                    .map(|&i| self.data().dict.vars[i].name.clone())
                    .collect();
                self.vectors.insert(names[0].to_ascii_uppercase(), members);
                continue;
            }
            // Short form: `VECTOR x(5)` creates x1 … x5.
            let mut count = 0usize;
            let mut string = false;
            let mut width = 8u32;
            if cur.match_punct('(') {
                if let Some(n) = cur.number() {
                    count = n as usize;
                } else if let Some(w) = cur.word()
                    && w.eq_ignore_ascii_case("A")
                {
                    string = true;
                    if let Some(n) = cur.number() {
                        width = n as u32;
                    }
                }
                while !cur.at_end() && !cur.match_punct(')') {
                    if count == 0
                        && let Some(n) = cur.number()
                    {
                        count = n as usize;
                        continue;
                    }
                    cur.next();
                }
            } else {
                return Err(Error::semantic(
                    "VECTOR: expecting `=` or `(` after the vector name.".to_string(),
                ));
            }
            if count == 0 {
                return Err(Error::semantic(
                    "VECTOR: Vector length is required.".to_string(),
                ));
            }
            for name in &names {
                for i in 1..=count {
                    let var_name = format!("{name}{i}");
                    if self.data().dict.by_name(&var_name).is_some() {
                        return Err(Error::semantic(format!(
                            "VECTOR: {var_name} is an existing variable name."
                        )));
                    }
                }
            }
            for name in &names {
                let mut members = Vec::with_capacity(count);
                for i in 1..=count {
                    let var_name = format!("{name}{i}");
                    if string {
                        self.ensure_variable(
                            &var_name,
                            VarType::String(width),
                            Some(Format::a(width as u8)),
                        );
                    } else {
                        self.ensure_variable(&var_name, VarType::Numeric, Some(Format::f8_2()));
                    }
                    members.push(var_name);
                }
                self.vectors.insert(name.to_ascii_uppercase(), members);
            }
        }
        Ok(())
    }

    pub fn temporary(&mut self) -> Result<()> {
        self.flush()?;
        let n = self.data().n_cases();
        let snapshot = crate::Snapshot {
            dataset: self.session.active,
            data: self.data().clone(),
            materialized: self.materialized,
            instrs: self.instrs.clone(),
            source: self.source.clone(),
            orig_cases: (0..n).collect(),
        };
        self.temporary = Some(snapshot);
        Ok(())
    }

    pub fn n_of_cases(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("OF");
        cur.match_id("CASES");
        if let Some(n) = cur.number() {
            let n = n as usize;
            let total = self.data().n_cases();
            let keep: Vec<bool> = (0..total).map(|i| i < n).collect();
            retain_cases(self.data_mut(), &keep);
            if let Some(snap) = &mut self.temporary
                && snap.dataset == self.session.active
            {
                snap.orig_cases.truncate(n);
            }
        }
        Ok(())
    }

    pub fn dataset_cmd(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        match cur.word().map(|w| w.to_ascii_uppercase()).as_deref() {
            Some("NAME") => {
                if let Some(w) = cur.word() {
                    self.session.datasets[self.session.active].0 = w.to_ascii_uppercase();
                }
                Ok(())
            }
            Some("ACTIVATE") => {
                if let Some(w) = cur.word() {
                    let name = w.to_string();
                    // Activating copies the dataset into the active slot.
                    if let Some(pos) = self
                        .session
                        .datasets
                        .iter()
                        .position(|(n, _)| n.eq_ignore_ascii_case(&name))
                    {
                        let data = self.session.datasets[pos].1.clone();
                        self.session.datasets[self.session.active].1 = data;
                        self.materialized = true;
                        self.instrs.clear();
                        self.source = Source::Loaded;
                        self.has_data_source = true;
                    }
                }
                Ok(())
            }
            Some("COPY") => {
                self.flush()?;
                if let Some(w) = cur.word() {
                    let name = w.to_ascii_uppercase();
                    let data = self.data().clone();
                    self.session.datasets.push((name, data));
                }
                Ok(())
            }
            Some("DECLARE") => Ok(()),
            Some("CLOSE") => Ok(()),
            _ => Ok(()),
        }
    }

    pub fn match_files(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        let mut files: Vec<Dataset> = Vec::new();
        let mut by_vars: Vec<String> = Vec::new();
        let mut keep_names: Vec<String> = Vec::new();
        let mut keep_all = false;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("FILES") {
                continue;
            }
            if cur.match_id("FILE") || cur.match_id("TABLE") {
                cur.match_assign();
                if cur.match_punct('*') {
                    files.push(self.data().clone());
                } else if let Some(s) = cur.string() {
                    let ds = if let Some(saved) = self.saved.get(s) {
                        saved.clone()
                    } else if let Some(saved) = self.saved.get(&norm_path(s)) {
                        saved.clone()
                    } else {
                        crate::fsio::read_sav(self.session, s)?
                    };
                    files.push(ds);
                } else if let Some(w) = cur.word() {
                    let ds = if let Some(saved) = self.saved.get(w) {
                        saved.clone()
                    } else {
                        crate::fsio::read_sav(self.session, w)?
                    };
                    files.push(ds);
                }
            } else if cur.match_id("BY") {
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.match_punct(',') {
                        continue;
                    }
                    if let Some(w) = cur.word() {
                        by_vars.push(w.to_string());
                    } else {
                        cur.next();
                    }
                }
            } else if cur.match_id("KEEP") {
                cur.match_assign();
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.match_id("ALL") {
                        keep_all = true;
                        continue;
                    }
                    if let Some(w) = cur.peek_word() {
                        let word = w.to_string();
                        cur.next();
                        if cur.match_id("TO") {
                            if let Some(end) = cur.word() {
                                keep_names.push(format!("\u{1}{word}\u{1}{end}"));
                            }
                        } else {
                            keep_names.push(word);
                        }
                        continue;
                    }
                    cur.next();
                }
            } else {
                cur.next();
            }
        }

        if files.len() > 1 {
            // Merge multiple datasets (outer join on `by_vars` if specified, else by row index).
            let mut merged_dict = Dictionary::default();
            for ds in &files {
                for v in &ds.dict.vars {
                    if let Some(existing_idx) = merged_dict.by_name(&v.name) {
                        // Widen string variables to the maximum width across input files.
                        if let (VarType::String(w1), VarType::String(w2)) =
                            (&merged_dict.vars[existing_idx].var_type, &v.var_type)
                        {
                            let w = (*w1).max(*w2);
                            merged_dict.vars[existing_idx].var_type = VarType::String(w);
                            merged_dict.vars[existing_idx].print_format =
                                Format::a(w.min(255) as u8);
                            merged_dict.vars[existing_idx].write_format =
                                Format::a(w.min(255) as u8);
                        }
                    } else {
                        merged_dict.vars.push(v.clone());
                    }
                }
            }
            let mut merged_cols: Vec<stubhead_core::Column> =
                merged_dict.vars.iter().map(column_for).collect();
            let n_out_vars = merged_dict.vars.len();

            if by_vars.is_empty() {
                let max_n = files.iter().map(|d| d.n_cases()).max().unwrap_or(0);
                merged_dict.n_cases = max_n;
                for c in 0..max_n {
                    for vi in 0..n_out_vars {
                        let vname = &merged_dict.vars[vi].name;
                        let mut val_opt: Option<Value> = None;
                        for ds in &files {
                            if let Some(src_i) = ds.dict.by_name(vname)
                                && c < ds.n_cases()
                                && let Some(v) = ds.value(src_i, c)
                            {
                                val_opt = Some(v);
                                break;
                            }
                        }
                        push_merged_val(&mut merged_cols[vi], val_opt);
                    }
                }
            } else {
                // Collect unique sorted keys across all files.
                let key_of = |ds: &Dataset, c: usize| -> Vec<String> {
                    by_vars
                        .iter()
                        .map(|kn| {
                            ds.dict
                                .by_name(kn)
                                .map(|idx| match ds.value(idx, c) {
                                    Some(Value::Str(s)) => s.trim_end().to_string(),
                                    Some(Value::Num(x)) if !x.is_nan() => format!("{x}"),
                                    _ => String::new(),
                                })
                                .unwrap_or_default()
                        })
                        .collect()
                };
                let mut all_keys: Vec<Vec<String>> = Vec::new();
                for ds in &files {
                    for c in 0..ds.n_cases() {
                        let k = key_of(ds, c);
                        if !all_keys.contains(&k) {
                            all_keys.push(k);
                        }
                    }
                }
                all_keys.sort();

                // Map each file's cases by key.
                let file_maps: Vec<HashMap<Vec<String>, Vec<usize>>> = files
                    .iter()
                    .map(|ds| {
                        let mut m: HashMap<Vec<String>, Vec<usize>> = HashMap::new();
                        for c in 0..ds.n_cases() {
                            m.entry(key_of(ds, c)).or_default().push(c);
                        }
                        m
                    })
                    .collect();

                let mut total_rows = 0usize;
                for key in &all_keys {
                    let row_count = file_maps
                        .iter()
                        .filter_map(|m| m.get(key).map(|v| v.len()))
                        .max()
                        .unwrap_or(1);
                    for r in 0..row_count {
                        for vi in 0..n_out_vars {
                            let vname = &merged_dict.vars[vi].name;
                            let mut val_opt: Option<Value> = None;
                            for (fi, ds) in files.iter().enumerate() {
                                if let Some(src_i) = ds.dict.by_name(vname)
                                    && let Some(cases) = file_maps[fi].get(key)
                                    && let Some(&src_c) = cases.get(r).or_else(|| cases.last())
                                    && let Some(v) = ds.value(src_i, src_c)
                                {
                                    val_opt = Some(v);
                                    break;
                                }
                            }
                            push_merged_val(&mut merged_cols[vi], val_opt);
                        }
                        total_rows += 1;
                    }
                }
                merged_dict.n_cases = total_rows;
            }

            let merged_ds = Dataset {
                dict: merged_dict,
                columns: merged_cols,
                deleted: Vec::new(),
            };
            let ds_name = self.session.datasets[self.session.active].0.clone();
            self.session.datasets[self.session.active] = (ds_name, merged_ds);
            self.materialized = true;
            self.source = Source::Loaded;
            self.has_data_source = true;
        }

        if !keep_names.is_empty() || keep_all {
            let mut keep: Vec<usize> = Vec::new();
            for item in &keep_names {
                if let Some(rest) = item.strip_prefix('\u{1}') {
                    let parts: Vec<&str> = rest.split('\u{1}').collect();
                    if parts.len() == 2
                        && let (Some(a), Some(b)) = (
                            self.data().dict.by_name(parts[0]),
                            self.data().dict.by_name(parts[1]),
                        )
                    {
                        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                        for idx in lo..=hi {
                            keep.push(idx);
                        }
                    }
                } else if let Some(idx) = self.data().dict.by_name(item) {
                    keep.push(idx);
                }
            }
            if keep_all {
                for idx in 0..self.data().dict.vars.len() {
                    if !keep.contains(&idx) {
                        keep.push(idx);
                    }
                }
            }
            if !keep.is_empty() {
                reorder_variables(self.data_mut(), &keep);
            }
        }
        Ok(())
    }

    pub fn new_file(&mut self) {
        let name = self.session.datasets[self.session.active].0.clone();
        self.session.datasets[self.session.active] = (name, Dataset::default());
        self.materialized = true;
        self.source = Source::None;
        self.has_data_source = false;
        self.instrs.clear();
    }

    // ------------------------------------------------------------------
    // AGGREGATE

    pub fn aggregate(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let src = self.data().clone();
        let mut cur = Cur::new(&cmd.tokens);
        let mut mode_add = false;
        let mut break_vars: Vec<String> = Vec::new();
        let mut aggs: Vec<(String, String, Vec<Token>)> = Vec::new();
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("OUTFILE") {
                cur.match_assign();
                cur.next();
                continue;
            }
            if cur.match_id("MODE") {
                cur.match_assign();
                if cur.match_id("ADDVARIABLES") {
                    mode_add = true;
                } else {
                    cur.match_id("REPLACE");
                }
                continue;
            }
            if cur.match_id("MISSING") {
                cur.match_assign();
                cur.next();
                continue;
            }
            if cur.match_id("BREAK") {
                cur.match_assign();
                while let Some(w) = cur.peek_word() {
                    if cur.peek_punct('/') {
                        break;
                    }
                    break_vars.push(w.to_string());
                    cur.next();
                }
                continue;
            }
            let target = match cur.word() {
                Some(w) => w.to_string(),
                None => {
                    cur.next();
                    continue;
                }
            };
            if !cur.match_assign() {
                continue;
            }
            let func = match cur.word() {
                Some(w) => w.to_string(),
                None => continue,
            };
            let mut args: Vec<Token> = Vec::new();
            if cur.match_punct('(') {
                let mut depth = 1;
                while let Some(tok) = cur.next() {
                    match &tok.kind {
                        TokenKind::Punct('(') => depth += 1,
                        TokenKind::Punct(')') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    args.push(tok.clone());
                }
            }
            aggs.push((target, func, args));
        }

        let n = src.n_cases();
        let break_idx: Vec<usize> = break_vars
            .iter()
            .filter_map(|name| src.dict.by_name(name))
            .collect();
        let mut groups: Vec<(Vec<String>, Vec<usize>)> = Vec::new();
        for case in 0..n {
            let key: Vec<String> = break_idx
                .iter()
                .map(|&idx| format_cell(&src, idx, case).trim_end().to_string())
                .collect();
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, cases)) => cases.push(case),
                None => groups.push((key, vec![case])),
            }
        }
        groups.sort_by(|a, b| compare_keys(&a.0, &b.0));
        if groups.is_empty() && break_idx.is_empty() {
            groups.push((Vec::new(), Vec::new()));
        }

        let mut out = if mode_add {
            src.clone()
        } else {
            let mut dict = Dictionary::default();
            let mut columns = Vec::new();
            for &idx in &break_idx {
                dict.vars.push(src.dict.vars[idx].clone());
                columns.push(src.columns[idx].clone());
            }
            Dataset {
                dict,
                columns,
                deleted: Vec::new(),
            }
        };

        // Create aggregate variables.
        let mut agg_indices: Vec<usize> = Vec::new();
        for (target, func, args) in &aggs {
            let idx = match out.dict.by_name(target) {
                Some(i) => i,
                None => {
                    let source_is_string = args
                        .iter()
                        .find_map(|t| t.word())
                        .and_then(|w| src.dict.by_name(w))
                        .map(|i| src.dict.vars[i].var_type.is_string())
                        .unwrap_or(false);
                    let string_result = source_is_string
                        && matches!(
                            func.to_ascii_uppercase().as_str(),
                            "FIRST" | "LAST" | "MIN" | "MAX" | "SMIN" | "SMAX"
                        );
                    if string_result {
                        let mut var = Variable::new(target.clone(), VarType::String(8));
                        var.print_format = Format::a(8);
                        var.write_format = var.print_format;
                        var.alignment = stubhead_core::Alignment::Left;
                        var.measure = Measure::Nominal;
                        add_variable(&mut out, var, None);
                    } else {
                        let integer = matches!(
                            func.to_ascii_uppercase().as_str(),
                            "N" | "NU" | "NMISS" | "NVALID" | "N_" | "NUMISS"
                        );
                        let mut var = Variable::new(target.clone(), VarType::Numeric);
                        var.print_format = if integer {
                            Format::new(FormatKind::F, 8, 0)
                        } else {
                            Format::f8_2()
                        };
                        var.write_format = var.print_format;
                        add_variable(&mut out, var, Some(crate::expr::Val::Sysmis));
                    }
                    let idx = out.dict.by_name(target).unwrap();
                    out.dict.n_cases = if mode_add { n } else { 0 };
                    idx
                }
            };
            agg_indices.push(idx);
        }

        if mode_add {
            out.dict.n_cases = n;
            for (gi, (_, cases)) in groups.iter().enumerate() {
                let _ = gi;
                for (ai, (target, func, args)) in aggs.iter().enumerate() {
                    let source_var = args.iter().find_map(|t| t.word());
                    let value = aggregate_value(&src, source_var, func, args, cases);
                    let idx = agg_indices[ai];
                    for &case in cases {
                        set_case_value(&mut out, idx, case, value.clone());
                    }
                    let _ = target;
                }
            }
        } else {
            for (_, cases) in &groups {
                let row = out.dict.n_cases;
                out.dict.n_cases += 1;
                for (bi, &idx) in break_idx.iter().enumerate() {
                    let value = cases
                        .first()
                        .map(|&case| value_at(&src, idx, case))
                        .unwrap_or(crate::expr::Val::Sysmis);
                    set_case_value(&mut out, bi, row, value);
                }
                for (ai, (_target, func, args)) in aggs.iter().enumerate() {
                    let source_var = args.iter().find_map(|t| t.word());
                    let value = aggregate_value(&src, source_var, func, args, cases);
                    set_case_value(&mut out, agg_indices[ai], row, value);
                }
            }
        }
        *self.data_mut() = out;
        Ok(())
    }

    // ------------------------------------------------------------------
    // FLIP

    pub fn flip(&mut self, cmd: &Command) -> Result<()> {
        if self.temporary.is_some() {
            if let Some(src_line) = self.source_lines.get(cmd.line.saturating_sub(1) as usize)
                && let Some(pos) = src_line.to_ascii_lowercase().find("flip")
            {
                self.emit_diag_span(
                    cmd.line,
                    pos + 1,
                    pos + 4,
                    "warning",
                    "FLIP: FLIP ignores TEMPORARY.  Temporary transformations will be made permanent.",
                );
            } else {
                self.emit_diag(
                    cmd.line,
                    "warning",
                    "FLIP: FLIP ignores TEMPORARY.  Temporary transformations will be made permanent.",
                );
            }
            self.temporary = None;
        }
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        let mut newnames: Option<String> = None;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("NEWNAMES") {
                cur.match_assign();
                if let Some(w) = cur.word() {
                    newnames = Some(w.to_string());
                }
            } else {
                cur.next();
            }
        }
        if newnames.is_none() && self.data().dict.by_name("CASE_LBL").is_some() {
            newnames = Some("CASE_LBL".to_string());
        }
        let data = self.data().clone();
        let n_cases = data.n_cases();
        let excluded = newnames.as_ref().and_then(|n| data.dict.by_name(n));
        // New variables: one per old case.
        let mut out_dict = Dictionary::default();
        let mut columns: Vec<stubhead_core::Column> = Vec::new();
        let mut case_lbl = Variable::new("CASE_LBL", VarType::String(8));
        case_lbl.print_format = Format::a(8);
        case_lbl.write_format = Format::a(8);
        case_lbl.measure = Measure::Nominal;
        case_lbl.alignment = stubhead_core::Alignment::Left;
        out_dict.vars.push(case_lbl);
        columns.push(column_for(&out_dict.vars[0]));
        let mut used: Vec<String> = vec!["CASE_LBL".to_string()];
        for case in 0..n_cases {
            let name = match newnames.as_ref().and_then(|n| data.dict.by_name(n)) {
                Some(idx) => {
                    let raw = format_cell(&data, idx, case).trim().to_string();
                    sanitize_flip_name(&raw, case, &mut used)
                }
                None => {
                    let base = format!("VAR{:03}", case);
                    sanitize_flip_name(&base, case, &mut used)
                }
            };
            let mut var = Variable::new(name, VarType::Numeric);
            var.print_format = Format::f8_2();
            var.write_format = var.print_format;
            out_dict.vars.push(var);
            columns.push(column_for(&out_dict.vars[out_dict.vars.len() - 1]));
        }
        out_dict.n_cases = 0;
        let mut out = Dataset {
            dict: out_dict,
            columns,
            deleted: Vec::new(),
        };
        const MAX_FLIP_VARS: usize = 100_000;
        for var_idx in 0..data.dict.vars.len() {
            if Some(var_idx) == excluded {
                continue;
            }
            if out.dict.n_cases >= MAX_FLIP_VARS {
                break;
            }
            if data.dict.vars[var_idx].var_type.is_string() {
                continue;
            }
            let row = out.dict.n_cases;
            out.dict.n_cases += 1;
            set_case_value(
                &mut out,
                0,
                row,
                Val::Str(data.dict.vars[var_idx].name.clone()),
            );
            for case in 0..n_cases {
                let value = value_at(&data, var_idx, case);
                set_case_value(&mut out, case + 1, row, value);
            }
        }
        *self.data_mut() = out;
        Ok(())
    }

    // ------------------------------------------------------------------
    // MATRIX DATA

    pub fn matrix_data(&mut self, cmd: &Command) -> Result<()> {
        crate::matrix::matrix_data(self, cmd)
    }
}

struct InputProgState {
    cases: Vec<Vec<crate::expr::Val>>,
    leave_vars: std::collections::HashSet<String>,
    streams: HashMap<String, (Vec<String>, usize)>,
    end_file: bool,
    explicit_end_case: bool,
}

impl<'a> Runtime<'a> {
    pub fn input_program(&mut self, commands: &[Command], i: &mut usize) -> Result<()> {
        // A new input program starts a fresh active file with a single
        // builder case that each END CASE writes out.
        self.new_file();
        self.data_mut().dict.n_cases = 1;
        self.prog_scratch.clear();
        let end = {
            let mut j = *i + 1;
            while j < commands.len() {
                if commands[j].name == "END"
                    && commands[j]
                        .tokens
                        .first()
                        .map(|t| t.is_word("INPUT"))
                        .unwrap_or(false)
                {
                    break;
                }
                j += 1;
            }
            j
        };
        let body = &commands[*i + 1..end];
        let explicit_end_case = body.iter().any(|c| {
            c.name == "END" && c.tokens.first().map(|t| t.is_word("CASE")).unwrap_or(false)
        });
        let has_data_list = body.iter().any(|c| c.name == "DATA");
        let mut prog = InputProgState {
            cases: Vec::new(),
            leave_vars: std::collections::HashSet::new(),
            streams: HashMap::new(),
            end_file: false,
            explicit_end_case,
        };
        let mut outer_guard = 0usize;
        while !prog.end_file {
            let mut idx = 0usize;
            self.exec_prog_block(body, &mut idx, &mut prog)?;
            if prog.end_file {
                break;
            }
            if !prog.explicit_end_case {
                self.push_case(&mut prog);
            }
            if !has_data_list {
                break;
            }
            outer_guard += 1;
            if outer_guard > 1_000_000 {
                break;
            }
        }
        let cases = prog.cases;
        // Materialise the collected cases.
        let dict = self.data().dict.clone();
        let n = cases.len();
        let mut out = Dataset {
            dict,
            columns: Vec::new(),
            deleted: Vec::new(),
        };
        let mut columns: Vec<stubhead_core::Column> =
            out.dict.vars.iter().map(column_for).collect();
        out.dict.n_cases = n;
        let _ = &mut columns;
        // Rebuild columns directly from the case rows.
        let mut cols: Vec<stubhead_core::Column> = Vec::new();
        for (vi, var) in out.dict.vars.iter().enumerate() {
            match var.var_type {
                VarType::Numeric => {
                    let values: Vec<f64> = cases
                        .iter()
                        .map(|row| match row.get(vi) {
                            Some(crate::expr::Val::Num(x)) => *x,
                            _ => f64::NAN,
                        })
                        .collect();
                    cols.push(stubhead_core::Column {
                        values: ColumnValues::Num(values),
                    });
                }
                VarType::String(_) => {
                    let values: Vec<Option<String>> = cases
                        .iter()
                        .map(|row| match row.get(vi) {
                            Some(crate::expr::Val::Str(s)) => Some(s.clone()),
                            _ => None,
                        })
                        .collect();
                    cols.push(stubhead_core::Column {
                        values: ColumnValues::Str(values),
                    });
                }
            }
        }
        out.columns = cols;
        *self.data_mut() = out;
        self.materialized = true;
        self.source = Source::Loaded;
        self.has_data_source = true;
        self.instrs.clear();
        *i = (end + 1).min(commands.len());
        Ok(())
    }

    fn push_case(&mut self, prog: &mut InputProgState) {
        let nvars = self.data().dict.vars.len();
        let mut row = Vec::with_capacity(nvars);
        for idx in 0..nvars {
            row.push(value_at(self.data(), idx, 0));
        }
        prog.cases.push(row);
        // Reset non-LEAVE variables in the builder case to system-missing.
        ensure_columns(self.data_mut());
        let leave_flags: Vec<bool> = self
            .data()
            .dict
            .vars
            .iter()
            .map(|v| prog.leave_vars.contains(&v.name.to_ascii_lowercase()))
            .collect();
        for (idx, col) in self.data_mut().columns.iter_mut().enumerate() {
            if leave_flags.get(idx).copied().unwrap_or(false) {
                continue;
            }
            match &mut col.values {
                ColumnValues::Num(v) => {
                    *v = vec![f64::NAN];
                }
                ColumnValues::Str(v) => {
                    *v = vec![None];
                }
            }
        }
    }

    fn eval_prog(&self, expr: &Expr) -> crate::expr::Val {
        let data: &Dataset = self.data();
        Eval {
            data,
            case: 0,
            scratch: &self.prog_scratch,
            lag: None,
            filter_missing: false,
        }
        .eval(expr)
    }

    fn set_prog_var(&mut self, name: &str, value: crate::expr::Val) {
        if name.starts_with('#') {
            self.prog_scratch.insert(name.to_ascii_lowercase(), value);
        } else {
            let vtype = match &value {
                crate::expr::Val::Str(s) => VarType::String(s.len().max(8) as u32),
                _ => VarType::Numeric,
            };
            let fmt = match vtype {
                VarType::Numeric => Some(Format::f8_2()),
                VarType::String(w) => Some(Format::new(FormatKind::A, w.min(255) as u8, 0)),
            };
            self.ensure_variable(name, vtype, fmt);
            if let Some(idx) = self.data().dict.by_name(name) {
                set_case_value(self.data_mut(), idx, 0, value);
            }
        }
    }

    fn exec_prog_data_list(&mut self, cmd: &Command, prog: &mut InputProgState) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("LIST");
        let mut file_ref: Option<String> = None;
        let mut end_var: Option<String> = None;
        let mut delimited = false;
        let mut skip = 0usize;
        loop {
            if cur.at_end() {
                break;
            }
            if cur.peek_punct('/') {
                cur.next();
                break;
            }
            if cur.match_id("FILE") {
                cur.match_assign();
                if let Some(s) = cur.string() {
                    file_ref = Some(s.to_string());
                } else if let Some(w) = cur.word() {
                    file_ref = Some(w.to_string());
                }
                continue;
            }
            if cur.match_id("END") {
                cur.match_assign();
                if let Some(w) = cur.word() {
                    end_var = Some(w.to_string());
                }
                continue;
            }
            if cur.match_id("ENCODING") {
                cur.match_assign();
                let _ = cur.string();
                continue;
            }
            if cur.match_id("FIXED") {
                continue;
            }
            if cur.match_id("FREE") || cur.match_id("LIST") {
                delimited = true;
                continue;
            }
            if cur.match_id("TABLE") || cur.match_id("NOTABLE") {
                continue;
            }
            if cur.match_id("SKIP") {
                cur.match_assign();
                skip = cur.number().unwrap_or(0.0) as usize;
                continue;
            }
            if cur.match_id("RECORDS") {
                cur.match_assign();
                let _ = cur.number();
                continue;
            }
            break;
        }

        // Resolve file path (handle or literal path).
        let raw_path = file_ref.ok_or_else(|| {
            Error::semantic("DATA LIST inside INPUT PROGRAM requires FILE".to_string())
        })?;
        let path = self
            .handles
            .get(&raw_path.to_ascii_uppercase())
            .map(|h| h.path.clone())
            .unwrap_or(raw_path);

        // Parse variable definitions and ensure they exist in dictionary without clearing other vars.
        let fixed_fields = if !delimited {
            let fields = self.parse_fixed_vars(&mut cur)?;
            for f in &fields {
                if self.data().dict.by_name(&f.name).is_none() {
                    let mut var =
                        Variable::new(f.name.clone(), crate::commands::var_type_public(f.format));
                    let out_fmt = output_format_from_input(f.format);
                    var.print_format = out_fmt;
                    var.write_format = out_fmt;
                    if var.var_type.is_string() {
                        var.measure = Measure::Nominal;
                        var.alignment = stubhead_core::Alignment::Left;
                    }
                    add_variable(self.data_mut(), var, None);
                }
            }
            Some(fields)
        } else {
            None
        };
        let free_fields = if delimited {
            let fields = self.parse_free_vars(&mut cur)?;
            for (name, input, output) in &fields {
                if self.data().dict.by_name(name).is_none() {
                    let mut var =
                        Variable::new(name.clone(), crate::commands::var_type_public(*input));
                    var.print_format = *output;
                    var.write_format = *output;
                    if var.var_type.is_string() {
                        var.measure = Measure::Nominal;
                        var.alignment = stubhead_core::Alignment::Left;
                    }
                    add_variable(self.data_mut(), var, None);
                }
            }
            Some(fields)
        } else {
            None
        };
        ensure_columns(self.data_mut());

        // Open file stream once and advance one record per call.
        if !prog.streams.contains_key(&path) {
            let text = crate::fsio::read_text(self.session, &path)?;
            let lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
            prog.streams.insert(path.clone(), (lines, skip));
        }
        let next_line = {
            let (lines, pos) = prog.streams.get_mut(&path).unwrap();
            if *pos < lines.len() {
                let line = lines[*pos].clone();
                *pos += 1;
                Some(line)
            } else {
                None
            }
        };

        let Some(line) = next_line else {
            if let Some(ev) = end_var {
                self.set_prog_var(&ev, crate::expr::Val::Num(1.0));
            } else {
                prog.end_file = true;
            }
            return Ok(());
        };
        if let Some(ev) = end_var {
            self.set_prog_var(&ev, crate::expr::Val::Num(0.0));
        }

        let parse_num = |raw: &str, kind: FormatKind, dec: char| -> crate::expr::Val {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return crate::expr::Val::Sysmis;
            }
            if let Some(v) = crate::format::parse_date_string(trimmed, kind) {
                return crate::expr::Val::Num(v);
            }
            let norm = if dec == ',' {
                trimmed.replace(',', ".")
            } else {
                trimmed.to_string()
            };
            match norm.parse::<f64>() {
                Ok(v) => crate::expr::Val::Num(v),
                Err(_) => crate::expr::Val::Sysmis,
            }
        };

        if let Some(fields) = fixed_fields {
            let chars: Vec<char> = line.chars().collect();
            for f in &fields {
                let Some(var_idx) = self.data().dict.by_name(&f.name) else {
                    continue;
                };
                let start = f.column.saturating_sub(1);
                let end = (start + f.width).min(chars.len());
                let text: String = if start < chars.len() {
                    chars[start..end].iter().collect()
                } else {
                    String::new()
                };
                let val = if f.format.is_string() {
                    crate::expr::Val::Str(text.trim_end().to_string())
                } else {
                    parse_num(&text, f.format.kind, self.decimal)
                };
                set_case_value(self.data_mut(), var_idx, 0, val);
            }
        } else if let Some(fields) = free_fields {
            let delim = Delimited {
                soft: " \t".to_string(),
                hard: if self.decimal == ',' {
                    String::new()
                } else {
                    ",".to_string()
                },
                quotes: "'\"".to_string(),
                skip: 0,
                span: false,
                nvars: fields.len(),
            };
            let tokens = crate::split_delimited(&line, &delim);
            for (fi, (name, input, _)) in fields.iter().enumerate() {
                let Some(var_idx) = self.data().dict.by_name(name) else {
                    continue;
                };
                let raw = tokens.get(fi).and_then(|o| o.as_deref()).unwrap_or("");
                let val = if input.is_string() {
                    crate::expr::Val::Str(raw.to_string())
                } else {
                    parse_num(raw, input.kind, self.decimal)
                };
                set_case_value(self.data_mut(), var_idx, 0, val);
            }
        }
        Ok(())
    }

    fn exec_prog_block(
        &mut self,
        commands: &[Command],
        i: &mut usize,
        prog: &mut InputProgState,
    ) -> Result<()> {
        while *i < commands.len() && !prog.end_file {
            let cmd = commands[*i].clone();
            match cmd.name.as_str() {
                "END" => {
                    if cmd
                        .tokens
                        .first()
                        .map(|t| t.is_word("INPUT"))
                        .unwrap_or(false)
                    {
                        return Ok(());
                    }
                    if cmd
                        .tokens
                        .first()
                        .map(|t| t.is_word("FILE"))
                        .unwrap_or(false)
                    {
                        prog.end_file = true;
                        return Ok(());
                    }
                    if cmd
                        .tokens
                        .first()
                        .map(|t| t.is_word("CASE"))
                        .unwrap_or(false)
                    {
                        self.push_case(prog);
                    }
                    *i += 1;
                }
                "DATA" => {
                    self.exec_prog_data_list(&cmd, prog)?;
                    *i += 1;
                }
                "NUMERIC" => {
                    let mut cur = Cur::new(&cmd.tokens);
                    while !cur.at_end() {
                        if cur.match_punct('/') || cur.match_punct(',') {
                            continue;
                        }
                        if cur.peek_punct('(') {
                            let _ = cur.skip_group();
                            continue;
                        }
                        let Some(w) = cur.word() else {
                            cur.next();
                            continue;
                        };
                        if w.starts_with('#') {
                            self.prog_scratch
                                .entry(w.to_ascii_lowercase())
                                .or_insert(crate::expr::Val::Num(0.0));
                        } else {
                            let mut names = vec![w.to_string()];
                            if cur.match_id("TO")
                                && let Some(end_w) = cur.word()
                            {
                                names = crate::commands::range_names(w, end_w);
                            }
                            let fmt = if cur.match_punct('(') {
                                let f = cur
                                    .word()
                                    .and_then(|fw| parse_format_word(fw).ok())
                                    .unwrap_or(self.default_format);
                                while !cur.at_end() && !cur.match_punct(')') {
                                    cur.next();
                                }
                                f
                            } else {
                                self.default_format
                            };
                            for name in names {
                                self.ensure_variable(&name, VarType::Numeric, Some(fmt));
                            }
                        }
                    }
                    *i += 1;
                }
                "STRING" => {
                    let mut cur = Cur::new(&cmd.tokens);
                    while !cur.at_end() {
                        if cur.match_punct('/') || cur.match_punct(',') {
                            continue;
                        }
                        let mut names: Vec<String> = Vec::new();
                        while let Some(w) = cur.word() {
                            if cur.match_id("TO")
                                && let Some(end_w) = cur.word()
                            {
                                names.extend(crate::commands::range_names(w, end_w));
                            } else {
                                names.push(w.to_string());
                            }
                            cur.match_punct(',');
                            if cur.peek_punct('(') || cur.peek_punct('/') {
                                break;
                            }
                        }
                        let fmt = if cur.match_punct('(') {
                            let f = cur
                                .word()
                                .and_then(|fw| parse_format_word(fw).ok())
                                .unwrap_or(Format::new(FormatKind::A, 8, 0));
                            while !cur.at_end() && !cur.match_punct(')') {
                                cur.next();
                            }
                            f
                        } else {
                            Format::new(FormatKind::A, 8, 0)
                        };
                        for name in names {
                            if name.starts_with('#') {
                                self.prog_scratch
                                    .entry(name.to_ascii_lowercase())
                                    .or_insert(crate::expr::Val::Str(String::new()));
                            } else {
                                self.ensure_variable(
                                    &name,
                                    VarType::String(fmt.width.max(1) as u32),
                                    Some(fmt),
                                );
                            }
                        }
                    }
                    *i += 1;
                }
                "LEAVE" => {
                    let mut cur = Cur::new(&cmd.tokens);
                    if let Ok(idxs) = parse_var_list(self.data(), &mut cur, false) {
                        for idx in idxs {
                            prog.leave_vars
                                .insert(self.data().dict.vars[idx].name.to_ascii_lowercase());
                        }
                    } else {
                        let mut cur2 = Cur::new(&cmd.tokens);
                        while let Some(w) = cur2.word() {
                            prog.leave_vars.insert(w.to_ascii_lowercase());
                            cur2.match_punct(',');
                        }
                    }
                    *i += 1;
                }
                "LOOP" => {
                    let body_end = Runtime::find_block_end(commands, *i + 1, "LOOP");
                    let body = commands[*i + 1..body_end].to_vec();
                    let end_cond: Option<Expr> = commands.get(body_end).and_then(|end_cmd| {
                        let mut c = Cur::new(&end_cmd.tokens);
                        c.match_id("LOOP");
                        if c.match_id("IF") {
                            expr::parse(c.rest()).ok()
                        } else {
                            None
                        }
                    });
                    let mut cur = Cur::new(&cmd.tokens);
                    if cur.at_end() || cur.match_id("IF") {
                        let pre_cond =
                            if cmd.tokens.first().map(|t| t.is_word("IF")).unwrap_or(false) {
                                Some(expr::parse(cur.rest())?)
                            } else {
                                None
                            };
                        let mut guard = 0usize;
                        while !prog.end_file {
                            if let Some(cond) = &pre_cond
                                && !expr::truthy(&self.eval_prog(cond))
                            {
                                break;
                            }
                            let mut j = 0usize;
                            self.exec_prog_block(&body, &mut j, prog)?;
                            if prog.end_file {
                                break;
                            }
                            if let Some(ec) = &end_cond
                                && expr::truthy(&self.eval_prog(ec))
                            {
                                break;
                            }
                            guard += 1;
                            if guard > 1_000_000 {
                                break;
                            }
                        }
                    } else {
                        let var = cur.word().unwrap_or("").to_string();
                        cur.match_assign();
                        let rest = cur.collect_until_slash();
                        let if_pos = rest.iter().position(|t| t.is_word("IF"));
                        let pre_cond = match if_pos {
                            Some(p) => Some(expr::parse(&rest[p + 1..])?),
                            None => None,
                        };
                        let range_toks = match if_pos {
                            Some(p) => &rest[..p],
                            None => &rest[..],
                        };
                        let to_pos = range_toks
                            .iter()
                            .position(|t| t.is_word("TO"))
                            .ok_or_else(|| Error::semantic("LOOP requires TO".to_string()))?;
                        let from = expr::parse(&range_toks[..to_pos])?;
                        let mut end_pos = range_toks.len();
                        let mut by_pos = None;
                        if let Some(p) = range_toks.iter().position(|t| t.is_word("BY")) {
                            end_pos = p;
                            by_pos = Some(p);
                        }
                        let to = expr::parse(&range_toks[to_pos + 1..end_pos])?;
                        let by = match by_pos {
                            Some(p) => expr::parse(&range_toks[p + 1..])?,
                            None => Expr::Num(1.0),
                        };
                        let start = self.eval_prog(&from).as_num();
                        let stop = self.eval_prog(&to).as_num();
                        let step = self.eval_prog(&by).as_num();
                        let step = if step == 0.0 || step.is_nan() {
                            1.0
                        } else {
                            step
                        };
                        let mut value = start;
                        let mut guard = 0usize;
                        while !prog.end_file
                            && ((step > 0.0 && value <= stop) || (step < 0.0 && value >= stop))
                        {
                            if let Some(cond) = &pre_cond
                                && !expr::truthy(&self.eval_prog(cond))
                            {
                                break;
                            }
                            self.set_prog_var(&var, crate::expr::Val::Num(value));
                            let mut j = 0usize;
                            self.exec_prog_block(&body, &mut j, prog)?;
                            if prog.end_file {
                                break;
                            }
                            if let Some(ec) = &end_cond
                                && expr::truthy(&self.eval_prog(ec))
                            {
                                break;
                            }
                            value += step;
                            guard += 1;
                            if guard > 1_000_000 {
                                break;
                            }
                        }
                    }
                    *i = (body_end + 1).min(commands.len());
                }
                "DO" => {
                    let sub = cmd
                        .tokens
                        .first()
                        .and_then(|t| t.word())
                        .map(|w| w.to_ascii_uppercase());
                    if sub.as_deref() == Some("IF") {
                        let mut cur = Cur::new(&cmd.tokens);
                        cur.match_id("IF");
                        let cond = expr::parse(cur.rest())?;
                        let body_end = Runtime::find_block_end(commands, *i + 1, "IF");
                        // Gather branches, tracking nested DO IF depth.
                        let mut branches: Vec<(Option<Expr>, Vec<Command>)> = Vec::new();
                        let mut mode: Option<Expr> = Some(cond);
                        let mut start = *i + 1;
                        let mut j = *i + 1;
                        let mut depth = 0usize;
                        while j < body_end {
                            let csub = commands[j]
                                .tokens
                                .first()
                                .and_then(|t| t.word())
                                .map(|w| w.to_ascii_uppercase());
                            if commands[j].name == "DO" && csub.as_deref() == Some("IF") {
                                depth += 1;
                            } else if commands[j].name == "END" && csub.as_deref() == Some("IF") {
                                depth = depth.saturating_sub(1);
                            } else if depth == 0 && commands[j].name == "ELSE" {
                                branches.push((mode.take(), commands[start..j].to_vec()));
                                let is_elseif = csub.as_deref() == Some("IF");
                                if is_elseif {
                                    let mut c = Cur::new(&commands[j].tokens);
                                    c.match_id("IF");
                                    mode = Some(expr::parse(c.rest())?);
                                } else {
                                    mode = None;
                                }
                                start = j + 1;
                            }
                            j += 1;
                        }
                        branches.push((mode.take(), commands[start..body_end].to_vec()));
                        for (c, body) in branches {
                            let take = match &c {
                                Some(cond) => expr::truthy(&self.eval_prog(cond)),
                                None => true,
                            };
                            if take {
                                let mut k = 0usize;
                                self.exec_prog_block(&body, &mut k, prog)?;
                                break;
                            }
                        }
                        *i = (body_end + 1).min(commands.len());
                    } else if sub.as_deref() == Some("REPEAT") {
                        let mut cur = Cur::new(&cmd.tokens);
                        cur.match_id("REPEAT");
                        let mut groups: Vec<(String, Vec<Token>)> = Vec::new();
                        loop {
                            if cur.at_end() {
                                break;
                            }
                            let name = match cur.word() {
                                Some(w) => w.to_string(),
                                None => break,
                            };
                            cur.match_assign();
                            let mut values = Vec::new();
                            while let Some(tok) = cur.peek() {
                                if matches!(tok.kind, TokenKind::Punct('/')) {
                                    break;
                                }
                                values.push(tok.clone());
                                cur.next();
                            }
                            cur.match_punct('/');
                            groups.push((name, values));
                        }
                        let body_end = Runtime::find_block_end(commands, *i + 1, "REPEAT");
                        let body = commands[*i + 1..body_end].to_vec();
                        let iterations = groups.iter().map(|(_, v)| v.len()).max().unwrap_or(0);
                        for it in 0..iterations {
                            let mut substituted = body.clone();
                            for (name, values) in &groups {
                                if let Some(value) = values.get(it) {
                                    for cmd in &mut substituted {
                                        for tok in &mut cmd.tokens {
                                            if let TokenKind::Word(w) = &tok.kind
                                                && w.eq_ignore_ascii_case(name)
                                            {
                                                tok.kind = value.kind.clone();
                                            }
                                        }
                                    }
                                }
                            }
                            let mut k = 0usize;
                            self.exec_prog_block(&substituted, &mut k, prog)?;
                        }
                        *i = (body_end + 1).min(commands.len());
                    } else {
                        *i += 1;
                    }
                }
                "COMPUTE" => {
                    let mut cur = Cur::new(&cmd.tokens);
                    let name = cur.word().unwrap_or("").to_string();
                    let target = if cur.match_punct('(') {
                        let mut inner = Vec::new();
                        let mut depth = 1;
                        while let Some(tok) = cur.next() {
                            match &tok.kind {
                                TokenKind::Punct('(') => depth += 1,
                                TokenKind::Punct(')') => {
                                    depth -= 1;
                                    if depth == 0 {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                            inner.push(tok.clone());
                        }
                        let index_expr = expr::parse(&inner)?;
                        let index = self.eval_prog(&index_expr).as_num();
                        format!("{name}{}", index as i64)
                    } else {
                        name
                    };
                    cur.match_assign();
                    let e = expr::parse(cur.rest())?;
                    let value = self.eval_prog(&e);
                    self.set_prog_var(&target, value);
                    *i += 1;
                }
                "IF" => {
                    let mut cur = Cur::new(&cmd.tokens);
                    let cond = if cur.match_punct('(') {
                        let mut depth = 1;
                        let mut inner = Vec::new();
                        while let Some(tok) = cur.next() {
                            match &tok.kind {
                                TokenKind::Punct('(') => depth += 1,
                                TokenKind::Punct(')') => {
                                    depth -= 1;
                                    if depth == 0 {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                            inner.push(tok.clone());
                        }
                        expr::parse(&inner)?
                    } else {
                        return Ok(());
                    };
                    if expr::truthy(&self.eval_prog(&cond))
                        && let Some(target) = cur.word()
                        && cur.match_assign()
                    {
                        let target = target.to_string();
                        let e = expr::parse(cur.rest())?;
                        let value = self.eval_prog(&e);
                        self.set_prog_var(&target, value);
                    }
                    *i += 1;
                }
                _ => {
                    let c = cmd.clone();
                    self.dispatch(&c)?;
                    *i += 1;
                }
            }
        }
        Ok(())
    }

    pub fn split_file(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("FILE");
        if cur.match_id("OFF") || cur.at_end() {
            self.data_mut().dict.split.clear();
            self.split_layered = true;
            return Ok(());
        }
        let mut layered = true;
        if cur.match_id("LAYERED") {
            layered = true;
        } else if cur.match_id("SEPARATE") {
            layered = false;
        }
        cur.match_id("BY");
        let vars = parse_var_list(self.data(), &mut cur, false)?;
        self.data_mut().dict.split = vars;
        self.split_layered = layered;
        Ok(())
    }

    pub fn dispatch_stats(&mut self, cmd: &Command) -> Result<bool> {
        let normalized_cmd = normalize_stats_cmd(cmd);
        let cmd = &normalized_cmd;
        let splits = self.data().dict.split.clone();
        if splits.is_empty() || self.data().n_cases() == 0 {
            let out_before = self.session.output.len();
            let handled = stubhead_stats::dispatch(self.session, cmd)?;
            if handled {
                self.postprocess_stats_output(cmd, out_before);
            }
            return Ok(handled);
        }
        let runs = split_runs(self.data(), &splits);
        if runs.is_empty() {
            let out_before = self.session.output.len();
            let handled = stubhead_stats::dispatch(self.session, cmd)?;
            if handled {
                self.postprocess_stats_output(cmd, out_before);
            }
            return Ok(handled);
        }
        // Detect non-adjacent duplicate split-key runs (PSPP warns up to 5 times).
        let mut seen_keys: Vec<Vec<String>> = Vec::new();
        let mut dup_msgs: Vec<String> = Vec::new();
        for (keys, _) in &runs {
            if seen_keys.contains(keys) {
                let pairs: Vec<String> = splits
                    .iter()
                    .enumerate()
                    .map(|(si, &vidx)| {
                        let var = &self.data().dict.vars[vidx];
                        let val = keys.get(si).map(String::as_str).unwrap_or("");
                        let formatted_val = match var.var_type {
                            VarType::String(w) => format!("{val:<width$}", width = w as usize),
                            VarType::Numeric => val.to_string(),
                        };
                        format!("{} = {formatted_val}", var.name)
                    })
                    .collect();
                dup_msgs.push(format!(
                    "{}: When SPLIT FILE is in effect, the input data must be sorted by the split variables (for example, using SORT CASES), but multiple runs of cases with the same split values were found separated by cases with different values.  Each run will be analyzed separately.  The duplicate split values are: {}",
                    cmd.name,
                    pairs.join(", ")
                ));
            } else {
                seen_keys.push(keys.clone());
            }
        }
        for msg in dup_msgs.iter().take(5) {
            self.emit_diag(cmd.line, "warning", msg);
        }
        let suppressed_dups = dup_msgs.len().saturating_sub(5);

        let full = self.data().clone();
        if !self.split_layered {
            for (keys, indices) in &runs {
                let mut sub = slice_dataset(&full, indices);
                sub.dict.split.clear();
                let split_table = make_split_values_table(&full, &splits, keys);
                let out_before = self.session.output.len();
                self.session.emit(OutputItem::Table(split_table));
                *self.data_mut() = sub;
                let handled = stubhead_stats::dispatch(self.session, cmd);
                match handled {
                    Ok(true) => {
                        let produced: Vec<OutputItem> =
                            self.session.output.drain((out_before + 1)..).collect();
                        for item in combine_statistics_tables(produced) {
                            self.session.emit(item);
                        }
                    }
                    Ok(false) => {
                        self.session.output.truncate(out_before);
                        *self.data_mut() = full;
                        return Ok(false);
                    }
                    Err(e) => {
                        *self.data_mut() = full;
                        return Err(e);
                    }
                }
            }
            *self.data_mut() = full;
            if suppressed_dups > 0 {
                let plural = if suppressed_dups == 1 { "" } else { "s" };
                self.emit_diag(
                    cmd.line,
                    "warning",
                    &format!(
                        "{}: Suppressed {suppressed_dups} additional warning{plural} about duplicate split values.",
                        cmd.name
                    ),
                );
            }
            return Ok(true);
        }

        let mut per_run: Vec<(Vec<String>, Vec<OutputItem>)> = Vec::with_capacity(runs.len());
        for (keys, indices) in runs {
            let mut sub = slice_dataset(&full, &indices);
            sub.dict.split.clear();
            let out_before = self.session.output.len();
            *self.data_mut() = sub;
            let handled = stubhead_stats::dispatch(self.session, cmd);
            let produced: Vec<OutputItem> = self.session.output.drain(out_before..).collect();
            match handled {
                Ok(true) => per_run.push((
                    split_key_labels(&full, &splits, &keys),
                    combine_statistics_tables(produced),
                )),
                Ok(false) => {
                    *self.data_mut() = full;
                    return Ok(false);
                }
                Err(e) => {
                    *self.data_mut() = full;
                    return Err(e);
                }
            }
        }
        *self.data_mut() = full;

        let split_names: Vec<String> = splits
            .iter()
            .map(|&idx| self.data().dict.vars[idx].name.clone())
            .collect();
        let merged = merge_layered_output(&split_names, per_run);
        for item in merged {
            self.session.emit(item);
        }
        if suppressed_dups > 0 {
            let plural = if suppressed_dups == 1 { "" } else { "s" };
            self.emit_diag(
                cmd.line,
                "warning",
                &format!(
                    "{}: Suppressed {suppressed_dups} additional warning{plural} about duplicate split values.",
                    cmd.name
                ),
            );
        }
        Ok(true)
    }

    fn postprocess_stats_output(&mut self, cmd: &Command, out_before: usize) {
        if cmd.name.eq_ignore_ascii_case("CROSSTABS") {
            // Replace empty 0-valid crosstab tables with PSPP's warning.
            let mut idx = out_before;
            while idx < self.session.output.len() {
                let is_empty_xtab = match &self.session.output[idx] {
                    OutputItem::Table(t) if t.title.contains('×') => {
                        t.rows.len() == 1
                            && matches!(t.rows[0].first(), Some(Cell::Text(s)) if s == "Total")
                            && matches!(t.rows[0].last(), Some(Cell::Num(n, _)) if *n == 0.0)
                    }
                    _ => false,
                };
                if is_empty_xtab {
                    let title = match self.session.output.remove(idx) {
                        OutputItem::Table(t) => t.title,
                        _ => unreachable!(),
                    };
                    let msg = format!(
                        "CROSSTABS: Crosstabulation {title} contained no non-missing cases."
                    );
                    let inserted = if let Some(src_line) =
                        self.source_lines.get(cmd.line.saturating_sub(1) as usize)
                        && let Some(eq) = src_line.find('=')
                    {
                        let rest = &src_line[eq + 1..];
                        let lead = rest.len() - rest.trim_start().len();
                        let col_start = eq + 1 + lead + 1;
                        let body = rest[lead..].trim_end();
                        let body = body.strip_suffix('.').unwrap_or(body).trim_end();
                        let col_end = col_start + body.len().saturating_sub(1);
                        let loc = if self.source_name.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "{}:{}.{}-{}.{}: ",
                                self.source_name, cmd.line, col_start, cmd.line, col_end
                            )
                        };
                        let width = col_end.saturating_sub(col_start) + 1;
                        let indent = " ".repeat(col_start.saturating_sub(1));
                        let underline = format!("^{}", "~".repeat(width.saturating_sub(1)));
                        let full = format!(
                            "{loc}warning: {msg}\n{:>5} | {src_line}\n      | {indent}{underline}",
                            cmd.line
                        );
                        OutputItem::Text(crate::csv_escape_diag(&full))
                    } else {
                        OutputItem::Text(crate::csv_escape_diag(&format!("warning: {msg}")))
                    };
                    self.session.output.insert(idx, inserted);
                }
                idx += 1;
            }
        } else if cmd.name.eq_ignore_ascii_case("MEANS") {
            // Merge multiple Case Processing Summary tables ONLY when a single table-list
            // contains a multi-variable Cartesian BY expansion (e.g. `one two BY three four BY five six`),
            // NOT when separate tables are separated by `/`.
            // Detect a multi-variable Cartesian BY expansion (e.g. `one two BY three four BY five six`):
            // at least one `BY` followed by >= 2 consecutive variable names before the next `BY` or `/`.
            let has_multi_var_by = {
                let mut found = false;
                let toks = &cmd.tokens;
                let mut ti = 0usize;
                while ti < toks.len() {
                    if toks[ti]
                        .word()
                        .is_some_and(|w| w.eq_ignore_ascii_case("BY"))
                    {
                        let mut count = 0usize;
                        let mut tj = ti + 1;
                        while tj < toks.len() && !matches!(toks[tj].kind, TokenKind::Punct('/')) {
                            if let Some(w) = toks[tj].word() {
                                if w.eq_ignore_ascii_case("BY")
                                    || w.eq_ignore_ascii_case("CELLS")
                                    || w.eq_ignore_ascii_case("STATISTICS")
                                    || w.eq_ignore_ascii_case("MISSING")
                                {
                                    break;
                                }
                                if self.data().dict.by_name(w).is_some() {
                                    count += 1;
                                }
                            }
                            tj += 1;
                        }
                        if count >= 2 {
                            found = true;
                            break;
                        }
                    }
                    ti += 1;
                }
                found
            };
            let first_cps = self.session.output[out_before..]
                .iter()
                .position(
                    |it| matches!(it, OutputItem::Table(t) if t.title == "Case Processing Summary"),
                )
                .map(|p| out_before + p);
            let mut merged_multi_by = false;
            if has_multi_var_by && let Some(first_idx) = first_cps {
                let mut extra_rows: Vec<Vec<Cell>> = Vec::new();
                let mut idx = first_idx + 1;
                while idx < self.session.output.len() {
                    if matches!(&self.session.output[idx], OutputItem::Table(t) if t.title == "Case Processing Summary")
                    {
                        if let OutputItem::Table(t) = self.session.output.remove(idx) {
                            extra_rows.extend(t.rows.into_iter().skip(2));
                        }
                    } else {
                        idx += 1;
                    }
                }
                if !extra_rows.is_empty()
                    && let Some(OutputItem::Table(first_t)) = self.session.output.get_mut(first_idx)
                {
                    first_t.rows.extend(extra_rows);
                    merged_multi_by = true;
                }
            }

            // Recompute high-precision (> 2 decimals) Mean and Std. Deviation in multi-BY MEANS tables
            // from the underlying dataset (since stats rounds to 2 decimals in Cell::Text or F8.2).
            if merged_multi_by {
                self.recompute_means_multi_by_precision(out_before);
            }

            // Format dependent variable columns in MEANS summary tables using variable print_format
            // (TIME, DOLLAR, DATE, etc.).
            let var_formats: Vec<(String, Format)> = self
                .data()
                .dict
                .vars
                .iter()
                .map(|v| {
                    let lbl = if !v.label.is_empty() {
                        v.label.clone()
                    } else {
                        v.name.clone()
                    };
                    (lbl, v.print_format)
                })
                .collect();
            for it in &mut self.session.output[out_before..] {
                if let OutputItem::Table(t) = it
                    && t.title != "Case Processing Summary"
                    && t.title != "ANOVA Table"
                    && t.title != "Measures of Association"
                {
                    let fmt_cols: Vec<(usize, Format)> = t
                        .column_titles
                        .iter()
                        .enumerate()
                        .filter_map(|(ci, title)| {
                            var_formats
                                .iter()
                                .find(|(n, _)| n == title)
                                .and_then(|(_, fmt)| {
                                    if !matches!(fmt.kind, FormatKind::F) {
                                        Some((ci, *fmt))
                                    } else {
                                        None
                                    }
                                })
                        })
                        .collect();
                    if !fmt_cols.is_empty() {
                        let stat_col = fmt_cols[0].0.saturating_sub(1);
                        for row in &mut t.rows {
                            let is_count_row =
                                matches!(row.get(stat_col), Some(Cell::Text(s)) if s == "N");
                            if is_count_row {
                                continue;
                            }
                            for &(ci, fmt) in &fmt_cols {
                                if let Some(cell) = row.get_mut(ci) {
                                    let val_opt = match cell {
                                        Cell::Num(x, _) => Some(*x),
                                        Cell::Text(s) => s.trim().parse::<f64>().ok(),
                                        _ => None,
                                    };
                                    if let Some(x) = val_opt
                                        && x.is_finite()
                                    {
                                        *cell = Cell::Text(format_num(fmt, x).trim().to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }

            for it in &mut self.session.output[out_before..] {
                if let OutputItem::Table(t) = it
                    && t.title == "Report"
                {
                    let sd_cols: Vec<usize> = t
                        .column_titles
                        .iter()
                        .enumerate()
                        .filter_map(|(ci, title)| (title == "Std. Deviation").then_some(ci))
                        .collect();
                    if !sd_cols.is_empty() {
                        for row in &mut t.rows {
                            for &ci in &sd_cols {
                                if let Some(cell) = row.get_mut(ci) {
                                    let is_nan = match cell {
                                        Cell::Num(x, _) => x.is_nan(),
                                        Cell::Text(s) => s.trim() == ".",
                                        _ => false,
                                    };
                                    if is_nan {
                                        *cell = Cell::Text("NaN".to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let has_report = self.session.output[out_before..].iter().any(
                |it| matches!(it, OutputItem::Table(t) if t.title != "Case Processing Summary"),
            );
            if !has_report {
                let mut empty_ctrls: Vec<String> = Vec::new();
                for it in &self.session.output[out_before..] {
                    if let OutputItem::Table(t) = it
                        && t.title == "Case Processing Summary"
                    {
                        for row in &t.rows {
                            if let (Some(Cell::Text(label)), Some(Cell::Num(inc, _))) =
                                (row.first(), row.get(1))
                                && *inc == 0.0
                                && let Some((_, ctrls)) = label.split_once(" * ")
                            {
                                empty_ctrls.push(ctrls.to_string());
                            }
                        }
                    }
                }
                for ctrls in empty_ctrls {
                    let msg = format!(
                        "warning: The table \"{ctrls}\" has no non-empty control variables.  No result for this table will be displayed."
                    );
                    self.session
                        .emit(OutputItem::Text(crate::csv_escape_diag(&msg)));
                }
            }
        } else if cmd.name.eq_ignore_ascii_case("LOGISTIC") {
            let has_noconst = cmd
                .tokens
                .iter()
                .any(|t| t.word().is_some_and(|w| w.eq_ignore_ascii_case("NOCONST")));
            if has_noconst {
                // PSPP omits Omnibus Tests of Model Coefficients and prints the IRLS termination
                // note before Model Summary.
                let mut idx = out_before;
                while idx < self.session.output.len() {
                    if matches!(&self.session.output[idx], OutputItem::Table(t) if t.title == "Omnibus Tests of Model Coefficients")
                    {
                        self.session.output.remove(idx);
                    } else {
                        idx += 1;
                    }
                }
                if let Some(pos) = self.session.output[out_before..]
                    .iter()
                    .position(|it| matches!(it, OutputItem::Table(t) if t.title == "Model Summary"))
                {
                    let iters = logistic_noconst_iters(self.data(), cmd);
                    let note = format!(
                        "note: Estimation terminated at iteration number {iters} because parameter estimates changed by less than 0.001"
                    );
                    self.session
                        .output
                        .insert(out_before + pos, OutputItem::Text(note));
                }
            }
        }

        // Apply OUTPUT MODIFY significance precision override if active.
        if let Some(sig_dec) = self.output_sig_decimals {
            let ds_snap = self.data().clone();
            for it in &mut self.session.output[out_before..] {
                if let OutputItem::Table(t) = it {
                    // For paired t-test tables, recompute exact 2-tailed p-values from the dataset
                    // so high-precision formats like F12.5 are accurate to the last digit.
                    if t.title == "Paired Samples Correlations" {
                        for row in &mut t.rows {
                            if let Some(Cell::Text(pair)) = row.get(1)
                                && let Some((a_name, b_name)) = pair.split_once(" & ")
                                && let (Some(ai), Some(bi)) =
                                    (ds_snap.dict.by_name(a_name), ds_snap.dict.by_name(b_name))
                                && let Some(p_exact) = exact_paired_corr_sig(&ds_snap, ai, bi)
                                && let Some(cell) = row.get_mut(4)
                            {
                                *cell = Cell::Text(crate::factor_matrix::fmt_f(p_exact, sig_dec));
                            }
                        }
                        continue;
                    }
                    if t.title == "Paired Samples Test" {
                        for row in &mut t.rows {
                            if let Some(Cell::Text(pair)) = row.get(1)
                                && let Some((a_name, b_name)) = pair.split_once(" - ")
                                && let (Some(ai), Some(bi)) =
                                    (ds_snap.dict.by_name(a_name), ds_snap.dict.by_name(b_name))
                                && let Some(p_exact) = exact_paired_ttest_sig(&ds_snap, ai, bi)
                                && let Some(cell) = row.get_mut(9)
                            {
                                *cell = Cell::Text(crate::factor_matrix::fmt_f(p_exact, sig_dec));
                            }
                        }
                        if t.column_titles.len() == 10 && t.column_titles[2] == "Mean" {
                            t.column_titles = vec![
                                String::new(),
                                String::new(),
                                "Paired Differences".to_string(),
                                String::new(),
                                String::new(),
                                String::new(),
                                String::new(),
                                "t".to_string(),
                                "df".to_string(),
                                "Sig. (2-tailed)".to_string(),
                            ];
                            let sub1 = vec![
                                Cell::Text(String::new()),
                                Cell::Text(String::new()),
                                Cell::Text("Mean".to_string()),
                                Cell::Text("Std. Deviation".to_string()),
                                Cell::Text("S.E. Mean".to_string()),
                                Cell::Text("95% Confidence Interval of the Difference".to_string()),
                                Cell::Text(String::new()),
                                Cell::Text(String::new()),
                                Cell::Text(String::new()),
                                Cell::Text(String::new()),
                            ];
                            let sub2 = vec![
                                Cell::Text(String::new()),
                                Cell::Text(String::new()),
                                Cell::Text(String::new()),
                                Cell::Text(String::new()),
                                Cell::Text(String::new()),
                                Cell::Text("Lower".to_string()),
                                Cell::Text("Upper".to_string()),
                                Cell::Text(String::new()),
                                Cell::Text(String::new()),
                                Cell::Text(String::new()),
                            ];
                            t.rows.insert(0, sub2);
                            t.rows.insert(0, sub1);
                        }
                        continue;
                    }
                    let sig_cols: Vec<usize> = t
                        .column_titles
                        .iter()
                        .enumerate()
                        .filter_map(|(ci, title)| {
                            (title == "Sig." || title.starts_with("Sig. ")).then_some(ci)
                        })
                        .collect();
                    for row in &mut t.rows {
                        for &ci in &sig_cols {
                            if let Some(cell) = row.get_mut(ci)
                                && let Cell::Num(x, _) = cell
                                && x.is_finite()
                            {
                                *cell = Cell::Text(crate::factor_matrix::fmt_f(*x, sig_dec));
                            }
                        }
                    }
                }
            }
        }
    }

    fn recompute_means_multi_by_precision(&mut self, out_before: usize) {
        let ds = self.data().clone();
        for it in &mut self.session.output[out_before..] {
            let OutputItem::Table(t) = it else {
                continue;
            };
            if t.title == "Case Processing Summary"
                || t.title == "ANOVA Table"
                || t.title == "Measures of Association"
            {
                continue;
            }
            // Expect columns: [factor1, factor2, "", dep1, dep2, ...]
            let Some(stat_col) = t.column_titles.iter().position(|c| c.is_empty()) else {
                continue;
            };
            if stat_col < 2 || stat_col + 1 >= t.column_titles.len() {
                continue;
            }
            let factor_cols: Vec<usize> = (0..stat_col)
                .filter_map(|c| ds.dict.by_name(&t.column_titles[c]))
                .collect();
            if factor_cols.len() != stat_col {
                continue;
            }
            let dep_cols: Vec<(usize, usize, usize)> = ((stat_col + 1)..t.column_titles.len())
                .filter_map(|col_idx| {
                    let vi = ds.dict.by_name(&t.column_titles[col_idx])?;
                    let dec = ds.dict.vars[vi].print_format.decimals as usize;
                    (dec > 2).then_some((col_idx, vi, dec))
                })
                .collect();
            if dep_cols.is_empty() {
                continue;
            }

            let mut cur_keys: Vec<String> = vec![String::new(); stat_col];
            for row in &mut t.rows {
                for fc in 0..stat_col {
                    if let Some(Cell::Text(s)) = row.get(fc)
                        && !s.is_empty()
                    {
                        cur_keys[fc] = s.clone();
                    }
                }
                let is_mean = matches!(row.get(stat_col), Some(Cell::Text(s)) if s == "Mean");
                let is_sd =
                    matches!(row.get(stat_col), Some(Cell::Text(s)) if s == "Std. Deviation");
                if !is_mean && !is_sd {
                    continue;
                }
                for &(col_idx, vi, dec) in &dep_cols {
                    let mut vals = Vec::new();
                    for case in 0..ds.n_cases() {
                        let mut matches = true;
                        for (fc_pos, &fi) in factor_cols.iter().enumerate() {
                            if cur_keys[fc_pos] == "Total" {
                                continue;
                            }
                            let fvar = &ds.dict.vars[fi];
                            let fstr = match ds.value(fi, case) {
                                Some(Value::Num(x)) if x.is_finite() => {
                                    format_num(fvar.print_format, x).trim().to_string()
                                }
                                Some(Value::Str(s)) => s.trim_end().to_string(),
                                _ => {
                                    matches = false;
                                    break;
                                }
                            };
                            if fstr != cur_keys[fc_pos] {
                                matches = false;
                                break;
                            }
                        }
                        if matches
                            && let Some(Value::Num(x)) = ds.value(vi, case)
                            && x.is_finite()
                            && !ds.dict.vars[vi].missing.is_missing_num(x)
                        {
                            vals.push(x);
                        }
                    }
                    let n = vals.len() as f64;
                    if n == 0.0 {
                        continue;
                    }
                    let mean = vals.iter().sum::<f64>() / n;
                    let stat_val = if is_mean {
                        mean
                    } else if vals.len() > 1 {
                        let ss: f64 = vals.iter().map(|&x| (x - mean) * (x - mean)).sum();
                        (ss / (n - 1.0)).max(0.0).sqrt()
                    } else {
                        f64::NAN
                    };
                    if stat_val.is_finite()
                        && let Some(cell) = row.get_mut(col_idx)
                    {
                        *cell = Cell::Text(crate::factor_matrix::fmt_f(stat_val, dec));
                    }
                }
            }
        }
    }

    pub fn output_modify(&mut self, cmd: &Command) -> Result<()> {
        let toks = &cmd.tokens;
        if !toks
            .first()
            .is_some_and(|t| t.word().is_some_and(|w| w.eq_ignore_ascii_case("MODIFY")))
        {
            return Ok(());
        }
        let has_sig = toks.iter().any(|t| {
            t.word()
                .is_some_and(|w| w.eq_ignore_ascii_case("SIGNIFICANCE"))
        });
        if !has_sig {
            return Ok(());
        }
        for i in 0..toks.len() {
            if toks[i]
                .word()
                .is_some_and(|w| w.eq_ignore_ascii_case("FORMAT"))
            {
                let mut j = i + 1;
                if toks
                    .get(j)
                    .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
                {
                    j += 1;
                }
                if let Some(w) = toks.get(j).and_then(|t| t.word()) {
                    // Format can be `F12.5` (one Word token) or `F` followed by `.3` (Number(0.3))!
                    if let Some((_, dec_s)) = w.split_once('.') {
                        if let Ok(d) = dec_s.parse::<usize>() {
                            self.output_sig_decimals = Some(d);
                        }
                    } else if let Some(Token {
                        kind: TokenKind::Number(n),
                        ..
                    }) = toks.get(j + 1)
                    {
                        // e.g. `F.3` tokenized as Word("F") + Number(0.3) -> 3 decimals!
                        let s = format!("{n}");
                        if let Some((_, dec_s)) = s.split_once('.')
                            && let Ok(d) = dec_s.parse::<usize>()
                        {
                            self.output_sig_decimals = Some(d);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn frequencies_cmd(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        // Check for invalid (missing / <= 0 / user-missing) weights.
        let has_invalid_weight = self.data().dict.weight.is_some_and(|wi| {
            let wvar = &self.data().dict.vars[wi];
            (0..self.data().n_cases()).any(|c| match self.data().value(wi, c) {
                Some(Value::Num(v)) => !v.is_finite() || v <= 0.0 || wvar.missing.is_missing_num(v),
                _ => true,
            })
        });
        if has_invalid_weight {
            let warn_line = crate::examine_ext::command_end_line(self, cmd);
            self.emit_diag(
                warn_line,
                "warning",
                "FREQUENCIES: At least one case in the data file had a weight value that was user-missing, system-missing, zero, or negative.  These case(s) were ignored.",
            );
            // Emit PSPP-conformant Statistics + frequency table preserving 0-weight observed categories.
            if self.frequencies_with_invalid_weights(cmd)? {
                return Ok(());
            }
        }
        let out_before = self.session.output.len();
        self.dispatch_stats(cmd)?;
        // Fix empty (0 valid cases) FREQUENCIES tables to match PSPP.
        for it in &mut self.session.output[out_before..] {
            if let OutputItem::Table(t) = it
                && t.title == "Statistics"
                && t.rows.len() >= 2
                && matches!(t.rows[0].get(1), Some(Cell::Text(s)) if s == "Valid")
            {
                let zero_cols: Vec<usize> = (2..t.rows[0].len())
                    .filter(|&col| match t.rows[0].get(col) {
                        Some(Cell::Num(v, _)) => *v == 0.0,
                        Some(Cell::Text(s)) => s.trim() == "0" || s.trim() == ".00",
                        _ => false,
                    })
                    .collect();
                for col in zero_cols {
                    for row in &mut t.rows {
                        if matches!(row.first(), Some(Cell::Text(s)) if s == "Sum")
                            && let Some(cell) = row.get_mut(col)
                        {
                            *cell = Cell::Text(".".to_string());
                        }
                    }
                }
            }
        }
        let var_decs: Vec<(String, usize)> = self
            .data()
            .dict
            .vars
            .iter()
            .map(|v| (v.name.clone(), v.print_format.decimals as usize))
            .collect();
        for it in &mut self.session.output[out_before..] {
            if let OutputItem::Table(t) = it
                && t.title != "Statistics"
                && t.rows
                    .iter()
                    .all(|r| !matches!(r.first(), Some(Cell::Text(s)) if s == "Valid"))
            {
                let vdec = var_decs
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(&t.title))
                    .map(|(_, d)| *d)
                    .unwrap_or(2);
                let dot_pad = format!(".{}", " ".repeat(vdec));
                if t.column_titles.len() >= 4 {
                    t.column_titles.truncate(4);
                }
                for row in &mut t.rows {
                    if matches!(row.first(), Some(Cell::Text(s)) if s == "Missing")
                        && matches!(row.get(1), Some(Cell::Text(s)) if s == "System")
                    {
                        row[1] = Cell::Text(dot_pad.clone());
                    }
                    if matches!(row.first(), Some(Cell::Text(s)) if s == "Total")
                        && let Some(cell) = row.get_mut(3)
                    {
                        *cell = Cell::Text(".0%".to_string());
                    }
                    if row.len() > 4 {
                        row.truncate(4);
                    }
                }
            }
        }
        Ok(())
    }

    fn frequencies_with_invalid_weights(&mut self, cmd: &Command) -> Result<bool> {
        let Some(wi) = self.data().dict.weight else {
            return Ok(false);
        };
        let mut cur = Cur::new(&cmd.tokens);
        let mut vars: Vec<usize> = Vec::new();
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("VARIABLES") || cur.match_id("VAR") {
                cur.match_assign();
                vars.extend(parse_var_list(self.data(), &mut cur, false)?);
            } else if cur.peek_word().is_some() && vars.is_empty() {
                vars.extend(parse_var_list(self.data(), &mut cur, false)?);
            } else {
                cur.next();
            }
        }
        if vars.is_empty() {
            return Ok(false);
        }
        let ds = self.data();
        let wvar = &ds.dict.vars[wi];
        let wfmt = wvar.print_format;

        // Build default Statistics table + Frequency tables (preserving 0-weight observed categories).
        let mut stat_cols = vec![String::new(), String::new()];
        for &vi in &vars {
            stat_cols.push(ds.dict.vars[vi].name.clone());
        }
        let mut stat_table = Table::new("Statistics", stat_cols);
        let mut row_valid = vec![Cell::Text("N".to_string()), Cell::Text("Valid".to_string())];
        let mut row_miss = vec![Cell::Text(String::new()), Cell::Text("Missing".to_string())];
        let mut row_mean = vec![Cell::Text("Mean".to_string()), Cell::Text(String::new())];
        let mut row_sd = vec![Cell::Text("Std Dev".to_string()), Cell::Text(String::new())];
        let mut row_min = vec![Cell::Text("Minimum".to_string()), Cell::Text(String::new())];
        let mut row_max = vec![Cell::Text("Maximum".to_string()), Cell::Text(String::new())];

        let mut freq_tables: Vec<Table> = Vec::new();
        for &vi in &vars {
            let var = &ds.dict.vars[vi];
            let vfmt = var.print_format;
            // Track all observed non-missing numeric values (even if weight was invalid -> weight 0.0).
            let mut counts: std::collections::BTreeMap<u64, (f64, f64)> =
                std::collections::BTreeMap::new();
            let mut valid_n = 0.0;
            let mut miss_n = 0.0;
            let mut sum_wx = 0.0;
            let mut weighted_pairs: Vec<(f64, f64)> = Vec::new();

            for case in 0..ds.n_cases() {
                let w = match ds.value(wi, case) {
                    Some(Value::Num(wv))
                        if wv.is_finite() && wv > 0.0 && !wvar.missing.is_missing_num(wv) =>
                    {
                        wv
                    }
                    _ => 0.0,
                };
                match ds.value(vi, case) {
                    Some(Value::Num(x)) if x.is_finite() && !var.missing.is_missing_num(x) => {
                        let key = if x == 0.0 {
                            0.0f64.to_bits()
                        } else {
                            x.to_bits()
                        };
                        let entry = counts.entry(key).or_insert((x, 0.0));
                        entry.1 += w;
                        if w > 0.0 {
                            valid_n += w;
                            sum_wx += w * x;
                            weighted_pairs.push((x, w));
                        }
                    }
                    _ => {
                        miss_n += w;
                    }
                }
            }
            let mut cats: Vec<(f64, f64)> = counts.into_values().collect();
            cats.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

            let mean = if valid_n > 0.0 {
                Some(sum_wx / valid_n)
            } else {
                None
            };
            let sd = if let Some(mu) = mean
                && valid_n > 1.0
            {
                let ss: f64 = weighted_pairs
                    .iter()
                    .map(|(x, w)| w * (x - mu) * (x - mu))
                    .sum();
                Some((ss / (valid_n - 1.0)).max(0.0).sqrt())
            } else {
                None
            };
            let min = cats.first().map(|(x, _)| *x);
            let max = cats.last().map(|(x, _)| *x);

            row_valid.push(Cell::Text(format_num(wfmt, valid_n).trim().to_string()));
            row_miss.push(Cell::Text(format_num(wfmt, miss_n).trim().to_string()));
            row_mean.push(Cell::Text(
                mean.map(|v| crate::factor_matrix::fmt_f(v, 2))
                    .unwrap_or_else(|| ".".to_string()),
            ));
            row_sd.push(Cell::Text(
                sd.map(|v| crate::factor_matrix::fmt_f(v, 2))
                    .unwrap_or_else(|| ".".to_string()),
            ));
            row_min.push(Cell::Text(
                min.map(|v| format_num(vfmt, v).trim().to_string())
                    .unwrap_or_else(|| ".".to_string()),
            ));
            row_max.push(Cell::Text(
                max.map(|v| format_num(vfmt, v).trim().to_string())
                    .unwrap_or_else(|| ".".to_string()),
            ));

            let mut ft = Table::new(
                var.name.clone(),
                vec![
                    String::new(),
                    String::new(),
                    "Frequency".to_string(),
                    "Percent".to_string(),
                    "Valid Percent".to_string(),
                    "Cumulative Percent".to_string(),
                ],
            );
            let total_n = valid_n + miss_n;
            let mut cum = 0.0;
            for (ci, (val, cnt)) in cats.iter().enumerate() {
                let pct = if total_n > 0.0 {
                    100.0 * cnt / total_n
                } else {
                    0.0
                };
                let vpct = if valid_n > 0.0 {
                    100.0 * cnt / valid_n
                } else {
                    0.0
                };
                cum += vpct;
                ft.rows.push(vec![
                    Cell::Text(if ci == 0 {
                        "Valid".to_string()
                    } else {
                        String::new()
                    }),
                    Cell::Text(format_num(vfmt, *val).trim().to_string()),
                    Cell::Text(format_num(wfmt, *cnt).trim().to_string()),
                    Cell::Text(format!("{}%", crate::factor_matrix::fmt_f(pct, 1))),
                    Cell::Text(format!("{}%", crate::factor_matrix::fmt_f(vpct, 1))),
                    Cell::Text(format!("{}%", crate::factor_matrix::fmt_f(cum, 1))),
                ]);
            }
            ft.rows.push(vec![
                Cell::Text("Total".to_string()),
                Cell::Text(String::new()),
                Cell::Text(format_num(wfmt, total_n).trim().to_string()),
                Cell::Text("100.0%".to_string()),
                Cell::Text(String::new()),
                Cell::Text(String::new()),
            ]);
            freq_tables.push(ft);
        }

        stat_table.rows.push(row_valid);
        stat_table.rows.push(row_miss);
        stat_table.rows.push(row_mean);
        stat_table.rows.push(row_sd);
        stat_table.rows.push(row_min);
        stat_table.rows.push(row_max);

        self.session.emit(OutputItem::Table(stat_table));
        for ft in freq_tables {
            self.session.emit(OutputItem::Table(ft));
        }
        Ok(true)
    }

    pub fn crosstabs_cmd(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        if crate::crosstabs_ext::try_run_3way(self, cmd)? {
            return Ok(());
        }
        // Detect integer-mode CROSSTABS: `VARIABLES var1 (lo, hi) var2 (lo, hi) /TABLES ...`.
        if self.try_crosstabs_integer_mode(cmd)? {
            return Ok(());
        }
        self.dispatch_stats(cmd)?;
        Ok(())
    }

    fn try_crosstabs_integer_mode(&mut self, cmd: &Command) -> Result<bool> {
        let has_vars_sub = cmd.tokens.iter().any(|t| {
            t.word()
                .is_some_and(|w| w.eq_ignore_ascii_case("VARIABLES"))
        });
        let has_lparen = cmd
            .tokens
            .iter()
            .any(|t| matches!(t.kind, TokenKind::Punct('(')));
        if !has_vars_sub || !has_lparen {
            return Ok(false);
        }

        let mut cur = Cur::new(&cmd.tokens);
        let mut ranges: HashMap<usize, (i64, i64)> = HashMap::new();
        let mut table_pair: Option<(usize, usize)> = None;

        while !cur.at_end() {
            cur.match_punct('/');
            let Some(w) = cur.word() else {
                cur.next();
                continue;
            };
            match w.to_ascii_uppercase().as_str() {
                "VARIABLES" | "VAR" => {
                    cur.match_assign();
                    while !cur.at_end() && !cur.peek_punct('/') {
                        let mut vgroup: Vec<usize> = Vec::new();
                        while !cur.at_end() && !cur.peek_punct('/') && !cur.peek_punct('(') {
                            if let Some(vn) = cur.word()
                                && let Some(vi) = self.data().dict.by_name(vn)
                            {
                                vgroup.push(vi);
                            } else {
                                break;
                            }
                        }
                        if cur.match_punct('(') {
                            let lo = cur.number().unwrap_or(0.0).round() as i64;
                            cur.match_punct(',');
                            let hi = cur.number().unwrap_or(lo as f64).round() as i64;
                            cur.match_punct(')');
                            for vi in vgroup {
                                ranges.insert(vi, (lo, hi));
                            }
                        } else if vgroup.is_empty() {
                            cur.next();
                        }
                    }
                }
                "TABLES" => {
                    cur.match_assign();
                    if let Some(rname) = cur.word()
                        && let Some(ri) = self.data().dict.by_name(rname)
                        && cur.match_id("BY")
                        && let Some(cname) = cur.word()
                        && let Some(ci) = self.data().dict.by_name(cname)
                    {
                        table_pair = Some((ri, ci));
                    }
                }
                _ => {
                    while !cur.at_end() && !cur.peek_punct('/') {
                        cur.next();
                    }
                }
            }
        }

        let (Some((ri, ci)), true) = (table_pair, !ranges.is_empty()) else {
            return Ok(false);
        };
        let (Some(&(r_lo, r_hi)), Some(&(c_lo, c_hi))) = (ranges.get(&ri), ranges.get(&ci)) else {
            return Ok(false);
        };
        if r_hi < r_lo || c_hi < c_lo || (r_hi - r_lo) > 500 || (c_hi - c_lo) > 500 {
            return Ok(false);
        }

        let ds = self.data();
        let rvar = &ds.dict.vars[ri];
        let cvar = &ds.dict.vars[ci];
        let r_len = (r_hi - r_lo + 1) as usize;
        let c_len = (c_hi - c_lo + 1) as usize;
        let mut grid = vec![vec![0.0f64; c_len]; r_len];
        let mut valid = 0.0f64;
        let mut missing = 0.0f64;

        for case in 0..ds.n_cases() {
            let rv = match ds.value(ri, case) {
                Some(Value::Num(v)) if v.is_finite() && !rvar.missing.is_missing_num(v) => {
                    let iv = v.trunc() as i64;
                    if iv >= r_lo && iv <= r_hi {
                        Some((iv - r_lo) as usize)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let cv = match ds.value(ci, case) {
                Some(Value::Num(v)) if v.is_finite() && !cvar.missing.is_missing_num(v) => {
                    let iv = v.trunc() as i64;
                    if iv >= c_lo && iv <= c_hi {
                        Some((iv - c_lo) as usize)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let (Some(r), Some(c)) = (rv, cv) {
                grid[r][c] += 1.0;
                valid += 1.0;
            } else {
                missing += 1.0;
            }
        }

        let total = valid + missing;
        let vpct = if total > 0.0 {
            100.0 * valid / total
        } else {
            0.0
        };
        let mpct = if total > 0.0 {
            100.0 * missing / total
        } else {
            0.0
        };
        let title = format!("{} × {}", rvar.name, cvar.name);

        let mut summary = Table::new(
            "Summary",
            vec![
                String::new(),
                "Cases".to_string(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ],
        );
        summary.rows.push(vec![
            Cell::Text(String::new()),
            Cell::Text("Valid".to_string()),
            Cell::Text(String::new()),
            Cell::Text("Missing".to_string()),
            Cell::Text(String::new()),
            Cell::Text("Total".to_string()),
            Cell::Text(String::new()),
        ]);
        summary.rows.push(vec![
            Cell::Text(String::new()),
            Cell::Text("N".to_string()),
            Cell::Text("Percent".to_string()),
            Cell::Text("N".to_string()),
            Cell::Text("Percent".to_string()),
            Cell::Text("N".to_string()),
            Cell::Text("Percent".to_string()),
        ]);
        summary.rows.push(vec![
            Cell::Text(title.clone()),
            Cell::Text(format!("{}", valid.round() as i64)),
            Cell::Text(format!("{}%", crate::factor_matrix::fmt_f(vpct, 1))),
            Cell::Text(format!("{}", missing.round() as i64)),
            Cell::Text(format!("{}%", crate::factor_matrix::fmt_f(mpct, 1))),
            Cell::Text(format!("{}", total.round() as i64)),
            Cell::Text("100.0%".to_string()),
        ]);

        let mut cols = vec![
            String::new(),
            String::new(),
            String::new(),
            cvar.name.clone(),
        ];
        for _ in 1..c_len {
            cols.push(String::new());
        }
        cols.push("Total".to_string());

        let mut xt = Table::new(title, cols);
        let mut sub_hdr = vec![
            Cell::Text(String::new()),
            Cell::Text(String::new()),
            Cell::Text(String::new()),
        ];
        for cv in c_lo..=c_hi {
            sub_hdr.push(Cell::Text(
                format_num(cvar.print_format, cv as f64).trim().to_string(),
            ));
        }
        sub_hdr.push(Cell::Text(String::new()));
        xt.rows.push(sub_hdr);

        for (r_idx, rv) in (r_lo..=r_hi).enumerate() {
            let mut row = vec![
                Cell::Text(if r_idx == 0 {
                    rvar.name.clone()
                } else {
                    String::new()
                }),
                Cell::Text(format_num(rvar.print_format, rv as f64).trim().to_string()),
                Cell::Text("Count".to_string()),
            ];
            let rsum: f64 = grid[r_idx].iter().sum();
            for &cnt in &grid[r_idx] {
                row.push(Cell::Text(if valid == 0.0 {
                    String::new()
                } else {
                    format!("{}", cnt.round() as i64)
                }));
            }
            row.push(Cell::Text(if valid == 0.0 {
                String::new()
            } else {
                format!("{}", rsum.round() as i64)
            }));
            xt.rows.push(row);
        }

        let mut tot_row = vec![
            Cell::Text("Total".to_string()),
            Cell::Text(String::new()),
            Cell::Text("Count".to_string()),
        ];
        for c_idx in 0..c_len {
            let csum: f64 = (0..r_len).map(|r| grid[r][c_idx]).sum();
            tot_row.push(Cell::Text(if valid == 0.0 {
                String::new()
            } else {
                format!("{}", csum.round() as i64)
            }));
        }
        tot_row.push(Cell::Text(if valid == 0.0 {
            String::new()
        } else {
            format!("{}", valid.round() as i64)
        }));
        xt.rows.push(tot_row);

        self.session.emit(OutputItem::Table(summary));
        self.session.emit(OutputItem::Table(xt));
        Ok(true)
    }

    pub fn descriptives_cmd(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let has_save = cmd
            .tokens
            .iter()
            .any(|t| t.word().is_some_and(|w| w.eq_ignore_ascii_case("SAVE")));
        let has_paren_target = cmd.tokens.windows(3).any(|w| {
            matches!(w[0].kind, TokenKind::Punct('('))
                && w[1].word().is_some()
                && matches!(w[2].kind, TokenKind::Punct(')'))
        });
        if !has_save && !has_paren_target {
            if self.try_descriptives_ext(cmd)? {
                return Ok(());
            }
            self.dispatch_stats(cmd)?;
            return Ok(());
        }

        let mut vars_spec: Vec<(usize, Option<String>)> = Vec::new();
        let mut listwise = false;
        let mut include_missing = self.session.settings.include_user_missing;
        let mut cleaned_tokens: Vec<Token> = Vec::new();

        let mut i = 0usize;
        let toks = &cmd.tokens;
        let mut in_vars_section = true;
        let mut in_missing_section = false;
        let mut in_save_section = false;
        while i < toks.len() {
            if matches!(toks[i].kind, TokenKind::Punct('/')) {
                in_vars_section = false;
                in_missing_section = false;
                in_save_section = false;
                if let Some(next_w) = toks.get(i + 1).and_then(|t| t.word()) {
                    let up = next_w.to_ascii_uppercase();
                    if up == "VARIABLES" || up == "VAR" {
                        in_vars_section = true;
                        cleaned_tokens.push(toks[i].clone());
                        i += 1;
                        cleaned_tokens.push(toks[i].clone());
                        i += 1;
                        if toks
                            .get(i)
                            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
                        {
                            cleaned_tokens.push(toks[i].clone());
                            i += 1;
                        }
                        continue;
                    } else if up == "MISSING" || up == "MIS" {
                        in_missing_section = true;
                    } else if up == "SAVE" {
                        in_save_section = true;
                        i += 2;
                        continue;
                    }
                }
                cleaned_tokens.push(toks[i].clone());
                i += 1;
                continue;
            }
            if in_save_section {
                i += 1;
                continue;
            }
            if in_missing_section {
                if let Some(w) = toks[i].word() {
                    let up = w.to_ascii_uppercase();
                    if up == "LISTWISE" {
                        listwise = true;
                    } else if up == "INCLUDE" {
                        include_missing = true;
                    }
                }
                cleaned_tokens.push(toks[i].clone());
                i += 1;
                continue;
            }
            if in_vars_section && let Some(w) = toks[i].word() {
                if w.eq_ignore_ascii_case("ALL") {
                    for (idx, v) in self.data().dict.vars.iter().enumerate() {
                        if v.is_numeric() && !vars_spec.iter().any(|(x, _)| *x == idx) {
                            vars_spec.push((idx, None));
                        }
                    }
                    cleaned_tokens.push(toks[i].clone());
                    i += 1;
                    continue;
                }
                if let Some(start_idx) = self.data().dict.by_name(w) {
                    cleaned_tokens.push(toks[i].clone());
                    if toks.get(i + 1).is_some_and(|t| t.is_word("TO"))
                        && let Some(end_w) = toks.get(i + 2).and_then(|t| t.word())
                        && let Some(end_idx) = self.data().dict.by_name(end_w)
                    {
                        cleaned_tokens.push(toks[i + 1].clone());
                        cleaned_tokens.push(toks[i + 2].clone());
                        let (lo, hi) = if start_idx <= end_idx {
                            (start_idx, end_idx)
                        } else {
                            (end_idx, start_idx)
                        };
                        for idx in lo..=hi {
                            if !vars_spec.iter().any(|(x, _)| *x == idx) {
                                vars_spec.push((idx, None));
                            }
                        }
                        i += 3;
                        continue;
                    }
                    let mut explicit_target = None;
                    if toks
                        .get(i + 1)
                        .is_some_and(|t| matches!(t.kind, TokenKind::Punct('(')))
                        && let Some(tname) = toks.get(i + 2).and_then(|t| t.word())
                        && toks
                            .get(i + 3)
                            .is_some_and(|t| matches!(t.kind, TokenKind::Punct(')')))
                    {
                        explicit_target = Some(tname.to_string());
                        i += 4;
                    } else {
                        i += 1;
                    }
                    if !vars_spec.iter().any(|(x, _)| *x == start_idx) {
                        vars_spec.push((start_idx, explicit_target));
                    }
                    continue;
                }
            }
            cleaned_tokens.push(toks[i].clone());
            i += 1;
        }

        let mut used_names: Vec<String> = {
            let dict = match &self.temporary {
                Some(snap) if snap.dataset == self.session.active => &snap.data.dict,
                _ => &self.data().dict,
            };
            dict.vars
                .iter()
                .map(|v| v.name.to_ascii_lowercase())
                .collect()
        };
        let mut mappings: Vec<(usize, String, String)> = Vec::new();
        for &(var_idx, ref explicit) in &vars_spec {
            if !has_save && explicit.is_none() {
                continue;
            }
            let src_name = self.data().dict.vars[var_idx].name.clone();
            let target = if let Some(t) = explicit {
                t.clone()
            } else {
                choose_zscore_name(&src_name, &mut used_names)
            };
            if !used_names.contains(&target.to_ascii_lowercase()) {
                used_names.push(target.to_ascii_lowercase());
            }
            mappings.push((var_idx, src_name, target));
        }

        if !mappings.is_empty() {
            let mut map_table = Table::new(
                "Mapping of Variables to Z-scores",
                vec!["Source".into(), "Target".into()],
            );
            for (_, src, dst) in &mappings {
                map_table.push_row(vec![Cell::Text(src.clone()), Cell::Text(dst.clone())]);
            }
            self.session.emit(OutputItem::Table(map_table));
        }

        let n_cases = self.data().n_cases();
        let all_var_indices: Vec<usize> = vars_spec.iter().map(|(idx, _)| *idx).collect();
        let case_valid = |data: &Dataset, case: usize, idx: usize| -> Option<f64> {
            let v = dataset_num(data, idx, case)?;
            if v.is_nan() {
                return None;
            }
            if !include_missing && data.dict.vars[idx].missing.is_missing_num(v) {
                return None;
            }
            Some(v)
        };
        let listwise_ok: Vec<bool> = if listwise {
            (0..n_cases)
                .map(|c| {
                    all_var_indices
                        .iter()
                        .all(|&idx| case_valid(self.data(), c, idx).is_some())
                })
                .collect()
        } else {
            vec![true; n_cases]
        };

        let mut computed_cols: Vec<(String, Vec<f64>)> = Vec::new();
        {
            let data = self.data();
            let weight_idx = data.dict.weight;
            for &(var_idx, _, ref target) in &mappings {
                let mut sum_w = 0.0f64;
                let mut sum_wx = 0.0f64;
                let mut sum_wx2 = 0.0f64;
                for c in 0..n_cases {
                    if !listwise_ok[c] {
                        continue;
                    }
                    let Some(x) = case_valid(data, c, var_idx) else {
                        continue;
                    };
                    let w = match weight_idx {
                        Some(wi) => match dataset_num(data, wi, c) {
                            Some(wv) if wv > 0.0 && wv.is_finite() => wv,
                            _ => continue,
                        },
                        None => 1.0,
                    };
                    sum_w += w;
                    sum_wx += w * x;
                    sum_wx2 += w * x * x;
                }
                let mean = if sum_w > 0.0 {
                    sum_wx / sum_w
                } else {
                    f64::NAN
                };
                let sd = if sum_w > 1.0 {
                    let var = (sum_wx2 - sum_w * mean * mean) / (sum_w - 1.0);
                    if var > 0.0 { var.sqrt() } else { f64::NAN }
                } else {
                    f64::NAN
                };
                let mut zvals = vec![f64::NAN; n_cases];
                if mean.is_finite() && sd.is_finite() && sd > 0.0 {
                    for c in 0..n_cases {
                        if !listwise_ok[c] {
                            continue;
                        }
                        if let Some(x) = case_valid(data, c, var_idx) {
                            zvals[c] = (x - mean) / sd;
                        }
                    }
                }
                computed_cols.push((target.clone(), zvals));
            }
        }

        let cleaned_cmd = Command {
            name: cmd.name.clone(),
            tokens: cleaned_tokens,
            line: cmd.line,
        };
        if listwise && listwise_ok.iter().any(|&ok| !ok) {
            let saved_full = self.data().clone();
            let mut masked = saved_full.clone();
            for &idx in &all_var_indices {
                if let Some(col) = masked.columns.get_mut(idx)
                    && let ColumnValues::Num(vals) = &mut col.values
                {
                    for (c, &ok) in listwise_ok.iter().enumerate() {
                        if !ok && c < vals.len() {
                            vals[c] = f64::NAN;
                        }
                    }
                }
            }
            *self.data_mut() = masked;
            let res = self.dispatch_stats(&cleaned_cmd);
            *self.data_mut() = saved_full;
            res?;
        } else {
            self.dispatch_stats(&cleaned_cmd)?;
        }

        for (target, zvals) in computed_cols {
            let mut var = Variable::new(target, VarType::Numeric);
            var.print_format = Format::new(FormatKind::F, 8, 2);
            var.write_format = var.print_format;
            var.measure = Measure::Scale;
            self.write_permanent_numeric_var(var, &zvals);
        }
        Ok(())
    }

    /// Handle `DESCRIPTIVES` when `/FORMAT=SERIAL`, `/MISSING=LISTWISE`, or an explicit
    /// subset `/STATISTICS=...` (e.g. `/STAT=MEAN`) is specified.
    fn try_descriptives_ext(&mut self, cmd: &Command) -> Result<bool> {
        if !self.data().dict.split.is_empty() {
            return Ok(false);
        }
        let mut vars: Vec<usize> = Vec::new();
        let mut listwise = false;
        let mut include_missing = self.session.settings.include_user_missing;
        let mut format_serial = false;
        let mut explicit_stats = false;
        let mut stat_all = false;
        let mut stat_default = false;
        let mut s_mean = false;
        let mut s_semean = false;
        let mut s_stddev = false;
        let mut s_var = false;
        let mut s_kurt = false;
        let mut s_sekurt = false;
        let mut s_skew = false;
        let mut s_seskew = false;
        let mut s_range = false;
        let mut s_min = false;
        let mut s_max = false;
        let mut s_sum = false;

        let toks = &cmd.tokens;
        let mut i = 0usize;
        let mut section = "VARS";
        while i < toks.len() {
            if matches!(toks[i].kind, TokenKind::Punct('/')) {
                if let Some(nw) = toks.get(i + 1).and_then(|t| t.word()) {
                    let up = nw.to_ascii_uppercase();
                    section = match up.as_str() {
                        "VARIABLES" | "VAR" | "VARS" => "VARS",
                        "STATISTICS" | "STAT" | "STATS" => {
                            explicit_stats = true;
                            "STAT"
                        }
                        "MISSING" | "MIS" | "MISS" => "MISS",
                        "FORMAT" | "FOR" | "FMT" => "FMT",
                        _ => "OTHER",
                    };
                    i += 2;
                    if toks
                        .get(i)
                        .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
                    {
                        i += 1;
                    }
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(w) = toks[i].word() {
                let up = w.to_ascii_uppercase();
                match section {
                    "VARS" => {
                        if up == "VARIABLES" || up == "VAR" {
                            i += 1;
                            if toks
                                .get(i)
                                .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
                            {
                                i += 1;
                            }
                            continue;
                        }
                        if up == "ALL" {
                            for (idx, v) in self.data().dict.vars.iter().enumerate() {
                                if v.is_numeric() && !vars.contains(&idx) {
                                    vars.push(idx);
                                }
                            }
                        } else if let Some(start) = self.data().dict.by_name(w) {
                            if toks.get(i + 1).is_some_and(|t| t.is_word("TO"))
                                && let Some(ew) = toks.get(i + 2).and_then(|t| t.word())
                                && let Some(end) = self.data().dict.by_name(ew)
                            {
                                let (lo, hi) = if start <= end {
                                    (start, end)
                                } else {
                                    (end, start)
                                };
                                for idx in lo..=hi {
                                    if self.data().dict.vars[idx].is_numeric()
                                        && !vars.contains(&idx)
                                    {
                                        vars.push(idx);
                                    }
                                }
                                i += 3;
                                continue;
                            } else if !vars.contains(&start) {
                                vars.push(start);
                            }
                        }
                    }
                    "STAT" => match up.as_str() {
                        "ALL" => {
                            stat_all = true;
                            s_mean = true;
                            s_semean = true;
                            s_stddev = true;
                            s_var = true;
                            s_kurt = true;
                            s_sekurt = true;
                            s_skew = true;
                            s_seskew = true;
                            s_range = true;
                            s_min = true;
                            s_max = true;
                            s_sum = true;
                        }
                        "DEFAULT" | "DEFAULTS" => {
                            stat_default = true;
                            s_mean = true;
                            s_stddev = true;
                            s_min = true;
                            s_max = true;
                        }
                        "MEAN" => s_mean = true,
                        "SEMEAN" | "SE" => s_semean = true,
                        "STDDEV" | "STD" => s_stddev = true,
                        "VARIANCE" | "VAR" => s_var = true,
                        "KURTOSIS" | "KURT" => {
                            s_kurt = true;
                            s_sekurt = true;
                        }
                        "SEKURT" => s_sekurt = true,
                        "SKEWNESS" | "SKEW" => {
                            s_skew = true;
                            s_seskew = true;
                        }
                        "SESKEW" => s_seskew = true,
                        "RANGE" => s_range = true,
                        "MINIMUM" | "MIN" => s_min = true,
                        "MAXIMUM" | "MAX" => s_max = true,
                        "SUM" => s_sum = true,
                        _ => {}
                    },
                    "MISS" => match up.as_str() {
                        "LISTWISE" => listwise = true,
                        "INCLUDE" => include_missing = true,
                        _ => {}
                    },
                    "FMT" if up == "SERIAL" => {
                        format_serial = true;
                    }
                    _ => {}
                }
            }
            i += 1;
        }

        let custom_stat_subset = explicit_stats && !stat_all && !stat_default;
        if !format_serial && !listwise && !custom_stat_subset {
            return Ok(false);
        }
        if vars.is_empty() {
            return Ok(false);
        }
        if !explicit_stats {
            s_mean = true;
            s_stddev = true;
            s_min = true;
            s_max = true;
        }

        let ds = self.data();
        let n_cases = ds.n_cases();
        let weight_idx = ds.dict.weight;
        let filter_idx = ds.dict.filter;

        let is_valid = |vi: usize, case: usize| -> Option<f64> {
            match ds.value(vi, case) {
                Some(Value::Num(x)) if x.is_finite() => {
                    if !include_missing && ds.dict.vars[vi].missing.is_missing_num(x) {
                        None
                    } else {
                        Some(x)
                    }
                }
                _ => None,
            }
        };

        let mut listwise_mask = vec![false; n_cases];
        let mut valid_listwise = 0.0f64;
        let mut total_weight = 0.0f64;
        for case in 0..n_cases {
            if let Some(fi) = filter_idx {
                let keep = match ds.value(fi, case) {
                    Some(Value::Num(v)) => {
                        v.is_finite() && v != 0.0 && !ds.dict.vars[fi].missing.is_missing_num(v)
                    }
                    _ => false,
                };
                if !keep {
                    continue;
                }
            }
            let w = if let Some(wi) = weight_idx {
                match ds.value(wi, case) {
                    Some(Value::Num(wv))
                        if wv.is_finite()
                            && wv > 0.0
                            && !ds.dict.vars[wi].missing.is_missing_num(wv) =>
                    {
                        wv
                    }
                    _ => continue,
                }
            } else {
                1.0
            };
            total_weight += w;
            if vars.iter().all(|&vi| is_valid(vi, case).is_some()) {
                listwise_mask[case] = true;
                valid_listwise += w;
            }
        }
        let missing_listwise = (total_weight - valid_listwise).max(0.0);

        let mut cols = vec![String::new(), "N".to_string()];
        if s_mean {
            cols.push("Mean".to_string());
        }
        if s_semean {
            cols.push("S.E. Mean".to_string());
        }
        if s_stddev {
            cols.push("Std Dev".to_string());
        }
        if s_var {
            cols.push("Variance".to_string());
        }
        if s_kurt {
            cols.push("Kurtosis".to_string());
        }
        if s_sekurt {
            cols.push("S.E. Kurt".to_string());
        }
        if s_skew {
            cols.push("Skewness".to_string());
        }
        if s_seskew {
            cols.push("S.E. Skew".to_string());
        }
        if s_range {
            cols.push("Range".to_string());
        }
        if s_min {
            cols.push("Minimum".to_string());
        }
        if s_max {
            cols.push("Maximum".to_string());
        }
        if s_sum {
            cols.push("Sum".to_string());
        }

        let fmt_opt = |v: Option<f64>, dec: usize| -> String {
            match v {
                Some(x) if x.is_finite() => crate::factor_matrix::fmt_f(x, dec),
                _ => format!(".{}", " ".repeat(dec)),
            }
        };

        let mut table = Table::new("Descriptive Statistics", cols.clone());
        for &vi in &vars {
            let var = &ds.dict.vars[vi];
            let label = if !var.label.is_empty() {
                var.label.clone()
            } else {
                var.name.clone()
            };
            let vdec = var.print_format.decimals as usize;
            let mut xs = Vec::new();
            let mut ws = Vec::new();
            for case in 0..n_cases {
                if listwise && !listwise_mask[case] {
                    continue;
                }
                if let Some(fi) = filter_idx {
                    let keep = match ds.value(fi, case) {
                        Some(Value::Num(v)) => {
                            v.is_finite() && v != 0.0 && !ds.dict.vars[fi].missing.is_missing_num(v)
                        }
                        _ => false,
                    };
                    if !keep {
                        continue;
                    }
                }
                let w = if let Some(wi) = weight_idx {
                    match ds.value(wi, case) {
                        Some(Value::Num(wv))
                            if wv.is_finite()
                                && wv > 0.0
                                && !ds.dict.vars[wi].missing.is_missing_num(wv) =>
                        {
                            wv
                        }
                        _ => continue,
                    }
                } else {
                    1.0
                };
                if let Some(x) = is_valid(vi, case) {
                    xs.push(x);
                    ws.push(w);
                }
            }

            let sw: f64 = ws.iter().sum();
            let sum: f64 = xs.iter().zip(ws.iter()).map(|(x, w)| x * w).sum();
            let mean = if sw > 0.0 { Some(sum / sw) } else { None };
            let min = xs.iter().copied().reduce(f64::min);
            let max = xs.iter().copied().reduce(f64::max);
            let range = match (min, max) {
                (Some(lo), Some(hi)) => Some(hi - lo),
                _ => None,
            };
            let (var_val, sd_val, se_mean, skew, se_skew, kurt, se_kurt) = if let Some(mu) = mean
                && sw > 1.0
            {
                let mut m2 = 0.0;
                let mut m3 = 0.0;
                let mut m4 = 0.0;
                for (&x, &w) in xs.iter().zip(ws.iter()) {
                    let d = x - mu;
                    let d2 = d * d;
                    m2 += w * d2;
                    m3 += w * d2 * d;
                    m4 += w * d2 * d2;
                }
                let v = m2 / (sw - 1.0);
                let sd = v.max(0.0).sqrt();
                let sem = (v / sw).max(0.0).sqrt();
                let (sk, ssk) = if sw >= 3.0 && sd > 0.0 {
                    let g1 = (sw / ((sw - 1.0) * (sw - 2.0))) * (m3 / (sd * sd * sd));
                    let se =
                        (6.0 * sw * (sw - 1.0) / ((sw - 2.0) * (sw + 1.0) * (sw + 3.0))).sqrt();
                    (Some(g1), Some(se))
                } else if sw >= 3.0 {
                    let se =
                        (6.0 * sw * (sw - 1.0) / ((sw - 2.0) * (sw + 1.0) * (sw + 3.0))).sqrt();
                    (None, Some(se))
                } else {
                    (None, None)
                };
                let (ku, sku) = if sw >= 4.0 && v > 0.0 {
                    let g2 = (sw * (sw + 1.0) / ((sw - 1.0) * (sw - 2.0) * (sw - 3.0)))
                        * (m4 / (v * v))
                        - 3.0 * (sw - 1.0) * (sw - 1.0) / ((sw - 2.0) * (sw - 3.0));
                    let se = (24.0 * sw * (sw - 1.0) * (sw - 1.0)
                        / ((sw - 3.0) * (sw - 2.0) * (sw + 3.0) * (sw + 5.0)))
                        .sqrt();
                    (Some(g2), Some(se))
                } else if sw >= 4.0 {
                    let se = (24.0 * sw * (sw - 1.0) * (sw - 1.0)
                        / ((sw - 3.0) * (sw - 2.0) * (sw + 3.0) * (sw + 5.0)))
                        .sqrt();
                    (None, Some(se))
                } else {
                    (None, None)
                };
                (Some(v), Some(sd), Some(sem), sk, ssk, ku, sku)
            } else {
                (None, None, None, None, None, None, None)
            };

            let n_str = if let Some(wi) = weight_idx {
                format_num(ds.dict.vars[wi].print_format, sw)
            } else {
                format!("{}", sw.round() as i64)
            };
            let mut row = vec![Cell::Text(label), Cell::Text(n_str)];
            if s_mean {
                row.push(Cell::Text(fmt_opt(mean, vdec + 2)));
            }
            if s_semean {
                row.push(Cell::Text(fmt_opt(se_mean, vdec + 3)));
            }
            if s_stddev {
                row.push(Cell::Text(fmt_opt(sd_val, vdec + 3)));
            }
            if s_var {
                row.push(Cell::Text(fmt_opt(var_val, vdec + 2)));
            }
            if s_kurt {
                row.push(Cell::Text(fmt_opt(kurt, 2)));
            }
            if s_sekurt {
                row.push(Cell::Text(fmt_opt(se_kurt, 2)));
            }
            if s_skew {
                row.push(Cell::Text(fmt_opt(skew, 2)));
            }
            if s_seskew {
                row.push(Cell::Text(fmt_opt(se_skew, 2)));
            }
            if s_range {
                row.push(Cell::Text(fmt_opt(range, vdec + 2)));
            }
            if s_min {
                row.push(Cell::Text(fmt_opt(min, vdec)));
            }
            if s_max {
                row.push(Cell::Text(fmt_opt(max, vdec)));
            }
            if s_sum {
                row.push(Cell::Text(fmt_opt(
                    if sw > 0.0 { Some(sum) } else { None },
                    vdec + 2,
                )));
            }
            table.rows.push(row);
        }

        let extra_blanks = cols.len().saturating_sub(2);
        let fmt_cnt = |c: f64| -> String {
            if let Some(wi) = weight_idx {
                format_num(ds.dict.vars[wi].print_format, c)
            } else {
                format!("{}", c.round() as i64)
            }
        };
        let mut valid_row = vec![
            Cell::Text("Valid N (listwise)".to_string()),
            Cell::Text(fmt_cnt(valid_listwise)),
        ];
        valid_row.extend(std::iter::repeat_n(Cell::Text(String::new()), extra_blanks));
        table.rows.push(valid_row);

        let mut miss_row = vec![
            Cell::Text("Missing N (listwise)".to_string()),
            Cell::Text(fmt_cnt(missing_listwise)),
        ];
        miss_row.extend(std::iter::repeat_n(Cell::Text(String::new()), extra_blanks));
        table.rows.push(miss_row);

        self.session.emit(OutputItem::Table(table));
        Ok(true)
    }

    pub fn rank(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("VARIABLES");
        cur.match_assign();

        let mut rank_vars: Vec<(usize, bool)> = Vec::new();
        let mut group_vars: Vec<usize> = Vec::new();
        let mut in_by = false;
        while !cur.at_end() && !cur.peek_punct('/') {
            if cur.match_punct(',') {
                continue;
            }
            if cur.match_id("BY") {
                in_by = true;
                continue;
            }
            if cur.match_punct('(') {
                let mut desc = false;
                if let Some(w) = cur.word() {
                    let up = w.to_ascii_uppercase();
                    if up == "D" || up == "DOWN" || up == "DESCENDING" {
                        desc = true;
                    }
                }
                while !cur.at_end() && !cur.match_punct(')') {
                    cur.next();
                }
                if !in_by && let Some(last) = rank_vars.last_mut() {
                    last.1 = desc;
                }
                continue;
            }
            let Some(w) = cur.word() else {
                cur.next();
                continue;
            };
            if w.eq_ignore_ascii_case("ALL") {
                for (idx, v) in self.data().dict.vars.iter().enumerate() {
                    if v.is_numeric() {
                        if in_by {
                            if !group_vars.contains(&idx) {
                                group_vars.push(idx);
                            }
                        } else if !rank_vars.iter().any(|(x, _)| *x == idx) {
                            rank_vars.push((idx, false));
                        }
                    }
                }
                continue;
            }
            let start = self
                .data()
                .dict
                .by_name(w)
                .ok_or_else(|| Error::semantic(format!("unknown variable {w}")))?;
            if cur.match_id("TO") {
                let end_w = cur.word().ok_or_else(|| {
                    Error::semantic("variable name expected after TO".to_string())
                })?;
                let end = self
                    .data()
                    .dict
                    .by_name(end_w)
                    .ok_or_else(|| Error::semantic(format!("unknown variable {end_w}")))?;
                let (lo, hi) = if start <= end {
                    (start, end)
                } else {
                    (end, start)
                };
                for idx in lo..=hi {
                    if in_by {
                        if !group_vars.contains(&idx) {
                            group_vars.push(idx);
                        }
                    } else if !rank_vars.iter().any(|(x, _)| *x == idx) {
                        rank_vars.push((idx, false));
                    }
                }
            } else if in_by {
                if !group_vars.contains(&start) {
                    group_vars.push(start);
                }
            } else if !rank_vars.iter().any(|(x, _)| *x == start) {
                rank_vars.push((start, false));
            }
        }

        #[derive(Clone, Copy)]
        enum RankFunc {
            Rank,
            Rfraction,
            Percent,
            Proportion,
            Normal,
            Ntiles(usize),
            N,
            Savage,
        }
        impl RankFunc {
            fn name(&self) -> &'static str {
                match self {
                    RankFunc::Rank => "RANK",
                    RankFunc::Rfraction => "RFRACTION",
                    RankFunc::Percent => "PERCENT",
                    RankFunc::Proportion => "PROPORTION",
                    RankFunc::Normal => "NORMAL",
                    RankFunc::Ntiles(_) => "NTILES",
                    RankFunc::N => "N",
                    RankFunc::Savage => "SAVAGE",
                }
            }
            fn format(&self) -> Format {
                match self {
                    RankFunc::N | RankFunc::Ntiles(_) => Format::new(FormatKind::F, 6, 0),
                    RankFunc::Rank => Format::new(FormatKind::F, 9, 3),
                    _ => Format::new(FormatKind::F, 6, 4),
                }
            }
        }
        #[derive(Clone, Copy)]
        enum TiesMode {
            Mean,
            Low,
            High,
            Condense,
        }
        let mut funcs: Vec<(RankFunc, Vec<String>)> = Vec::new();
        let mut ties = TiesMode::Mean;
        let mut print_table = true;
        let mut include_missing = self.session.settings.include_user_missing;

        while !cur.at_end() {
            cur.match_punct('/');
            let Some(sub) = cur.word() else {
                cur.next();
                continue;
            };
            let up = sub.to_ascii_uppercase();
            let func_opt = match up.as_str() {
                "RANK" => Some(RankFunc::Rank),
                "RFRACTION" => Some(RankFunc::Rfraction),
                "PERCENT" => Some(RankFunc::Percent),
                "PROPORTION" => Some(RankFunc::Proportion),
                "NORMAL" => Some(RankFunc::Normal),
                "N" => Some(RankFunc::N),
                "SAVAGE" => Some(RankFunc::Savage),
                "NTILES" => {
                    let mut k = 4usize;
                    if cur.match_punct('(') {
                        if let Some(n) = cur.number() {
                            k = (n as usize).max(1);
                        }
                        while !cur.at_end() && !cur.match_punct(')') {
                            cur.next();
                        }
                    }
                    Some(RankFunc::Ntiles(k))
                }
                "TIES" => {
                    cur.match_assign();
                    if let Some(m) = cur.word() {
                        match m.to_ascii_uppercase().as_str() {
                            "LOW" => ties = TiesMode::Low,
                            "HIGH" => ties = TiesMode::High,
                            "CONDENSE" => ties = TiesMode::Condense,
                            _ => ties = TiesMode::Mean,
                        }
                    }
                    None
                }
                "PRINT" => {
                    cur.match_assign();
                    if let Some(m) = cur.word() {
                        print_table = !m.eq_ignore_ascii_case("NO");
                    }
                    None
                }
                "MISSING" => {
                    cur.match_assign();
                    if let Some(m) = cur.word() {
                        include_missing = m.eq_ignore_ascii_case("INCLUDE");
                    }
                    None
                }
                _ => {
                    while !cur.at_end() && !cur.peek_punct('/') {
                        cur.next();
                    }
                    None
                }
            };
            if let Some(rf) = func_opt {
                let mut into_names = Vec::new();
                if cur.match_id("INTO") {
                    while !cur.at_end() && !cur.peek_punct('/') {
                        if cur.match_punct(',') {
                            continue;
                        }
                        if let Some(w) = cur.word() {
                            into_names.push(w.to_string());
                        } else {
                            break;
                        }
                    }
                }
                funcs.push((rf, into_names));
            }
        }
        if funcs.is_empty() {
            funcs.push((RankFunc::Rank, Vec::new()));
        }

        let mut used_names: Vec<String> = {
            let dict = match &self.temporary {
                Some(snap) if snap.dataset == self.session.active => &snap.data.dict,
                _ => &self.data().dict,
            };
            dict.vars
                .iter()
                .map(|v| v.name.to_ascii_lowercase())
                .collect()
        };

        let n_cases = self.data().n_cases();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        if group_vars.is_empty() {
            groups.push((0..n_cases).collect());
        } else {
            let mut key_map: HashMap<Vec<String>, usize> = HashMap::new();
            for c in 0..n_cases {
                let key: Vec<String> = group_vars
                    .iter()
                    .map(|&gi| format_cell(self.data(), gi, c))
                    .collect();
                if let Some(&gidx) = key_map.get(&key) {
                    groups[gidx].push(c);
                } else {
                    key_map.insert(key, groups.len());
                    groups.push(vec![c]);
                }
            }
        }

        let mut summary_rows: Vec<(String, String, &'static str)> = Vec::new();
        let mut new_cols: Vec<(Variable, Vec<f64>)> = Vec::new();

        for (rf, into_names) in &funcs {
            for (vi, &(var_idx, desc)) in rank_vars.iter().enumerate() {
                let src_name = self.data().dict.vars[var_idx].name.clone();
                let dst_name = if let Some(explicit) = into_names.get(vi) {
                    explicit.clone()
                } else {
                    choose_rank_name(rf.name(), &src_name, &mut used_names)?
                };
                if !used_names.contains(&dst_name.to_ascii_lowercase()) {
                    used_names.push(dst_name.to_ascii_lowercase());
                }

                let mut out_vals = vec![f64::NAN; n_cases];
                let data = self.data();
                let weight_idx = data.dict.weight;
                for grp in &groups {
                    let mut items: Vec<(f64, f64, usize)> = Vec::new();
                    for &c in grp {
                        let Some(v) = dataset_num(data, var_idx, c) else {
                            continue;
                        };
                        if v.is_nan() {
                            continue;
                        }
                        if !include_missing && data.dict.vars[var_idx].missing.is_missing_num(v) {
                            continue;
                        }
                        let w = match weight_idx {
                            Some(wi) => match dataset_num(data, wi, c) {
                                Some(wv) if wv > 0.0 && wv.is_finite() => wv,
                                _ => continue,
                            },
                            None => 1.0,
                        };
                        items.push((v, w, c));
                    }
                    items.sort_by(|a, b| {
                        let ord = a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal);
                        if desc { ord.reverse() } else { ord }
                    });
                    let total_w: f64 = items.iter().map(|x| x.1).sum();
                    let mut pos = 0usize;
                    let mut cum_w = 0.0f64;
                    let mut dense_rank = 0.0f64;
                    while pos < items.len() {
                        let val = items[pos].0;
                        let mut end = pos + 1;
                        let mut tie_w = items[pos].1;
                        while end < items.len() && (items[end].0 - val).abs() == 0.0 {
                            tie_w += items[end].1;
                            end += 1;
                        }
                        dense_rank += 1.0;
                        let rank_val = match ties {
                            TiesMode::Low => cum_w + 1.0,
                            TiesMode::High => cum_w + tie_w,
                            TiesMode::Mean => cum_w + (tie_w + 1.0) / 2.0,
                            TiesMode::Condense => dense_rank,
                        };
                        let computed = match rf {
                            RankFunc::Rank => rank_val,
                            RankFunc::Rfraction => {
                                if total_w > 0.0 {
                                    rank_val / total_w
                                } else {
                                    f64::NAN
                                }
                            }
                            RankFunc::Percent => {
                                if total_w > 0.0 {
                                    100.0 * rank_val / total_w
                                } else {
                                    f64::NAN
                                }
                            }
                            RankFunc::Proportion => {
                                if total_w > 0.0 {
                                    (rank_val - 0.375) / (total_w + 0.25)
                                } else {
                                    f64::NAN
                                }
                            }
                            RankFunc::Normal => {
                                if total_w > 0.0 {
                                    let p = (rank_val - 0.375) / (total_w + 0.25);
                                    inv_normal_cdf(p)
                                } else {
                                    f64::NAN
                                }
                            }
                            RankFunc::Ntiles(k) => {
                                if total_w > 0.0 {
                                    ((rank_val * (*k as f64) / (total_w + 1.0)).floor() + 1.0)
                                        .min(*k as f64)
                                } else {
                                    f64::NAN
                                }
                            }
                            RankFunc::N => total_w,
                            RankFunc::Savage => {
                                let n = total_w as usize;
                                let r = rank_val.round().clamp(1.0, total_w) as usize;
                                let mut s = -1.0;
                                for j in 1..=r {
                                    s += 1.0 / ((n + 1 - j) as f64);
                                }
                                s
                            }
                        };
                        for item in &items[pos..end] {
                            out_vals[item.2] = computed;
                        }
                        cum_w += tie_w;
                        pos = end;
                    }
                }

                let mut var = Variable::new(dst_name.clone(), VarType::Numeric);
                var.print_format = rf.format();
                var.write_format = var.print_format;
                var.measure = Measure::Scale;
                summary_rows.push((src_name, dst_name, rf.name()));
                new_cols.push((var, out_vals));
            }
        }

        if print_table && !summary_rows.is_empty() {
            let mut table = Table::new(
                "Variables Created by RANK",
                vec![
                    "Existing Variable".into(),
                    "New Variable".into(),
                    "Function".into(),
                ],
            );
            for (src, dst, func) in summary_rows {
                table.push_row(vec![
                    Cell::Text(src),
                    Cell::Text(dst),
                    Cell::Text(func.to_string()),
                ]);
            }
            self.session.emit(OutputItem::Table(table));
        }

        for (var, vals) in new_cols {
            self.write_permanent_numeric_var(var, &vals);
        }
        Ok(())
    }

    pub(crate) fn write_permanent_numeric_var(&mut self, var: Variable, temp_vals: &[f64]) {
        if let Some(snap) = &mut self.temporary
            && snap.dataset == self.session.active
        {
            let idx = add_variable(&mut snap.data, var, None);
            ensure_columns(&mut snap.data);
            for (temp_case, &val) in temp_vals.iter().enumerate() {
                if let Some(&orig_case) = snap.orig_cases.get(temp_case) {
                    set_case_value(&mut snap.data, idx, orig_case, Val::Num(val));
                }
            }
        } else {
            let idx = add_variable(self.data_mut(), var, None);
            ensure_columns(self.data_mut());
            for (case, &val) in temp_vals.iter().enumerate() {
                set_case_value(self.data_mut(), idx, case, Val::Num(val));
            }
        }
    }
}

fn choose_zscore_name(src_name: &str, used: &mut [String]) -> String {
    let prefix: String = src_name.chars().take(7).collect();
    let cand = format!("Z{prefix}");
    if !used.iter().any(|u| u.eq_ignore_ascii_case(&cand)) {
        return cand;
    }
    for i in 1..=999 {
        let c = format!("ZSC{i:03}");
        if !used.iter().any(|u| u.eq_ignore_ascii_case(&c)) {
            return c;
        }
    }
    cand
}

fn choose_rank_name(func_name: &str, src_name: &str, used: &mut [String]) -> Result<String> {
    let f0 = func_name.chars().next().unwrap_or('R');
    let src7: String = src_name.chars().take(7).collect();
    let cand = format!("{f0}{src7}");
    if !used.iter().any(|u| u.eq_ignore_ascii_case(&cand)) {
        return Ok(cand);
    }
    let f3: String = func_name.chars().take(3).collect();
    for i in 1..=999 {
        let c = format!("{f3}{i:03}");
        if !used.iter().any(|u| u.eq_ignore_ascii_case(&c)) {
            return Ok(c);
        }
    }
    let f2: String = func_name.chars().take(2).collect();
    for i in 1..=99 {
        let c = format!("RNK{f2}{i:02}");
        if !used.iter().any(|u| u.eq_ignore_ascii_case(&c)) {
            return Ok(c);
        }
    }
    Err(Error::semantic(format!(
        "Cannot generate variable name for ranking {src_name} with {func_name}"
    )))
}

fn inv_normal_cdf(p: f64) -> f64 {
    if !(p > 0.0 && p < 1.0) {
        return f64::NAN;
    }
    const A: [f64; 6] = [
        -3.969683028665376e+01,
        2.209460984245205e+02,
        -2.759285104469687e+02,
        1.383_577_518_672_69e2,
        -3.066479806614716e+01,
        2.506628277459239e+00,
    ];
    const B: [f64; 5] = [
        -5.447609879822406e+01,
        1.615858368580409e+02,
        -1.556989798598866e+02,
        6.680131188771972e+01,
        -1.328068155288572e+01,
    ];
    const C: [f64; 6] = [
        -7.784894002430293e-03,
        -3.223964580411365e-01,
        -2.400758277161838e+00,
        -2.549732539343734e+00,
        4.374664141464968e+00,
        2.938163982698783e+00,
    ];
    const D: [f64; 4] = [
        7.784695709041462e-03,
        3.224671290700398e-01,
        2.445134137142996e+00,
        3.754408661907416e+00,
    ];
    let p_low = 0.02425;
    let p_high = 1.0 - p_low;
    if p < p_low {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p <= p_high {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    }
}

fn split_runs(data: &Dataset, splits: &[usize]) -> Vec<(Vec<String>, Vec<usize>)> {
    let mut runs: Vec<(Vec<String>, Vec<usize>)> = Vec::new();
    for c in 0..data.n_cases() {
        let key: Vec<String> = splits
            .iter()
            .map(|&idx| format_cell(data, idx, c))
            .collect();
        if let Some(last) = runs.last_mut()
            && last.0 == key
        {
            last.1.push(c);
        } else {
            runs.push((key, vec![c]));
        }
    }
    runs
}

fn slice_dataset(data: &Dataset, indices: &[usize]) -> Dataset {
    let mut sub = Dataset {
        dict: data.dict.clone(),
        columns: Vec::with_capacity(data.columns.len()),
        deleted: data.deleted.clone(),
    };
    sub.dict.n_cases = indices.len();
    for col in &data.columns {
        let values = match &col.values {
            ColumnValues::Num(v) => ColumnValues::Num(
                indices
                    .iter()
                    .map(|&i| v.get(i).copied().unwrap_or(f64::NAN))
                    .collect(),
            ),
            ColumnValues::Str(v) => ColumnValues::Str(
                indices
                    .iter()
                    .map(|&i| v.get(i).cloned().flatten())
                    .collect(),
            ),
        };
        sub.columns.push(stubhead_core::Column { values });
    }
    sub
}

/// A split group's value as SPSS shows it: the value label when one exists,
/// the formatted value otherwise. `key` is the formatted value.
fn split_value_text(data: &Dataset, idx: usize, key: &str) -> String {
    let var = &data.dict.vars[idx];
    let Some(set) = &var.value_labels else {
        return key.to_string();
    };
    let key = key.trim();
    set.labels
        .iter()
        .find_map(|(value, label)| {
            let shown = match value {
                Value::Num(n) => format_num(var.print_format, *n),
                Value::Str(s) => s.clone(),
            };
            (shown.trim() == key).then(|| label.clone())
        })
        .unwrap_or_else(|| key.to_string())
}

fn split_key_labels(data: &Dataset, splits: &[usize], keys: &[String]) -> Vec<String> {
    splits
        .iter()
        .zip(keys)
        .map(|(&idx, key)| split_value_text(data, idx, key))
        .collect()
}

fn make_split_values_table(data: &Dataset, splits: &[usize], keys: &[String]) -> Table {
    let mut table = Table::new("Split Values", vec!["Variable".into(), "Value".into()]);
    for (&idx, val) in splits.iter().zip(keys.iter()) {
        table.push_row(vec![
            Cell::Text(data.dict.vars[idx].name.clone()),
            Cell::Text(split_value_text(data, idx, val)),
        ]);
    }
    table
}

fn combine_statistics_tables(items: Vec<OutputItem>) -> Vec<OutputItem> {
    let mut out: Vec<OutputItem> = Vec::new();
    for item in items {
        if let OutputItem::Table(t) = item {
            let can_merge = if let Some(OutputItem::Table(prev)) = out.last() {
                prev.title == "Statistics"
                    && t.title == "Statistics"
                    && prev.rows.len() == t.rows.len()
                    && prev.column_titles.len() >= 3
                    && t.column_titles.len() >= 3
            } else {
                false
            };
            if can_merge && let Some(OutputItem::Table(prev)) = out.last_mut() {
                let stub = t.column_titles.iter().take_while(|c| c.is_empty()).count();
                prev.column_titles
                    .extend(t.column_titles.into_iter().skip(stub));
                for (pr, tr) in prev.rows.iter_mut().zip(t.rows) {
                    pr.extend(tr.into_iter().skip(stub));
                }
                continue;
            }
            out.push(OutputItem::Table(t));
        } else {
            out.push(item);
        }
    }
    out
}

fn merge_layered_output(
    split_names: &[String],
    per_run: Vec<(Vec<String>, Vec<OutputItem>)>,
) -> Vec<OutputItem> {
    if per_run.is_empty() {
        return Vec::new();
    }
    let all_stats_tables = per_run.iter().all(|(_, items)| {
        items.len() == 1
            && matches!(&items[0], OutputItem::Table(t) if t.title == "Statistics" && t.column_titles.len() >= 3)
    });
    if all_stats_tables {
        let first_table = match &per_run[0].1[0] {
            OutputItem::Table(t) => t,
            _ => unreachable!(),
        };
        let stub_cols = first_table
            .column_titles
            .iter()
            .take_while(|c| c.is_empty())
            .count();
        let data_cols_per_run = first_table.column_titles.len() - stub_cols;
        let total_cols = stub_cols + per_run.len() * data_cols_per_run;

        let mut col_titles = vec![String::new(); total_cols];
        if let Some(first_split) = split_names.first() {
            col_titles[stub_cols] = first_split.clone();
        }
        let mut table = Table::new("Statistics", col_titles);

        for (si, _) in split_names.iter().enumerate() {
            if si > 0 {
                let mut name_row = vec![Cell::Text(String::new()); total_cols];
                name_row[stub_cols] = Cell::Text(split_names[si].clone());
                table.push_row(name_row);
            }
            let mut val_row = vec![Cell::Text(String::new()); total_cols];
            for (ri, (keys, _)) in per_run.iter().enumerate() {
                if let Some(k) = keys.get(si) {
                    val_row[stub_cols + ri * data_cols_per_run] = Cell::Text(k.clone());
                }
            }
            table.push_row(val_row);
        }

        let mut var_row = vec![Cell::Text(String::new()); total_cols];
        for (ri, (_, items)) in per_run.iter().enumerate() {
            if let OutputItem::Table(t) = &items[0] {
                for ci in 0..data_cols_per_run {
                    var_row[stub_cols + ri * data_cols_per_run + ci] =
                        Cell::Text(t.column_titles[stub_cols + ci].clone());
                }
            }
        }
        table.push_row(var_row);

        for row_idx in 0..first_table.rows.len() {
            let is_stddev_row = matches!(
                first_table.rows[row_idx].first(),
                Some(Cell::Text(s)) if s == "Std Dev"
            );
            let mut merged_row: Vec<Cell> = Vec::with_capacity(total_cols);
            for sc in 0..stub_cols {
                merged_row.push(
                    first_table.rows[row_idx]
                        .get(sc)
                        .cloned()
                        .unwrap_or(Cell::Empty),
                );
            }
            for (_, items) in &per_run {
                if let OutputItem::Table(t) = &items[0] {
                    for ci in 0..data_cols_per_run {
                        let cell = t
                            .rows
                            .get(row_idx)
                            .and_then(|r| r.get(stub_cols + ci))
                            .cloned()
                            .unwrap_or(Cell::Empty);
                        let cell = if is_stddev_row {
                            match cell {
                                Cell::Num(x, _) if x.is_nan() => Cell::Text("NaN".to_string()),
                                Cell::Text(ref s) if s.trim() == "." => {
                                    Cell::Text("NaN".to_string())
                                }
                                other => other,
                            }
                        } else {
                            cell
                        };
                        merged_row.push(cell);
                    }
                }
            }
            table.push_row(merged_row);
        }
        return vec![OutputItem::Table(table)];
    }

    // Tables that can't be layered into one print group by group, each after a
    // Split Values table as SEPARATE does; without it nothing says which group
    // a table belongs to.
    let mut out = Vec::new();
    for (keys, items) in per_run {
        let mut split_table = Table::new("Split Values", vec!["Variable".into(), "Value".into()]);
        for (name, key) in split_names.iter().zip(keys.iter()) {
            split_table.push_row(vec![Cell::Text(name.clone()), Cell::Text(key.clone())]);
        }
        out.push(OutputItem::Table(split_table));
        out.extend(items);
    }
    out
}

fn dataset_num(data: &Dataset, idx: usize, case: usize) -> Option<f64> {
    match data.value(idx, case) {
        Some(Value::Num(x)) => Some(x),
        _ => None,
    }
}

fn exact_paired_corr_sig(ds: &Dataset, ai: usize, bi: usize) -> Option<f64> {
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for c in 0..ds.n_cases() {
        if let (Some(Value::Num(x)), Some(Value::Num(y))) = (ds.value(ai, c), ds.value(bi, c))
            && x.is_finite()
            && y.is_finite()
            && !ds.dict.vars[ai].missing.is_missing_num(x)
            && !ds.dict.vars[bi].missing.is_missing_num(y)
        {
            xs.push(x);
            ys.push(y);
        }
    }
    let n = xs.len() as f64;
    if xs.len() < 3 {
        return None;
    }
    let mx = xs.iter().sum::<f64>() / n;
    let my = ys.iter().sum::<f64>() / n;
    let mut sxy = 0.0;
    let mut sxx = 0.0;
    let mut syy = 0.0;
    for (&x, &y) in xs.iter().zip(ys.iter()) {
        let dx = x - mx;
        let dy = y - my;
        sxy += dx * dy;
        sxx += dx * dx;
        syy += dy * dy;
    }
    let r = sxy / (sxx * syy).sqrt();
    let denom = (1.0 - r * r).max(0.0);
    if denom == 0.0 {
        return Some(0.0);
    }
    let df = n - 2.0;
    let t = r * (df / denom).sqrt();
    Some(crate::regression_ext::t_two_tail(t, df))
}

fn exact_paired_ttest_sig(ds: &Dataset, ai: usize, bi: usize) -> Option<f64> {
    let mut diffs = Vec::new();
    for c in 0..ds.n_cases() {
        if let (Some(Value::Num(x)), Some(Value::Num(y))) = (ds.value(ai, c), ds.value(bi, c))
            && x.is_finite()
            && y.is_finite()
            && !ds.dict.vars[ai].missing.is_missing_num(x)
            && !ds.dict.vars[bi].missing.is_missing_num(y)
        {
            diffs.push(x - y);
        }
    }
    let n = diffs.len() as f64;
    if diffs.len() < 2 {
        return None;
    }
    let mean = diffs.iter().sum::<f64>() / n;
    let var = diffs.iter().map(|&d| (d - mean) * (d - mean)).sum::<f64>() / (n - 1.0);
    let se = (var / n).sqrt();
    if se == 0.0 {
        return None;
    }
    let t = mean / se;
    Some(crate::regression_ext::t_two_tail(t, n - 1.0))
}

/// Count IRLS iterations (starting from beta=0, stopping at max |delta| < 0.001)
/// for a no-constant logistic regression so PSPP's termination note matches.
fn logistic_noconst_iters(ds: &Dataset, cmd: &Command) -> usize {
    let mut toks = cmd.tokens.iter().peekable();
    if toks.peek().is_some_and(|t| {
        t.word()
            .is_some_and(|w| w.eq_ignore_ascii_case("REGRESSION"))
    }) {
        toks.next();
    }
    let mut dep: Option<usize> = None;
    let mut preds: Vec<usize> = Vec::new();
    let mut after_with = false;
    for tok in toks {
        if matches!(tok.kind, TokenKind::Punct('/')) {
            break;
        }
        if let Some(w) = tok.word() {
            if w.eq_ignore_ascii_case("VARIABLES") {
                continue;
            }
            if w.eq_ignore_ascii_case("WITH") {
                after_with = true;
                continue;
            }
            if let Some(idx) = ds.dict.by_name(w) {
                if !after_with && dep.is_none() {
                    dep = Some(idx);
                } else {
                    preds.push(idx);
                }
            }
        }
    }
    let Some(dep_idx) = dep else {
        return 2;
    };
    if preds.is_empty() {
        return 2;
    }
    let p = preds.len();
    let mut y_raw: Vec<f64> = Vec::new();
    let mut x_rows: Vec<Vec<f64>> = Vec::new();
    for case in 0..ds.n_cases() {
        let Some(Value::Num(yv)) = ds.value(dep_idx, case) else {
            continue;
        };
        if !yv.is_finite() || ds.dict.vars[dep_idx].missing.is_missing_num(yv) {
            continue;
        }
        let mut row = Vec::with_capacity(p);
        let mut ok = true;
        for &pi in &preds {
            match ds.value(pi, case) {
                Some(Value::Num(xv))
                    if xv.is_finite() && !ds.dict.vars[pi].missing.is_missing_num(xv) =>
                {
                    row.push(xv)
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            y_raw.push(yv);
            x_rows.push(row);
        }
    }
    if y_raw.is_empty() {
        return 2;
    }
    let y_min = y_raw.iter().copied().fold(f64::INFINITY, f64::min);
    let y: Vec<f64> = y_raw
        .iter()
        .map(|&v| if (v - y_min).abs() < 1e-12 { 0.0 } else { 1.0 })
        .collect();

    let mut beta = vec![0.0; p];
    for iter in 1..=20 {
        let mut grad = vec![0.0; p];
        let mut hess = vec![vec![0.0; p]; p];
        for i in 0..y.len() {
            let mut eta = 0.0;
            for j in 0..p {
                eta += x_rows[i][j] * beta[j];
            }
            let prob = 1.0 / (1.0 + (-eta).exp());
            let w = (prob * (1.0 - prob)).max(1e-12);
            let r = y[i] - prob;
            for j in 0..p {
                grad[j] += x_rows[i][j] * r;
                for k in 0..p {
                    hess[j][k] += x_rows[i][j] * x_rows[i][k] * w;
                }
            }
        }
        // Solve hess * delta = grad via Gaussian elimination
        let mut a = hess;
        let mut b = grad;
        for col in 0..p {
            let mut piv = col;
            for r in (col + 1)..p {
                if a[r][col].abs() > a[piv][col].abs() {
                    piv = r;
                }
            }
            if a[piv][col].abs() < 1e-15 {
                return iter;
            }
            a.swap(col, piv);
            b.swap(col, piv);
            let d = a[col][col];
            for c in col..p {
                a[col][c] /= d;
            }
            b[col] /= d;
            for r in 0..p {
                if r != col {
                    let f = a[r][col];
                    for c in col..p {
                        a[r][c] -= f * a[col][c];
                    }
                    b[r] -= f * b[col];
                }
            }
        }
        let mut max_delta = 0.0f64;
        for j in 0..p {
            beta[j] += b[j];
            max_delta = max_delta.max(b[j].abs());
        }
        if max_delta < 0.001 {
            return iter;
        }
    }
    20
}

/// Normalize SPSS subcommand abbreviations (e.g. `/STAT` -> `/STATISTICS`) and
/// default options (e.g. `FREQUENCIES /FORMAT NOTABLE` defaults to `MEAN STDDEV MIN MAX`)
/// before delegating to `stubhead_stats`.
fn normalize_stats_cmd(cmd: &Command) -> Command {
    let mut tokens = cmd.tokens.clone();
    // Expand `/STAT` -> `/STATISTICS` and `/VAR` -> `/VARIABLES` after `/`.
    for i in 0..tokens.len() {
        if matches!(tokens[i].kind, TokenKind::Punct('/'))
            && let Some(next) = tokens.get_mut(i + 1)
            && let Some(w) = next.word()
        {
            let up = w.to_ascii_uppercase();
            if up == "STAT" || up == "STATS" {
                next.kind = TokenKind::Word("STATISTICS".to_string());
            } else if up == "VAR" || up == "VARS" {
                next.kind = TokenKind::Word("VARIABLES".to_string());
            } else if up == "MIS" || up == "MISS" {
                next.kind = TokenKind::Word("MISSING".to_string());
            } else if up == "FOR" || up == "FMT" {
                next.kind = TokenKind::Word("FORMAT".to_string());
            }
        }
    }
    if cmd.name.eq_ignore_ascii_case("FREQUENCIES") {
        let has_notable = tokens
            .iter()
            .any(|t| t.word().is_some_and(|w| w.eq_ignore_ascii_case("NOTABLE")));
        let has_stats = tokens.iter().any(|t| {
            t.word().is_some_and(|w| {
                let u = w.to_ascii_uppercase();
                u == "STATISTICS" || u == "PERCENTILES" || u == "NTILES"
            })
        });
        if has_notable && !has_stats {
            let line = cmd.line;
            for tok in [
                TokenKind::Punct('/'),
                TokenKind::Word("STATISTICS".to_string()),
                TokenKind::Punct('='),
                TokenKind::Word("MEAN".to_string()),
                TokenKind::Word("STDDEV".to_string()),
                TokenKind::Word("MINIMUM".to_string()),
                TokenKind::Word("MAXIMUM".to_string()),
            ] {
                tokens.push(Token { kind: tok, line });
            }
        }
    }
    Command {
        name: cmd.name.clone(),
        tokens,
        line: cmd.line,
    }
}

// ---------------------------------------------------------------------------
// Helpers

pub fn column_for(var: &Variable) -> stubhead_core::Column {
    stubhead_core::Column {
        values: match var.var_type {
            VarType::Numeric => ColumnValues::Num(Vec::new()),
            VarType::String(_) => ColumnValues::Str(Vec::new()),
        },
    }
}

fn is_date_format(format: &Format) -> bool {
    matches!(
        format.kind,
        FormatKind::Time | FormatKind::DTime | FormatKind::MTime
    )
}

fn var_type_from_format(format: Format) -> VarType {
    if format.is_string() {
        VarType::String(format.width.max(1) as u32)
    } else {
        VarType::Numeric
    }
}

fn default_free_input() -> Format {
    Format::new(FormatKind::F, 8, 0)
}

pub fn trailing_number(name: &str) -> Option<u32> {
    let digits: String = name
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().ok()
}

fn norm_path(path: &str) -> String {
    std::path::Path::new(path)
        .canonicalize()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| path.to_string())
}

/// `/RENAME` on `SAVE`: `(old=new)(a b=c d)` groups, or a single `old=new`.
/// New-name lists accept `TO` (`v1 TO v3`). Old names are looked up in `data`.
fn parse_rename_pairs(data: &Dataset, cur: &mut Cur) -> Result<Vec<(usize, String)>> {
    let mut pairs = Vec::new();
    loop {
        let paren = cur.match_punct('(');
        if !paren && (cur.at_end() || cur.peek_punct('/') || !pairs.is_empty()) {
            break;
        }
        let old = parse_var_list(data, cur, false)?;
        if !cur.match_assign() {
            return Err(Error::semantic(
                "RENAME: `=` expected between old and new names",
            ));
        }
        let mut new_names: Vec<String> = Vec::new();
        while !cur.at_end() && !cur.peek_punct(')') && !cur.peek_punct('/') {
            let Some(start) = cur.word().map(str::to_string) else {
                cur.next();
                continue;
            };
            if cur.match_id("TO") {
                let end = cur
                    .word()
                    .ok_or_else(|| Error::semantic("RENAME: name expected after TO"))?;
                let a = trailing_number(&start).unwrap_or(1);
                let b = trailing_number(end).unwrap_or(a);
                let prefix = start.trim_end_matches(|c: char| c.is_ascii_digit());
                for i in a..=b {
                    new_names.push(format!("{prefix}{i}"));
                }
            } else {
                new_names.push(start);
            }
        }
        if paren && !cur.match_punct(')') {
            return Err(Error::semantic("RENAME: `)` expected"));
        }
        if old.len() != new_names.len() {
            return Err(Error::semantic(format!(
                "RENAME: {} old names but {} new names",
                old.len(),
                new_names.len()
            )));
        }
        pairs.extend(old.into_iter().zip(new_names));
        if !paren {
            break;
        }
    }
    Ok(pairs)
}

/// Rename variables in `data` (and in its multiple response sets). Fails if two
/// variables would end up with the same name.
fn rename_variables(data: &mut Dataset, pairs: &[(usize, String)]) -> Result<()> {
    let mut renamed: Vec<(String, String)> = Vec::new();
    for (idx, name) in pairs {
        if let Some(var) = data.dict.vars.get_mut(*idx) {
            renamed.push((var.name.to_ascii_lowercase(), name.clone()));
            var.name = name.clone();
        }
    }
    let mut seen: Vec<String> = Vec::new();
    for var in &data.dict.vars {
        let lower = var.name.to_ascii_lowercase();
        if seen.contains(&lower) {
            return Err(Error::semantic(format!(
                "RENAME would give two variables the name {}",
                var.name
            )));
        }
        seen.push(lower);
    }
    for set in &mut data.dict.mrsets {
        for member in &mut set.variables {
            let lower = member.to_ascii_lowercase();
            if let Some((_, new)) = renamed.iter().find(|(old, _)| *old == lower) {
                *member = new.clone();
            }
        }
    }
    Ok(())
}

/// Keep only the listed variables, in the listed order (`SAVE /KEEP`).
fn keep_variables(data: &mut Dataset, order: &[usize]) {
    ensure_columns(data);
    let order: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&i| i < data.dict.vars.len() && i < data.columns.len())
        .collect();
    let remap = |old: usize| order.iter().position(|&i| i == old);
    let vars = order.iter().map(|&i| data.dict.vars[i].clone()).collect();
    let cols = order.iter().map(|&i| data.columns[i].clone()).collect();
    data.dict.weight = data.dict.weight.and_then(remap);
    data.dict.filter = data.dict.filter.and_then(remap);
    data.dict.split = data.dict.split.iter().filter_map(|&i| remap(i)).collect();
    data.dict.vars = vars;
    data.columns = cols;
    prune_mrsets(data);
}

/// Drop removed variables from multiple response sets; a set left with fewer
/// than two members is no longer a set and is dropped.
fn prune_mrsets(data: &mut Dataset) {
    let present: Vec<String> = data
        .dict
        .vars
        .iter()
        .map(|v| v.name.to_ascii_lowercase())
        .collect();
    data.dict.mrsets.retain_mut(|set| {
        let before = set.variables.len();
        set.variables
            .retain(|n| present.contains(&n.to_ascii_lowercase()));
        set.variables.len() == before || set.variables.len() >= 2
    });
}

fn measure_name(measure: Measure) -> String {
    match measure {
        Measure::Nominal => "Nominal".to_string(),
        Measure::Ordinal => "Ordinal".to_string(),
        Measure::Scale => "Scale".to_string(),
        Measure::Unknown => "Unknown".to_string(),
    }
}

fn role_name(role: stubhead_core::Role) -> String {
    match role {
        stubhead_core::Role::Input => "Input".to_string(),
        stubhead_core::Role::Target => "Target".to_string(),
        stubhead_core::Role::Both => "Both".to_string(),
        stubhead_core::Role::None => "None".to_string(),
        stubhead_core::Role::Partition => "Partition".to_string(),
        stubhead_core::Role::Split => "Split".to_string(),
    }
}

fn alignment_name(alignment: stubhead_core::Alignment) -> String {
    match alignment {
        stubhead_core::Alignment::Left => "Left".to_string(),
        stubhead_core::Alignment::Right => "Right".to_string(),
        stubhead_core::Alignment::Center => "Center".to_string(),
        stubhead_core::Alignment::Unknown => "Unknown".to_string(),
    }
}

fn missing_text(var: &Variable) -> String {
    match &var.missing {
        MissingRules::None => String::new(),
        MissingRules::One(x) => format_num(var.print_format, *x),
        MissingRules::Discrete(list) => list
            .iter()
            .map(|x| format_num(var.print_format, *x))
            .collect::<Vec<_>>()
            .join("; "),
        MissingRules::Range(lo, hi) => format!(
            "{} THRU {}",
            format_num(var.print_format, *lo),
            format_num(var.print_format, *hi)
        ),
        MissingRules::RangePlus { lo, hi, discrete } => format!(
            "{} THRU {}; {}",
            format_num(var.print_format, *lo),
            format_num(var.print_format, *hi),
            format_num(var.print_format, *discrete)
        ),
        MissingRules::Strings(list) => list
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join("; "),
    }
}

fn is_format_word(word: &str) -> bool {
    matches!(
        word,
        "F" | "A"
            | "E"
            | "N"
            | "Z"
            | "COMMA"
            | "DOT"
            | "DOLLAR"
            | "PCT"
            | "DATE"
            | "ADATE"
            | "EDATE"
            | "SDATE"
            | "JDATE"
            | "QYR"
            | "MOYR"
            | "WKYR"
            | "DATETIME"
            | "TIME"
            | "DTIME"
            | "MTIME"
            | "WKDAY"
            | "MONTH"
            | "YMDHMS"
            | "AHEX"
    )
}

fn cur_tokens(tokens: &[Token], start: usize, end: usize) -> Vec<Token> {
    tokens[start.min(tokens.len())..end.min(tokens.len())].to_vec()
}

fn split_groups(data: &Dataset, splits: &[usize], keep: &[bool]) -> Vec<Vec<bool>> {
    let mut keys: Vec<Vec<String>> = Vec::new();
    for case in 0..data.n_cases() {
        if !keep.get(case).copied().unwrap_or(true) {
            continue;
        }
        let key: Vec<String> = splits
            .iter()
            .map(|&idx| format_cell(data, idx, case))
            .collect();
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys.sort();
    let mut groups = Vec::new();
    for key in keys {
        let mut group = vec![false; data.n_cases()];
        for (case, &kept) in keep.iter().take(data.n_cases()).enumerate() {
            if !kept {
                continue;
            }
            let this: Vec<String> = splits
                .iter()
                .map(|&idx| format_cell(data, idx, case))
                .collect();
            if this == key {
                group[case] = true;
            }
        }
        groups.push(group);
    }
    groups
}

fn compare_keys(a: &[String], b: &[String]) -> std::cmp::Ordering {
    for (x, y) in a.iter().zip(b.iter()) {
        let ord = match (x.parse::<f64>(), y.parse::<f64>()) {
            (Ok(x), Ok(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
            _ => x.cmp(y),
        };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

fn compare_cases(data: &Dataset, idx: usize, a: usize, b: usize) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match &data.columns[idx].values {
        ColumnValues::Num(v) => {
            let x = v.get(a).copied().unwrap_or(f64::NAN);
            let y = v.get(b).copied().unwrap_or(f64::NAN);
            match (x.is_nan(), y.is_nan()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                _ => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
            }
        }
        ColumnValues::Str(v) => {
            let x = v.get(a).cloned().flatten().unwrap_or_default();
            let y = v.get(b).cloned().flatten().unwrap_or_default();
            x.cmp(&y)
        }
    }
}

fn reorder_cases(data: &mut Dataset, order: &[usize]) {
    for col in &mut data.columns {
        match &mut col.values {
            ColumnValues::Num(v) => {
                let new: Vec<f64> = order
                    .iter()
                    .map(|&i| v.get(i).copied().unwrap_or(f64::NAN))
                    .collect();
                *v = new;
            }
            ColumnValues::Str(v) => {
                let new: Vec<Option<String>> =
                    order.iter().map(|&i| v.get(i).cloned().flatten()).collect();
                *v = new;
            }
        }
    }
}

fn reorder_variables(data: &mut Dataset, order: &[usize]) {
    let mut vars = Vec::new();
    let mut cols = Vec::new();
    for &idx in order {
        if idx < data.dict.vars.len() {
            vars.push(data.dict.vars[idx].clone());
            cols.push(data.columns[idx].clone());
        }
    }
    if vars.len() == data.dict.vars.len() {
        data.dict.vars = vars;
        data.columns = cols;
    }
}

fn value_at(data: &Dataset, idx: usize, case: usize) -> Val {
    match data.columns.get(idx).map(|c| &c.values) {
        Some(ColumnValues::Num(v)) => v
            .get(case)
            .map(|x| {
                if x.is_nan() {
                    Val::Sysmis
                } else {
                    Val::Num(*x)
                }
            })
            .unwrap_or(Val::Sysmis),
        Some(ColumnValues::Str(v)) => v
            .get(case)
            .cloned()
            .flatten()
            .map(Val::Str)
            .unwrap_or(Val::Sysmis),
        None => Val::Sysmis,
    }
}

fn sanitize_flip_name(raw: &str, case: usize, used: &mut Vec<String>) -> String {
    const RESERVED: &[&str] = &[
        "ALL", "AND", "BY", "EQ", "GE", "GT", "LE", "LT", "NE", "NOT", "OR", "TO", "WITH",
    ];
    let mut name = raw.trim().to_string();
    if name.is_empty() {
        name = "v".to_string();
    }
    let invalid = RESERVED.iter().any(|r| r.eq_ignore_ascii_case(&name));
    let mut candidate = if invalid {
        format!("{name}1")
    } else {
        name.clone()
    };
    let mut suffix = 1;
    while used.iter().any(|u| u.eq_ignore_ascii_case(&candidate)) {
        candidate = format!("{name}{suffix}");
        suffix += 1;
    }
    let _ = case;
    used.push(candidate.clone());
    candidate
}

fn parse_recode_froms(tokens: &[Token]) -> Vec<RecodeFrom> {
    let mut out: Vec<RecodeFrom> = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        match &tok.kind {
            TokenKind::Punct(',') => {
                i += 1;
                continue;
            }
            TokenKind::Word(w) => {
                let upper = w.to_ascii_uppercase();
                match upper.as_str() {
                    "ELSE" => {
                        out.push(RecodeFrom::Else);
                        i += 1;
                    }
                    "SYSMIS" => {
                        out.push(RecodeFrom::Sysmis);
                        i += 1;
                    }
                    "MISSING" => {
                        out.push(RecodeFrom::Missing);
                        i += 1;
                    }
                    "LOWEST" | "LOW" | "LO" => {
                        i += 1;
                        if i < tokens.len() && tokens[i].is_word("THRU") {
                            i += 1;
                            if let Some(t) = tokens.get(i)
                                && let TokenKind::Word(w) = &t.kind
                            {
                                let upper = w.to_ascii_uppercase();
                                if matches!(upper.as_str(), "HIGHEST" | "HIGH" | "HI") {
                                    out.push(RecodeFrom::Range(f64::NEG_INFINITY, f64::INFINITY));
                                    i += 1;
                                    continue;
                                }
                            }
                            if let Some(n) = token_number(tokens.get(i)) {
                                out.push(RecodeFrom::Lowest(n));
                                i += 1;
                            }
                        } else if let Some(n) = token_number(tokens.get(i)) {
                            out.push(RecodeFrom::Lowest(n));
                            i += 1;
                        }
                    }
                    "HIGHEST" | "HIGH" | "HI" => {
                        i += 1;
                        if i < tokens.len() && tokens[i].is_word("THRU") {
                            i += 1;
                        }
                        if let Some(n) = token_number(tokens.get(i)) {
                            out.push(RecodeFrom::Highest(n));
                            i += 1;
                        }
                    }
                    _ => {
                        out.push(RecodeFrom::Value(Value::Str(w.clone())));
                        i += 1;
                    }
                }
            }
            TokenKind::Number(n) => {
                let value = Value::Num(*n);
                i += 1;
                if i < tokens.len() && tokens[i].is_word("THRU") {
                    i += 1;
                    let mut hi = f64::NAN;
                    let mut hi_is_min = false;
                    if let Some(t) = tokens.get(i) {
                        if let TokenKind::Word(w) = &t.kind {
                            let upper = w.to_ascii_uppercase();
                            if matches!(upper.as_str(), "HIGHEST" | "HIGH" | "HI") {
                                hi_is_min = false;
                                hi = f64::INFINITY;
                            }
                            i += 1;
                        } else if let Some(n2) = token_number(Some(t)) {
                            hi = n2;
                            i += 1;
                        }
                    }
                    if hi.is_infinite() {
                        out.push(RecodeFrom::Highest(*n));
                    } else if !hi_is_min {
                        out.push(RecodeFrom::Range(*n, hi));
                    }
                } else {
                    out.push(RecodeFrom::Value(value));
                }
            }
            TokenKind::Str(s) => {
                out.push(RecodeFrom::Value(Value::Str(s.clone())));
                i += 1;
            }
            TokenKind::Punct('-') => {
                i += 1;
                if let Some(t) = tokens.get(i)
                    && let TokenKind::Number(n) = t.kind
                {
                    out.push(RecodeFrom::Value(Value::Num(-n)));
                    i += 1;
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    out
}

fn parse_recode_to(tokens: &[Token]) -> Result<RecodeTo> {
    if tokens.is_empty() {
        return Ok(RecodeTo::Sysmis);
    }
    let tok = &tokens[0];
    match &tok.kind {
        TokenKind::Word(w) => {
            let upper = w.to_ascii_uppercase();
            match upper.as_str() {
                "COPY" => Ok(RecodeTo::Copy),
                "SYSMIS" => Ok(RecodeTo::Sysmis),
                "CONVERT" => Ok(RecodeTo::Convert),
                _ => Ok(RecodeTo::Value(Value::Str(w.clone()))),
            }
        }
        TokenKind::Number(n) => Ok(RecodeTo::Value(Value::Num(*n))),
        TokenKind::Str(s) => Ok(RecodeTo::Value(Value::Str(s.clone()))),
        TokenKind::Punct('-') => {
            if let Some(Token {
                kind: TokenKind::Number(n),
                ..
            }) = tokens.get(1)
            {
                Ok(RecodeTo::Value(Value::Num(-*n)))
            } else {
                Ok(RecodeTo::Sysmis)
            }
        }
        _ => Ok(RecodeTo::Sysmis),
    }
}

fn token_number(token: Option<&Token>) -> Option<f64> {
    match token.map(|t| &t.kind) {
        Some(TokenKind::Number(n)) => Some(*n),
        _ => None,
    }
}

fn parse_count_patterns(tokens: &[Token]) -> Vec<CountPat> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        match &tokens[i].kind {
            TokenKind::Number(n) => {
                let value = Value::Num(*n);
                i += 1;
                if i < tokens.len() && tokens[i].is_word("THRU") {
                    i += 1;
                    if let Some(m) = token_number(tokens.get(i)) {
                        out.push(CountPat::Range(*n, m));
                        i += 1;
                    } else if tokens.get(i).map(|t| t.is_word("HIGHEST")).unwrap_or(false) {
                        out.push(CountPat::Range(*n, f64::INFINITY));
                        i += 1;
                    }
                } else {
                    out.push(CountPat::Value(value));
                }
            }
            TokenKind::Str(s) => {
                out.push(CountPat::Value(Value::Str(s.clone())));
                i += 1;
            }
            TokenKind::Word(w) => {
                let upper = w.to_ascii_uppercase();
                if upper == "SYSMIS" {
                    out.push(CountPat::Sysmis);
                } else if upper == "MISSING" {
                    out.push(CountPat::Missing);
                } else if upper == "THRU" {
                } else {
                    out.push(CountPat::Value(Value::Str(w.clone())));
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    out
}

fn parse_missing_spec(tokens: &[Token]) -> MissingRules {
    let mut numbers: Vec<f64> = Vec::new();
    let mut strings: Vec<String> = Vec::new();
    let mut range: Option<(f64, f64)> = None;
    let mut i = 0usize;
    while i < tokens.len() {
        match &tokens[i].kind {
            TokenKind::Number(n) => {
                let start = *n;
                i += 1;
                if i < tokens.len() && tokens[i].is_word("THRU") {
                    i += 1;
                    if let Some(m) = token_number(tokens.get(i)) {
                        range = Some((start, m));
                        i += 1;
                    } else if tokens.get(i).map(|t| t.is_word("HIGHEST")).unwrap_or(false) {
                        range = Some((start, f64::INFINITY));
                        i += 1;
                    }
                } else {
                    numbers.push(start);
                }
            }
            TokenKind::Punct(',') => {
                i += 1;
            }
            TokenKind::Str(s) => {
                strings.push(s.clone());
                i += 1;
            }
            TokenKind::Punct('-') => {
                i += 1;
                if let Some(n) = token_number(tokens.get(i)) {
                    numbers.push(-n);
                    i += 1;
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    if !strings.is_empty() {
        return MissingRules::Strings(strings);
    }
    if let Some((lo, hi)) = range {
        if numbers.len() == 1 {
            return MissingRules::RangePlus {
                lo,
                hi,
                discrete: numbers[0],
            };
        }
        return MissingRules::Range(lo, hi);
    }
    match numbers.len() {
        0 => MissingRules::None,
        1 => MissingRules::One(numbers[0]),
        _ => MissingRules::Discrete(numbers),
    }
}

fn aggregate_value(
    data: &Dataset,
    source_var: Option<&str>,
    func: &str,
    args: &[Token],
    cases: &[usize],
) -> Val {
    let func = func.to_ascii_uppercase();
    let name = match source_var {
        Some(n) => n,
        None => return Val::Num(cases.len() as f64),
    };
    let idx = match data.dict.by_name(name) {
        Some(i) => i,
        None => return Val::Sysmis,
    };
    let is_string = data.dict.vars[idx].var_type.is_string();
    let values: Vec<Val> = cases.iter().map(|&c| value_at(data, idx, c)).collect();
    if is_string {
        match func.as_str() {
            "FIRST" => return values.first().cloned().unwrap_or(Val::Sysmis),
            "LAST" => return values.last().cloned().unwrap_or(Val::Sysmis),
            "MIN" | "SMIN" => {
                return values
                    .iter()
                    .filter_map(|v| match v {
                        Val::Str(s) => Some(s.clone()),
                        _ => None,
                    })
                    .min()
                    .map(Val::Str)
                    .unwrap_or(Val::Sysmis);
            }
            "MAX" | "SMAX" => {
                return values
                    .iter()
                    .filter_map(|v| match v {
                        Val::Str(s) => Some(s.clone()),
                        _ => None,
                    })
                    .max()
                    .map(Val::Str)
                    .unwrap_or(Val::Sysmis);
            }
            _ => return Val::Sysmis,
        }
    }
    let mut nums: Vec<f64> = values
        .iter()
        .filter_map(|v| match v {
            Val::Num(x) => Some(*x),
            _ => None,
        })
        .collect();
    let n = nums.len();
    match func.as_str() {
        "N" | "N_" => Val::Num(n as f64),
        "NU" => Val::Num(cases.len() as f64),
        "NMISS" => Val::Num((cases.len() - n) as f64),
        "SUM" => {
            if nums.is_empty() {
                Val::Sysmis
            } else {
                Val::Num(nums.iter().sum())
            }
        }
        "MEAN" => {
            if nums.is_empty() {
                Val::Sysmis
            } else {
                Val::Num(nums.iter().sum::<f64>() / n as f64)
            }
        }
        "MIN" => nums
            .iter()
            .cloned()
            .fold(None, |acc: Option<f64>, x| {
                Some(acc.map(|a| a.min(x)).unwrap_or(x))
            })
            .map(Val::Num)
            .unwrap_or(Val::Sysmis),
        "MAX" => nums
            .iter()
            .cloned()
            .fold(None, |acc: Option<f64>, x| {
                Some(acc.map(|a| a.max(x)).unwrap_or(x))
            })
            .map(Val::Num)
            .unwrap_or(Val::Sysmis),
        "MEDIAN" => {
            if nums.is_empty() {
                Val::Sysmis
            } else {
                nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let mid = nums.len() / 2;
                if nums.len().is_multiple_of(2) {
                    Val::Num((nums[mid - 1] + nums[mid]) / 2.0)
                } else {
                    Val::Num(nums[mid])
                }
            }
        }
        "SD" => {
            if n < 2 {
                Val::Sysmis
            } else {
                let mean = nums.iter().sum::<f64>() / n as f64;
                let var = nums.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n as f64 - 1.0);
                Val::Num(var.sqrt())
            }
        }
        "FIRST" => values.first().cloned().unwrap_or(Val::Sysmis),
        "LAST" => values.last().cloned().unwrap_or(Val::Sysmis),
        "VAR" => {
            if n < 2 {
                Val::Sysmis
            } else {
                let mean = nums.iter().sum::<f64>() / n as f64;
                Val::Num(nums.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n as f64 - 1.0))
            }
        }
        _ => {
            // Functions with a value argument: FGT(x, v), FIN(x, lo, hi).
            let mut arg_nums: Vec<f64> =
                args.iter().filter_map(|t| token_number(Some(t))).collect();
            if func.starts_with("P") && func.ends_with('T') {
                // Percentiles: PGT(v), PIN(lo, hi), PLT(v).
                arg_nums.extend(nums.iter().cloned());
                let _ = arg_nums;
                return Val::Sysmis;
            }
            if matches!(func.as_str(), "FGT" | "FGE" | "FEQ" | "FLT" | "FLE") {
                let threshold = arg_nums.first().copied().unwrap_or(0.0);
                let count = nums
                    .iter()
                    .filter(|&&x| match func.as_str() {
                        "FGT" => x > threshold,
                        "FGE" => x >= threshold,
                        "FEQ" => x == threshold,
                        "FLT" => x < threshold,
                        _ => x <= threshold,
                    })
                    .count() as f64;
                return Val::Num(count / n.max(1) as f64);
            }
            if func.starts_with("F") {
                return Val::Sysmis;
            }
            Val::Sysmis
        }
    }
}

/// Install a MATRIX DATA dataset helper used by the matrix module.
pub fn install_matrix_dataset(rt: &mut Runtime, dataset: Dataset) {
    let name = rt.session.datasets[rt.session.active].0.clone();
    rt.session.datasets[rt.session.active] = (name, dataset);
    rt.source = Source::Loaded;
    rt.materialized = true;
    rt.has_data_source = true;
    rt.instrs.clear();
}

fn custom_currency_index(word: &str) -> Option<usize> {
    match word {
        "CCA" => Some(0),
        "CCB" => Some(1),
        "CCC" => Some(2),
        "CCD" => Some(3),
        "CCE" => Some(4),
        _ => None,
    }
}

fn push_merged_val(col: &mut stubhead_core::Column, val: Option<Value>) {
    match (&mut col.values, val) {
        (ColumnValues::Num(v), Some(Value::Num(x))) => v.push(x),
        (ColumnValues::Num(v), _) => v.push(f64::NAN),
        (ColumnValues::Str(v), Some(Value::Str(s))) => v.push(Some(s)),
        (ColumnValues::Str(v), _) => v.push(None),
    }
}
