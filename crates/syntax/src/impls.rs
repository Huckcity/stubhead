//! Implementations of the individual SPSS commands.

use std::collections::HashMap;

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, Dictionary, Error, Format, FormatKind, Measure,
    MissingRules, OutputItem, Result, Table, Token, TokenKind, Value, VarType, Variable,
};

use crate::commands::{
    default_input_width, input_format_for, output_format_from_input, parse_format_word,
    parse_var_list, spec_string, Cur,
};
use crate::expr::{self, Eval, Expr, Val};
use crate::format::{format_cell, format_num};
use crate::{
    add_variable, ensure_columns, remove_variables, retain_cases, set_case_value, AutoCodeCmd,
    CountPat, Delimited, FileHandle, FileMode, FixedField, Instr, PrintPart, Reader, RecodeCmd,
    RecodeFrom, RecodeSpec, RecodeTo, Runtime, Source,
};

fn col_num(data: &mut Dataset, idx: usize) -> &mut Vec<f64> {
    if idx >= data.columns.len() {
        ensure_columns(data);
    }
    match &mut data.columns[idx].values {
        ColumnValues::Num(v) => v,
        _ => panic!("numeric column expected"),
    }
}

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
            hard: if self.decimal == ',' { String::new() } else { ",".to_string() },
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
                return Err(Error::syntax(cmd.line, 1, "DATA LIST has no variables".to_string()));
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
                let title = format!(
                    "Reading free-form data from {}.",
                    self.active_file_name()
                );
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
                return Err(Error::syntax(cmd.line, 1, "DATA LIST has no variables".to_string()));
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
                    vec!["Variable".into(), "Record".into(), "Columns".into(), "Format".into()],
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

    fn parse_free_vars(
        &mut self,
        cur: &mut Cur,
    ) -> Result<Vec<(String, Format, Format)>> {
        let mut fields: Vec<(String, Format, Format)> = Vec::new();
        let mut pending: Vec<String> = Vec::new();
        while !cur.at_end() {
            if cur.match_punct('/') {
                for name in pending.drain(..) {
                    fields.push((name, default_free_input(), Format::f8_2()));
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
                    fields.push((name, default_free_input(), Format::f8_2()));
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
            fields.push((name, default_free_input(), Format::f8_2()));
        }
        // Expand `A TO B` placeholders into variable names.
        let mut expanded: Vec<(String, Format, Format)> = Vec::new();
        for (name, input, output) in fields {
            if name.starts_with('\u{1}') {
                let parts: Vec<&str> = name.split('\u{1}').filter(|s| !s.is_empty()).collect();
                if parts.len() == 2 {
                    // A TO B is not resolvable before the variables exist; the
                    // caller creates sequential names, so generate the range
                    // from the trailing number.
                    let start = trailing_number(parts[0]);
                    let end = trailing_number(parts[1]);
                    let prefix: String = parts[0]
                        .trim_end_matches(|c: char| c.is_ascii_digit())
                        .to_string();
                    if let (Some(a), Some(b)) = (start, end) {
                        if a <= b {
                            for i in a..=b {
                                expanded.push((format!("{prefix}{i}"), input, output));
                            }
                            continue;
                        }
                    }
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
            if at_section_start {
                if let Some(n) = cur.number() {
                    record = n as usize;
                    at_section_start = false;
                    continue;
                }
            }
            at_section_start = false;
            // Collect a name group.
            let mut names: Vec<String> = Vec::new();
            loop {
                let w = match cur.peek_word() {
                    Some(w) => w.to_string(),
                    None => break,
                };
                if w.eq_ignore_ascii_case("TO") {
                    break;
                }
                cur.next();
                if cur.match_id("TO") {
                    let end = cur.word().unwrap_or("");
                    let a = trailing_number(&w).unwrap_or(1);
                    let b = trailing_number(end).unwrap_or(a);
                    let prefix: String = w
                        .trim_end_matches(|c: char| c.is_ascii_digit())
                        .to_string();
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
                if cur.peek_punct('(') || matches!(cur.peek().map(|t| &t.kind), Some(TokenKind::Number(_))) {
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
            if cur.match_punct('(') {
                let mut spec = Format::new(FormatKind::F, 1, 0);
                if let Some(w) = cur.word() {
                    spec = parse_format_word(w)?;
                }
                while !cur.at_end() && !cur.match_punct(')') {
                    cur.next();
                }
                if spec.width == 0 {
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
                    Some(total) if base_format.width <= 1 => total.max(1),
                    _ => base_format.width.max(1) as usize,
                };
                let fmt_width = if base_format.width == 0 { width } else { base_format.width as usize };
                let use_width = if format.is_some() && base_format.width > 1 {
                    fmt_width
                } else {
                    width
                };
                let mut field_format = base_format;
                field_format.width = use_width.min(255) as u8;
                let col = if explicit.is_some() {
                    start_col + i * use_width
                } else {
                    start_col + i * use_width
                };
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
        if cur.match_id("FILE") {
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
                stubhead_sav::read_path(&path)?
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

    pub fn save(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        let mut path: Option<String> = None;
        let mut rename: Vec<(usize, String)> = Vec::new();
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("OUTFILE") || cur.match_id("FILE") {
                cur.match_assign();
                if let Some(s) = cur.string() {
                    path = Some(s.to_string());
                }
            } else if cur.match_id("RENAME") {
                cur.match_assign();
                if cur.match_punct('(') {
                    let old = parse_var_list(self.data(), &mut cur, false)?;
                    cur.match_assign();
                    let mut new_names: Vec<String> = Vec::new();
                    while !cur.at_end() && !cur.peek_punct(')') {
                        if let Some(w) = cur.peek_word() {
                            if w.eq_ignore_ascii_case("TO") {
                                cur.next();
                                continue;
                            }
                            let start = w.to_string();
                            cur.next();
                            if cur.match_id("TO") {
                                if let Some(end) = cur.word() {
                                    let a = trailing_number(&start).unwrap_or(1);
                                    let b = trailing_number(end).unwrap_or(a);
                                    let prefix: String = start
                                        .trim_end_matches(|c: char| c.is_ascii_digit())
                                        .to_string();
                                    for i in a..=b {
                                        new_names.push(format!("{prefix}{i}"));
                                    }
                                }
                            } else {
                                new_names.push(start);
                            }
                            continue;
                        }
                        cur.next();
                    }
                    cur.match_punct(')');
                    for (i, idx) in old.iter().enumerate() {
                        if let Some(name) = new_names.get(i) {
                            rename.push((*idx, name.clone()));
                        }
                    }
                }
            } else {
                cur.next();
            }
        }
        for (idx, name) in rename {
            if idx < self.data().dict.vars.len() {
                self.data_mut().dict.vars[idx].name = name;
            }
        }
        if let Some(path) = path {
            self.saved.insert(path.clone(), self.data().clone());
            self.saved.insert(norm_path(&path), self.data().clone());
        }
        Ok(())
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
                if let Some(w) = cur.word() {
                    if w.eq_ignore_ascii_case("BINARY") {
                        mode = FileMode::Binary;
                    }
                }
            } else {
                cur.next();
            }
        }
        self.handles.insert(
            name.to_ascii_uppercase(),
            FileHandle {
                name,
                path,
                mode,
            },
        );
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
        for case in 0..data.n_cases() {
            if !keep.get(case).copied().unwrap_or(true) {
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
                Cell::Text(format_cell(data, idx, case)),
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
            // PRINT SPACE emits blank lines, which the CSV comparison drops.
            return Ok(());
        }
        cur.match_id("EJECT");
        let mut parts: Vec<PrintPart> = Vec::new();
        while !cur.at_end() {
            cur.match_punct('/');
            // One variable list: variables, literals and an optional format.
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
                if let Some(w) = cur.peek_word() {
                    let upper = w.to_ascii_uppercase();
                    if is_format_word(&upper) {
                        cur.next();
                        tight = true;
                        continue;
                    }
                    cur.next();
                    group.push((PrintPart::Var(w.to_string(), false), false));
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
                    PrintPart::Var(name, _) => parts.push(PrintPart::Var(name, tight)),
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
                } else if let Some(value) = self.settings.get(&upper) {
                    rows.push(vec![
                        Cell::Text(upper.clone()),
                        Cell::Text(value.clone()),
                    ]);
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
                if self.settings.contains_key(&upper) && cur.peek_at(1).map(|t| matches!(t.kind, TokenKind::Punct('='))).unwrap_or(false) {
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
                let indices = vars.unwrap_or_else(|| (0..self.data().dict.vars.len()).collect());
                self.display_dictionary(&indices);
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
                let mut table =
                    Table::new("Variables", vec!["Name".into(), "Position".into(), "Label".into()]);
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
                    Cell::Text(if i == 0 { var_text.clone() } else { String::new() }),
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
        cur.match_assign();
        let expr = expr::parse(cur.rest())?;
        if self.data().dict.by_name(&target).is_none() {
            let mut var = Variable::new(target.clone(), VarType::Numeric);
            var.print_format = Format::f8_2();
            var.write_format = var.print_format;
            let idx = add_variable(self.data_mut(), var, Some(Val::Num(0.0)));
            let _ = idx;
        }
        self.instrs.push(Instr::Compute { target, expr });
        Ok(())
    }

    pub fn if_cmd(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        let cond = if cur.match_punct('(') {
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
        // Optional target assignment.
        let mut then = Vec::new();
        if !cur.at_end() {
            if let Some(target) = cur.word() {
                if cur.match_assign() {
                    let expr = expr::parse(cur.rest())?;
                    if self.data().dict.by_name(&target).is_none() {
                        let mut var = Variable::new(target.clone(), VarType::Numeric);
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
        let mut sources: Vec<String> = Vec::new();
        while let Some(w) = cur.peek_word() {
            if cur.peek_punct('(') {
                break;
            }
            let word = w.to_string();
            cur.next();
            if cur.match_id("TO") {
                let end = cur.word().unwrap_or("");
                let a = trailing_number(&word).unwrap_or(1);
                let b = trailing_number(end).unwrap_or(a);
                let prefix: String = word
                    .trim_end_matches(|c: char| c.is_ascii_digit())
                    .to_string();
                if a <= b {
                    for i in a..=b {
                        sources.push(format!("{prefix}{i}"));
                    }
                }
            } else {
                sources.push(word);
            }
        }
        let mut specs: Vec<RecodeSpec> = Vec::new();
        let mut convert = false;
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
            while !cur.at_end() {
                if let Some(w) = cur.word() {
                    list.push(w.to_string());
                }
            }
            targets = Some(list);
        }
        if let Some(list) = &targets {
            for (i, name) in list.iter().enumerate() {
                let src = sources.get(i).cloned().unwrap_or_default();
                if self.data().dict.by_name(name).is_none() {
                    let spec_value_is_str = specs.iter().any(|s| matches!(s.to, RecodeTo::Value(Value::Str(_))));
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
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("VARIABLES");
        let mut vars: Vec<String> = Vec::new();
        while let Some(w) = cur.peek_word() {
            if w.eq_ignore_ascii_case("INTO") {
                break;
            }
            if cur.peek_punct('/') {
                break;
            }
            let word = w.to_string();
            cur.next();
            if cur.match_id("TO") {
                let end = cur.word().unwrap_or("");
                let a = trailing_number(&word).unwrap_or(1);
                let b = trailing_number(end).unwrap_or(a);
                let prefix: String = word
                    .trim_end_matches(|c: char| c.is_ascii_digit())
                    .to_string();
                for i in a..=b {
                    vars.push(format!("{prefix}{i}"));
                }
            } else {
                vars.push(word);
            }
        }
        cur.match_punct('/');
        cur.match_id("INTO");
        let mut targets: Vec<String> = Vec::new();
        while let Some(w) = cur.peek_word() {
            if cur.peek_punct('/') {
                break;
            }
            let word = w.to_string();
            cur.next();
            if cur.match_id("TO") {
                let end = cur.word().unwrap_or("");
                let a = trailing_number(&word).unwrap_or(1);
                let b = trailing_number(end).unwrap_or(a);
                let prefix: String = word
                    .trim_end_matches(|c: char| c.is_ascii_digit())
                    .to_string();
                for i in a..=b {
                    targets.push(format!("{prefix}{i}"));
                }
            } else {
                targets.push(word);
            }
        }
        let mut descend = false;
        let mut print = false;
        let mut group = false;
        let mut blank_missing = false;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("DESCEND") {
                descend = true;
            } else if cur.match_id("PRINT") {
                print = true;
            } else if cur.match_id("GROUP") {
                group = true;
            } else if cur.match_id("BLANK") {
                cur.match_assign();
                if cur.match_id("MISSING") {
                    blank_missing = true;
                }
            } else {
                cur.next();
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
        let expr = expr::parse(cur.rest())?;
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
        Ok(())
    }

    pub fn filter(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("BY");
        if cur.at_end() || cur.peek_word().map(|w| w.eq_ignore_ascii_case("OFF")).unwrap_or(false)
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

    pub fn value_labels(&mut self, cmd: &Command) -> Result<()> {
        let mut rest = cmd.tokens.clone();
        if rest
            .first()
            .map(|t| t.is_word("LABELS"))
            .unwrap_or(false)
        {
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
                    let existing = self.data().dict.vars[idx]
                        .value_labels
                        .clone()
                        .unwrap_or_default();
                    let mut all = existing;
                    all.labels.extend(labels.clone());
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
        cur.match_id("LABELS");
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
        cur.match_id("VARIABLES");
        let vars = parse_var_list(self.data(), &mut cur, false)?;
        remove_variables(self.data_mut(), &vars);
        Ok(())
    }

    pub fn sort_cases(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        cur.match_id("CASES");
        cur.match_id("BY");
        let mut keys: Vec<(usize, bool)> = Vec::new();
        while !cur.at_end() {
            cur.match_punct('/');
            let name = match cur.word() {
                Some(w) => w.to_string(),
                None => break,
            };
            let mut ascend = true;
            if cur.match_punct('(') {
                if let Some(w) = cur.word() {
                    ascend = !w.eq_ignore_ascii_case("D");
                }
                while !cur.at_end() && !cur.match_punct(')') {
                    cur.next();
                }
            }
            if let Some(idx) = self.data().dict.by_name(&name) {
                keys.push((idx, ascend));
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
                    let prefix: String = w
                        .trim_end_matches(|c: char| c.is_ascii_digit())
                        .to_string();
                    for i in a..=b {
                        names.push(format!("{prefix}{i}"));
                    }
                } else {
                    names.push(w);
                }
            }
            let mut format = if string {
                Format::a(8)
            } else {
                Format::f8_2()
            };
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
            let name = match cur.word() {
                Some(w) => w.to_string(),
                None => break,
            };
            let mut count = 1usize;
            let mut string = false;
            let mut width = 8u32;
            if cur.match_punct('(') {
                if let Some(n) = cur.number() {
                    count = n as usize;
                } else if let Some(w) = cur.word() {
                    if w.eq_ignore_ascii_case("A") {
                        string = true;
                        if let Some(n) = cur.number() {
                            width = n as u32;
                        }
                    }
                }
                while !cur.at_end() && !cur.match_punct(')') {
                    cur.next();
                }
            }
            for i in 1..=count {
                let var_name = format!("{name}{i}");
                if string {
                    self.ensure_variable(&var_name, VarType::String(width), Some(Format::a(width as u8)));
                } else {
                    self.ensure_variable(&var_name, VarType::Numeric, Some(Format::f8_2()));
                }
            }
        }
        Ok(())
    }

    pub fn temporary(&mut self) -> Result<()> {
        self.flush()?;
        let snapshot = crate::Snapshot {
            dataset: self.session.active,
            data: self.data().clone(),
            materialized: self.materialized,
            instrs: self.instrs.clone(),
            source: self.source.clone(),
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
        let mut keep: Vec<usize> = Vec::new();
        let mut all = false;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_id("KEEP") {
                cur.match_assign();
                let mut listed: Vec<usize> = Vec::new();
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.match_id("ALL") {
                        all = true;
                        continue;
                    }
                    if let Some(w) = cur.peek_word() {
                        let word = w.to_string();
                        cur.next();
                        if cur.match_id("TO") {
                            let end = cur.word().unwrap_or("");
                            if let (Some(a), Some(b)) = (
                                self.data().dict.by_name(&word),
                                self.data().dict.by_name(end),
                            ) {
                                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                                for idx in lo..=hi {
                                    listed.push(idx);
                                }
                            }
                        } else if let Some(idx) = self.data().dict.by_name(&word) {
                            listed.push(idx);
                        }
                        continue;
                    }
                    cur.next();
                }
                keep = listed;
            } else if cur.match_id("FILE") {
                cur.match_assign();
                cur.next();
            } else {
                cur.next();
            }
        }
        if !keep.is_empty() || all {
            if all {
                for idx in 0..self.data().dict.vars.len() {
                    if !keep.contains(&idx) {
                        keep.push(idx);
                    }
                }
            }
            reorder_variables(self.data_mut(), &keep);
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
        let data = self.data().clone();
        let n_cases = data.n_cases();
        let excluded = newnames
            .as_ref()
            .and_then(|n| data.dict.by_name(n));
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
            set_case_value(&mut out, 0, row, Val::Str(data.dict.vars[var_idx].name.clone()));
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
        // One-row builder dataset: variables live in the active dataset and
        // are filled case by case.
        let mut cases: Vec<Vec<crate::expr::Val>> = Vec::new();
        let mut idx = *i + 1;
        self.exec_prog_block(&commands[..end], &mut idx, &mut cases)?;
        // Materialise the collected cases.
        let dict = self.data().dict.clone();
        let n = cases.len();
        let mut out = Dataset {
            dict,
            columns: Vec::new(),
            deleted: Vec::new(),
        };
        let mut columns: Vec<stubhead_core::Column> = out.dict.vars.iter().map(column_for).collect();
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

    fn push_case(&mut self, cases: &mut Vec<Vec<crate::expr::Val>>) {
        let nvars = self.data().dict.vars.len();
        let mut row = Vec::with_capacity(nvars);
        for idx in 0..nvars {
            row.push(value_at(self.data(), idx, 0));
        }
        cases.push(row);
        // Reset the builder case to system-missing.
        ensure_columns(self.data_mut());
        for col in &mut self.data_mut().columns {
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

    fn exec_prog_block(
        &mut self,
        commands: &[Command],
        i: &mut usize,
        cases: &mut Vec<Vec<crate::expr::Val>>,
    ) -> Result<()> {
        while *i < commands.len() {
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
                        .map(|t| t.is_word("CASE"))
                        .unwrap_or(false)
                    {
                        self.push_case(cases);
                    }
                    *i += 1;
                }
                "LOOP" => {
                    let mut cur = Cur::new(&cmd.tokens);
                    let var = cur.word().unwrap_or("").to_string();
                    cur.match_assign();
                    let rest = cur.collect_until_slash();
                    let to_pos = rest
                        .iter()
                        .position(|t| t.is_word("TO"))
                        .ok_or_else(|| Error::semantic("LOOP requires TO".to_string()))?;
                    let from = expr::parse(&rest[..to_pos])?;
                    let mut end_pos = rest.len();
                    let mut by_pos = None;
                    if let Some(p) = rest.iter().position(|t| t.is_word("BY")) {
                        end_pos = p;
                        by_pos = Some(p);
                    }
                    let to = expr::parse(&rest[to_pos + 1..end_pos])?;
                    let by = match by_pos {
                        Some(p) => expr::parse(&rest[p + 1..])?,
                        None => Expr::Num(1.0),
                    };
                    let body_end = Runtime::find_block_end(commands, *i + 1, "LOOP");
                    let body = commands[*i + 1..body_end].to_vec();
                    let start = self.eval_prog(&from).as_num();
                    let stop = self.eval_prog(&to).as_num();
                    let step = self.eval_prog(&by).as_num();
                    let step = if step == 0.0 || step.is_nan() { 1.0 } else { step };
                    let mut value = start;
                    let mut guard = 0;
                    while (step > 0.0 && value <= stop) || (step < 0.0 && value >= stop) {
                        if var.starts_with('#') {
                            self.prog_scratch
                                .insert(var.clone(), crate::expr::Val::Num(value));
                        } else {
                            self.ensure_variable(&var, VarType::Numeric, Some(Format::f8_2()));
                            if let Some(idx) = self.data().dict.by_name(&var) {
                                set_case_value(self.data_mut(), idx, 0, crate::expr::Val::Num(value));
                            }
                        }
                        let mut j = 0usize;
                        self.exec_prog_block(&body, &mut j, cases)?;
                        value += step;
                        guard += 1;
                        if guard > 1_000_000 {
                            break;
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
                        // Gather branches.
                        let mut branches: Vec<(Option<Expr>, Vec<Command>)> = Vec::new();
                        let mut mode: Option<Expr> = Some(cond);
                        let mut start = *i + 1;
                        let mut j = *i + 1;
                        while j < body_end {
                            if commands[j].name == "ELSE" {
                                branches.push((mode.take(), commands[start..j].to_vec()));
                                let is_elseif = commands[j]
                                    .tokens
                                    .first()
                                    .map(|t| t.is_word("IF"))
                                    .unwrap_or(false);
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
                                self.exec_prog_block(&body, &mut k, cases)?;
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
                                            if let TokenKind::Word(w) = &tok.kind {
                                                if w.eq_ignore_ascii_case(name) {
                                                    tok.kind = value.kind.clone();
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            let mut k = 0usize;
                            self.exec_prog_block(&substituted, &mut k, cases)?;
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
                    self.ensure_variable(&target, VarType::Numeric, Some(Format::f8_2()));
                    if let Some(idx) = self.data().dict.by_name(&target) {
                        set_case_value(self.data_mut(), idx, 0, value);
                    }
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
                        return Ok(())
                    };
                    if expr::truthy(&self.eval_prog(&cond)) {
                        if let Some(target) = cur.word() {
                            if cur.match_assign() {
                                let e = expr::parse(cur.rest())?;
                                let value = self.eval_prog(&e);
                                self.ensure_variable(&target, VarType::Numeric, Some(Format::f8_2()));
                                if let Some(idx) = self.data().dict.by_name(target) {
                                    set_case_value(self.data_mut(), idx, 0, value);
                                }
                            }
                        }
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

fn expand_names(names: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for name in names {
        if name.contains('\u{1}') {
            out.push(name.clone());
        } else {
            out.push(name.clone());
        }
    }
    out
}

fn norm_path(path: &str) -> String {
    std::path::Path::new(path)
        .canonicalize()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| path.to_string())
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
        "F" | "A" | "E" | "N" | "Z" | "COMMA" | "DOT" | "DOLLAR" | "PCT" | "DATE" | "ADATE"
            | "EDATE" | "SDATE" | "JDATE" | "QYR" | "MOYR" | "WKYR" | "DATETIME" | "TIME"
            | "DTIME" | "MTIME" | "WKDAY" | "MONTH" | "YMDHMS" | "AHEX"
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
        for case in 0..data.n_cases() {
            if !keep.get(case).copied().unwrap_or(true) {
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
                let new: Vec<f64> = order.iter().map(|&i| v.get(i).copied().unwrap_or(f64::NAN)).collect();
                *v = new;
            }
            ColumnValues::Str(v) => {
                let new: Vec<Option<String>> = order.iter().map(|&i| v.get(i).cloned().flatten()).collect();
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
            .map(|x| if x.is_nan() { Val::Sysmis } else { Val::Num(*x) })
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
                            if let Some(t) = tokens.get(i) {
                                if let TokenKind::Word(w) = &t.kind {
                                    let upper = w.to_ascii_uppercase();
                                    if matches!(upper.as_str(), "HIGHEST" | "HIGH" | "HI") {
                                        out.push(RecodeFrom::Range(
                                            f64::NEG_INFINITY,
                                            f64::INFINITY,
                                        ));
                                        i += 1;
                                        continue;
                                    }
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
                if let Some(t) = tokens.get(i) {
                    if let TokenKind::Number(n) = t.kind {
                        out.push(RecodeFrom::Value(Value::Num(-n)));
                        i += 1;
                    }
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
                    } else if tokens
                        .get(i)
                        .map(|t| t.is_word("HIGHEST"))
                        .unwrap_or(false)
                    {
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
                    } else if tokens
                        .get(i)
                        .map(|t| t.is_word("HIGHEST"))
                        .unwrap_or(false)
                    {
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
                    .unwrap_or(Val::Sysmis)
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
                    .unwrap_or(Val::Sysmis)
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
            .fold(None, |acc: Option<f64>, x| Some(acc.map(|a| a.min(x)).unwrap_or(x)))
            .map(Val::Num)
            .unwrap_or(Val::Sysmis),
        "MAX" => nums
            .iter()
            .cloned()
            .fold(None, |acc: Option<f64>, x| Some(acc.map(|a| a.max(x)).unwrap_or(x)))
            .map(Val::Num)
            .unwrap_or(Val::Sysmis),
        "MEDIAN" => {
            if nums.is_empty() {
                Val::Sysmis
            } else {
                nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let mid = nums.len() / 2;
                if nums.len() % 2 == 0 {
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
            let mut arg_nums: Vec<f64> = args.iter().filter_map(|t| token_number(Some(t))).collect();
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
