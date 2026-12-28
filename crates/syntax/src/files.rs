//! `GET`, `GET DATA`, `IMPORT`, `SAVE` and `EXPORT`.
//!
//! `GET DATA /TYPE=XLSX` is read by [`crate::excel`].
//!
//! `/KEEP`, `/DROP`, `/RENAME` and `/MAP` follow PSPP's `trim.c`; `GET DATA
//! /TYPE=TXT` follows `get-data.c` (the oracle is `get-data-txt.at`).
//!
//! Until 26 Dec 2026 `GET FILE` ignored its subcommands. `GET DATA` of a type
//! we could not read (Excel, databases), `GET TRANSLATE` and `GET STATA` did
//! nothing at all, so the rest of the job ran on whatever data was open.
//! `SAVE TRANSLATE /TYPE=CSV` (now in [`crate::translate`]) wrote an SPSS file under the .csv name. All of
//! it exited 0. A file command now does what it says or stops.

use stubhead_core::{
    ColumnValues, Command, Dataset, Dictionary, Error, Format, Measure, Result, TokenKind, VarType,
    Variable,
};

use crate::commands::{
    Cur, default_input_width, output_format_from_input, parse_format_word, parse_var_list,
    var_type_public,
};
use crate::encoding::TextEncoding;
use crate::excel::ExcelOptions;
use crate::impls::{
    column_for, encoding_name, is_date_format, keep_variables, norm_path, parse_rename_pairs,
    prune_mrsets, rename_variables,
};
use crate::{
    Delimited, Fixed, FixedField, Reader, Runtime, Source, remove_variables, retain_cases,
};

pub(crate) fn fail<T>(name: &str, msg: impl std::fmt::Display) -> Result<T> {
    Err(Error::semantic(format!("{name}: {msg}")))
}

/// Nothing may follow a finished subcommand except the next one.
pub(crate) fn end_of_subcommand(cur: &Cur, name: &str) -> Result<()> {
    if cur.at_end() || cur.peek_punct('/') {
        Ok(())
    } else {
        fail(name, "Syntax error expecting `/' or end of command.")
    }
}

pub(crate) fn unknown_subcommand<T>(cur: &Cur, name: &str, expected: &str) -> Result<T> {
    match cur.peek_word() {
        Some(w) => fail(
            name,
            format!("Syntax error at `{w}': expecting {expected}."),
        ),
        None => fail(name, format!("Syntax error expecting {expected}.")),
    }
}

/// A whole number of at least `min`.
fn integer(cur: &mut Cur, name: &str, what: &str, min: usize) -> Result<usize> {
    match cur.number() {
        Some(n) if n >= min as f64 && n.fract() == 0.0 && n <= f64::from(i32::MAX) => {
            Ok(n as usize)
        }
        _ => fail(
            name,
            format!("Syntax error expecting an integer of at least {min} for {what}."),
        ),
    }
}

/// `YES` or `NO`, for the switches the SPSS Text Wizard pastes.
fn yes_no(cur: &mut Cur, name: &str) -> Result<bool> {
    cur.match_assign();
    if cur.match_kw("YES") {
        Ok(true)
    } else if cur.match_id("NO") {
        Ok(false)
    } else {
        fail(name, "Syntax error expecting YES or NO.")
    }
}

/// `IGNORE=YES` or `IGNORE=NO`.
fn ignore(cur: &mut Cur) -> Result<bool> {
    if !cur.match_kw("IGNORE") {
        return fail("GET DATA", "Syntax error expecting IGNORE.");
    }
    yes_no(cur, "GET DATA")
}

/// `PERCENTAGE=95.0` on `/DATATYPEMIN`: above 50 and up to 100.
fn type_percent(cur: &mut Cur) -> Result<f64> {
    cur.match_assign();
    cur.match_kw("PERCENTAGE");
    cur.match_assign();
    match cur.number() {
        Some(p) if p > 50.0 && p <= 100.0 => Ok(p),
        _ => fail(
            "GET DATA",
            "Syntax error expecting DATATYPEMIN PERCENTAGE= a number above 50 and up to 100.",
        ),
    }
}

/// A variable `GET DATA /TYPE=TXT` reads.
struct TextVar {
    name: String,
    input: Format,
    output: Format,
    /// The format is to be worked out from the data.
    auto: bool,
    /// Bytes, for a string wider than a format can say.
    width: Option<u32>,
}

impl TextVar {
    fn new(name: &str, input: Format, output: Format) -> Self {
        TextVar {
            name: name.to_string(),
            input,
            output,
            auto: false,
            width: None,
        }
    }

    fn auto(name: &str) -> Self {
        TextVar {
            auto: true,
            ..TextVar::new(name, Format::a(255), Format::a(255))
        }
    }
}

impl Runtime<'_> {
    /// `/KEEP`, `/DROP`, `/RENAME` or `/MAP` at the cursor, applied to `data`
    /// in the order given. False if the cursor is at none of them.
    fn trim_dataset(
        &mut self,
        data: &mut Dataset,
        cur: &mut Cur,
        name: &str,
        line: u32,
    ) -> Result<bool> {
        let named = |e: Error| Error::semantic(format!("{name}: {e}"));
        if cur.match_kw("RENAME") {
            cur.match_assign();
            let pairs = parse_rename_pairs(data, cur).map_err(named)?;
            if pairs.is_empty() {
                return fail(name, "Syntax error expecting names on RENAME.");
            }
            rename_variables(data, &pairs).map_err(named)?;
        } else if cur.match_kw("KEEP") {
            cur.match_assign();
            let listed = parse_var_list(data, cur, false).map_err(named)?;
            if listed.is_empty() {
                return fail(name, "Syntax error expecting variable name.");
            }
            keep_variables(data, &listed);
        } else if cur.match_kw("DROP") {
            cur.match_assign();
            let listed = parse_var_list(data, cur, false).map_err(named)?;
            if listed.is_empty() {
                return fail(name, "Syntax error expecting variable name.");
            }
            if listed.len() == data.dict.vars.len() {
                return fail(name, "Cannot DROP all variables from dictionary.");
            }
            crate::ensure_columns(data);
            remove_variables(data, &listed);
            prune_mrsets(data);
        } else if cur.match_kw("MAP") {
            self.emit_diag(
                line,
                "warning",
                &format!("{name}: MAP is not supported yet and was ignored."),
            );
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// `GET FILE`, `IMPORT` and, through [`Self::get_data`], `GET DATA`.
    pub fn get(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        let import = cmd.name == "IMPORT";
        if !import && cur.match_id("DATA") {
            return self.get_data(cmd, &mut cur);
        }
        let name = if import { "IMPORT" } else { "GET" };
        cur.match_punct('/');
        if !cur.match_kw("FILE") && !matches!(cur.peek().map(|t| &t.kind), Some(TokenKind::Str(_)))
        {
            return match cur.peek_word().map(str::to_ascii_uppercase) {
                Some(w) if !import => fail(
                    name,
                    format!(
                        "GET {w} is not supported. GET FILE reads .sav, .zsav and .por files, and GET DATA /TYPE=TXT or /TYPE=ODS reads text and .ods files."
                    ),
                ),
                _ => fail(name, "Syntax error expecting FILE."),
            };
        }
        cur.match_assign();
        let path = match cur.string() {
            Some(s) => s.to_string(),
            None => match cur.word() {
                Some(w) => w.to_string(),
                None => return fail(name, "Syntax error expecting a file name or handle."),
            },
        };
        let path = self.handle_path(&path);
        let mut dataset = if let Some(saved) = self.saved.get(&path) {
            saved.clone()
        } else if let Some(saved) = self.saved.get(&norm_path(&path)) {
            saved.clone()
        } else {
            crate::fsio::read_sav(self.session, &path)?
        };
        end_of_subcommand(&cur, name)?;
        while cur.match_punct('/') {
            if self.trim_dataset(&mut dataset, &mut cur, name, cmd.line)? {
                // Done.
            } else if import && cur.match_kw("TYPE") {
                // Communication and tape files hold the same data.
                cur.match_assign();
                if !cur.match_kw("COMM") && !cur.match_kw("TAPE") {
                    return fail(name, "Syntax error expecting COMM or TAPE.");
                }
            } else if !import && cur.match_kw("PASSWORD") {
                return fail(name, "PASSWORD (encrypted system files) is not supported.");
            } else if !import && cur.match_kw("ENCODING") {
                // The file says which encoding it is in, and that one is used.
                cur.match_assign();
                if cur.string().is_none() {
                    return fail(name, "Syntax error expecting string.");
                }
            } else {
                return unknown_subcommand(&cur, name, "MAP, DROP, KEEP or RENAME");
            }
            end_of_subcommand(&cur, name)?;
        }
        self.install_loaded(dataset)
    }

    /// Make a dataset that has been read in full the active one.
    fn install_loaded(&mut self, dataset: Dataset) -> Result<()> {
        self.leave_named_dataset()?;
        let active = self.session.active;
        self.session.datasets[active].1 = dataset;
        self.source = Source::Loaded;
        self.materialized = true;
        self.has_data_source = true;
        self.instrs.clear();
        Ok(())
    }

    fn get_data(&mut self, cmd: &Command, cur: &mut Cur) -> Result<()> {
        const NAME: &str = "GET DATA";
        cur.match_punct('/');
        if !cur.match_kw("TYPE") {
            return unknown_subcommand(cur, NAME, "TYPE");
        }
        cur.match_assign();
        let kind = match cur.word() {
            Some(w) => w.to_ascii_uppercase(),
            None => return fail(NAME, "Syntax error expecting XLSX, XLSM, TXT or ODS."),
        };
        end_of_subcommand(cur, NAME)?;
        let excel = matches!(kind.as_str(), "XLSX" | "XLSM");
        if kind == "XLS" {
            return fail(
                NAME,
                "/TYPE=XLS (Excel 97-2003) is not supported. Save the workbook as .xlsx and read it with /TYPE=XLSX.",
            );
        }
        if !excel && kind != "TXT" && kind != "ODS" {
            return fail(
                NAME,
                format!("/TYPE={kind} is not supported. Expecting XLSX, XLSM, TXT or ODS."),
            );
        }
        cur.match_punct('/');
        if !cur.match_kw("FILE") {
            return unknown_subcommand(cur, NAME, "FILE");
        }
        cur.match_assign();
        let file = match cur.string() {
            Some(s) => s.to_string(),
            None => match cur.word() {
                Some(w) => w.to_string(),
                None => return fail(NAME, "Syntax error expecting a file name or handle."),
            },
        };
        end_of_subcommand(cur, NAME)?;
        if excel || kind == "ODS" {
            self.get_sheet(cmd, cur, &file, excel)
        } else {
            self.get_txt(cmd, cur, file)
        }
    }

    /// `/TYPE=XLSX`, `XLSM` and `ODS`.
    fn get_sheet(&mut self, cmd: &Command, cur: &mut Cur, file: &str, excel: bool) -> Result<()> {
        const NAME: &str = "GET DATA";
        let mut opts = ExcelOptions {
            path: self.handle_path(file),
            sheet_index: None,
            sheet_name: None,
            cell_range: None,
            readnames: true,
            type_percent: None,
            ignore_hidden: false,
            trim_leading: false,
            trim_trailing: false,
            max_width: None,
        };
        while cur.match_punct('/') {
            if cur.match_kw("SHEET") {
                cur.match_assign();
                if cur.match_kw("NAME") {
                    cur.match_assign();
                    opts.sheet_name = match cur.string() {
                        Some(s) => Some(s.to_string()),
                        None => match cur.word() {
                            Some(w) => Some(w.to_string()),
                            None => return fail(NAME, "Syntax error expecting string."),
                        },
                    };
                    opts.sheet_index = None;
                } else if cur.match_kw("INDEX") {
                    cur.match_assign();
                    opts.sheet_index = Some(integer(cur, NAME, "INDEX", 1)?);
                    opts.sheet_name = None;
                } else {
                    return fail(NAME, "Syntax error expecting NAME or INDEX.");
                }
            } else if cur.match_kw("CELLRANGE") {
                cur.match_assign();
                if cur.match_kw("FULL") {
                    opts.cell_range = None;
                } else if cur.match_kw("RANGE") {
                    cur.match_assign();
                    let range = cur.string().and_then(crate::spreadsheet::parse_cell_range);
                    if range.is_none() {
                        return fail(NAME, "Syntax error expecting a range such as 'A1:D20'.");
                    }
                    opts.cell_range = range;
                } else {
                    return fail(NAME, "Syntax error expecting FULL or RANGE.");
                }
            } else if cur.match_kw("READNAMES") {
                cur.match_assign();
                opts.readnames = if cur.match_id("ON") {
                    true
                } else if cur.match_kw("OFF") {
                    false
                } else {
                    return fail(NAME, "Syntax error expecting ON or OFF.");
                };
            } else if cur.match_kw("ASSUMEDSTRWIDTH") {
                cur.match_assign();
                opts.max_width = Some(integer(cur, NAME, "ASSUMEDSTRWIDTH", 1)?);
                if !excel {
                    self.emit_diag(
                        cmd.line,
                        "warning",
                        "GET DATA: ASSUMEDSTRWIDTH was ignored. String widths come from the data.",
                    );
                }
            } else if excel && cur.match_kw("DATATYPEMIN") {
                opts.type_percent = Some(type_percent(cur)?);
            } else if excel && cur.match_kw("HIDDEN") {
                opts.ignore_hidden = ignore(cur)?;
            } else if excel && cur.match_kw("LEADINGSPACES") {
                opts.trim_leading = ignore(cur)?;
            } else if excel && cur.match_kw("TRAILINGSPACES") {
                opts.trim_trailing = ignore(cur)?;
            } else {
                return unknown_subcommand(
                    cur,
                    NAME,
                    if excel {
                        "SHEET, CELLRANGE, READNAMES, DATATYPEMIN, HIDDEN, LEADINGSPACES, TRAILINGSPACES or ASSUMEDSTRWIDTH"
                    } else {
                        "ASSUMEDSTRWIDTH, SHEET, CELLRANGE, or READNAMES"
                    },
                );
            }
            end_of_subcommand(cur, NAME)?;
        }
        let bytes = crate::fsio::read_bytes(self.session, &opts.path)?;
        let (dataset, warnings) = if excel {
            crate::excel::read_xlsx(&opts, &bytes)?
        } else {
            let opts = crate::spreadsheet::SpreadsheetOptions {
                path: opts.path,
                sheet_index: opts.sheet_index,
                sheet_name: opts.sheet_name,
                cell_range: opts.cell_range,
                readnames: opts.readnames,
            };
            crate::spreadsheet::read_ods(&opts, &bytes)?
        };
        self.install_loaded(dataset)?;
        self.pending_warnings = warnings;
        Ok(())
    }

    fn get_txt(&mut self, cmd: &Command, cur: &mut Cur, file: String) -> Result<()> {
        const NAME: &str = "GET DATA";
        // `Some(true)` once a subcommand has settled on /ARRANGEMENT=FIXED.
        let mut fixed: Option<bool> = None;
        let mut arrange = |want: bool| {
            if *fixed.get_or_insert(want) == want {
                Ok(want)
            } else {
                fail(
                    NAME,
                    "FIXED and DELIMITED arrangements are mutually exclusive.",
                )
            }
        };
        let mut is_fixed = false;
        let mut encoding = None;
        let mut skip = 0;
        let mut records = 1;
        let mut delim = Delimited {
            span: false,
            get_data: true,
            ..Delimited::default()
        };
        let mut vars: Vec<TextVar> = Vec::new();
        let mut percent = 95.0;
        let mut fields: Vec<FixedField> = Vec::new();
        while cur.match_punct('/') {
            if cur.match_kw("ENCODING") {
                encoding = Some(encoding_name(cur, NAME)?);
            } else if cur.match_kw("ARRANGEMENT") {
                cur.match_assign();
                is_fixed = if cur.match_kw("FIXED") {
                    arrange(true)?
                } else if cur.match_kw("DELIMITED") {
                    arrange(false)?
                } else {
                    return fail(NAME, "Syntax error expecting FIXED or DELIMITED.");
                };
            } else if cur.match_kw("FIRSTCASE") {
                cur.match_assign();
                skip = integer(cur, NAME, "FIRSTCASE", 1)? - 1;
            } else if cur.match_kw("DELCASE") {
                arrange(false)?;
                cur.match_assign();
                if cur.match_kw("LINE") {
                    delim.span = false;
                } else if cur.match_kw("VARIABLES") {
                    // The count is redundant: a case has as many values as
                    // /VARIABLES lists.
                    integer(cur, NAME, "DELCASE", 1)?;
                    delim.span = true;
                } else {
                    return fail(NAME, "Syntax error expecting LINE or VARIABLES.");
                }
            } else if cur.match_kw("FIXCASE") {
                is_fixed = arrange(true)?;
                cur.match_assign();
                records = integer(cur, NAME, "FIXCASE", 1)?;
            } else if cur.match_kw("IMPORTCASES") || cur.match_kw("IMPORTCASE") {
                while !cur.at_end() && !cur.peek_punct('/') {
                    cur.next();
                }
                self.warn_importcases(cmd);
            } else if cur.match_kw("DELIMITERS") {
                arrange(false)?;
                cur.match_assign();
                let Some(mut s) = cur.string() else {
                    return fail(NAME, "Syntax error expecting string.");
                };
                // `\t` and `\\` count only at the start, in this order.
                delim.hard.clear();
                delim.soft.clear();
                if let Some(rest) = s.strip_prefix("\\t") {
                    delim.hard.push('\t');
                    s = rest;
                }
                if let Some(rest) = s.strip_prefix("\\\\") {
                    delim.hard.push('\\');
                    s = rest;
                }
                for c in s.chars() {
                    if c == ' ' {
                        delim.soft = " ".to_string();
                    } else {
                        delim.hard.push(c);
                    }
                }
            } else if cur.match_kw("QUALIFIERS") || cur.match_kw("QUALIFIER") {
                arrange(false)?;
                cur.match_assign();
                match cur.string() {
                    Some(s) => delim.quotes = s.to_string(),
                    None => return fail(NAME, "Syntax error expecting string."),
                }
            } else if cur.match_kw("LEADINGSPACES") || cur.match_kw("TRAILINGSPACES") {
                if !cur.match_kw("IGNORE") {
                    return fail(NAME, "Syntax error expecting IGNORE.");
                }
                if !yes_no(cur, NAME)? {
                    return fail(NAME, "Keeping the spaces around values is not supported.");
                }
            } else if cur.match_kw("MULTILINE") {
                if yes_no(cur, NAME)? {
                    return fail(NAME, "MULTILINE=YES is not supported.");
                }
            } else if cur.match_kw("DATATYPEMIN") {
                percent = type_percent(cur)?;
            } else if cur.match_kw("MAP") {
                self.emit_diag(
                    cmd.line,
                    "warning",
                    "GET DATA: MAP is not supported yet and was ignored.",
                );
            } else if cur.match_kw("VARIABLES") {
                cur.match_assign();
                if is_fixed {
                    fields = fixed_fields(cur, records, &mut vars)?;
                } else {
                    delimited_fields(cur, &mut vars)?;
                }
            } else {
                return unknown_subcommand(cur, NAME, "VARIABLES");
            }
            end_of_subcommand(cur, NAME)?;
        }
        if vars.is_empty() {
            return fail(NAME, "Syntax error expecting VARIABLES.");
        }

        delim.skip = skip;
        delim.nvars = vars.len();
        let reader = if is_fixed {
            Reader::Fixed(Fixed {
                fields,
                skip,
                records,
            })
        } else {
            Reader::Delimited(delim)
        };
        let mut reader = self.settle_auto(cmd, &file, encoding, &mut vars, reader, percent)?;
        if let Reader::Delimited(delim) = &mut reader {
            delim.inputs = vars.iter().map(|v| v.input).collect();
        }

        let mut dict = Dictionary::default();
        let mut columns = Vec::new();
        for v in &vars {
            if dict.by_name(&v.name).is_some() {
                return fail(NAME, format!("{} is a duplicate variable name.", v.name));
            }
            let var_type = v
                .width
                .map_or_else(|| var_type_public(v.input), VarType::String);
            let mut var = Variable::new(v.name.clone(), var_type);
            var.print_format = v.output;
            var.write_format = v.output;
            match var.var_type {
                VarType::Numeric if is_date_format(&v.input) => var.measure = Measure::Nominal,
                VarType::Numeric => var.measure = Measure::Unknown,
                VarType::String(_) => {
                    var.measure = Measure::Nominal;
                    var.alignment = stubhead_core::Alignment::Left;
                }
            }
            columns.push(column_for(&var));
            dict.vars.push(var);
        }
        self.install_dataset(dict, columns)?;
        self.last_reader = Some(reader);
        let from_file = !file.eq_ignore_ascii_case("INLINE");
        self.set_source(from_file.then_some(file), encoding);
        Ok(())
    }

    /// Give every `AUTO` variable a format, by reading the file once as text.
    fn settle_auto(
        &mut self,
        cmd: &Command,
        file: &str,
        encoding: Option<TextEncoding>,
        vars: &mut [TextVar],
        mut reader: Reader,
        percent: f64,
    ) -> Result<Reader> {
        const NAME: &str = "GET DATA";
        if !vars.iter().any(|v| v.auto) {
            return Ok(reader);
        }
        if file.eq_ignore_ascii_case("INLINE") {
            return fail(
                NAME,
                "AUTO needs a file. Give the variables of inline data a format.",
            );
        }
        let path = self.handle_path(file);
        let from_handle = self.handles.get(&file.to_ascii_uppercase());
        let encoding = encoding.or(from_handle.and_then(|h| h.encoding));
        let bytes = crate::fsio::read_bytes(self.session, &path)?;
        let (text, _) = crate::encoding::decode(&bytes, encoding, &path)?;
        let mut raw = Dataset::default();
        for v in vars.iter() {
            let var = Variable::new(v.name.clone(), VarType::String(32_767));
            raw.columns.push(column_for(&var));
            raw.dict.vars.push(var);
        }
        // The real read, with these formats, repeats any warning from this one.
        crate::read_records(
            &mut raw,
            &reader,
            &crate::text_lines(&text),
            self.decimal,
            file,
            1,
            false,
            &mut Vec::new(),
        )?;
        for (v, column) in vars.iter_mut().zip(&raw.columns) {
            let (true, ColumnValues::Str(values)) = (v.auto, &column.values) else {
                continue;
            };
            let values: Vec<&str> = values.iter().map(|s| s.as_deref().unwrap_or("")).collect();
            let chosen = crate::auto_format::choose(&v.name, &values, percent, self.decimal);
            v.input = chosen.format;
            v.output = chosen.format;
            if chosen.format.is_string() {
                v.width = Some(chosen.width);
            }
            if let Reader::Fixed(fixed) = &mut reader {
                for field in fixed.fields.iter_mut().filter(|f| f.name == v.name) {
                    field.format = Format::new(chosen.format.kind, field.format.width, 0);
                }
            }
            if let Some(note) = chosen.note {
                self.emit_diag(cmd.line, "warning", &format!("{NAME}: {note}"));
            }
        }
        Ok(reader)
    }

    fn warn_importcases(&mut self, cmd: &Command) {
        const MSG: &str = "GET DATA: Ignoring obsolete IMPORTCASES subcommand.  (N OF CASES or SAMPLE may be used to substitute.).";
        let span = self
            .source_lines
            .get(cmd.line.saturating_sub(1) as usize)
            .and_then(|line| {
                let pos = line.to_ascii_lowercase().find("importcase")?;
                let rest = &line[pos..];
                let end = rest
                    .find('/')
                    .or_else(|| rest.find('.'))
                    .unwrap_or(rest.len());
                Some((pos + 1, pos + rest[..end].trim_end().len().max(1)))
            });
        match span {
            Some((from, to)) => self.emit_diag_span(cmd.line, from, to, "warning", MSG),
            None => self.emit_diag(cmd.line, "warning", MSG),
        }
    }

    /// `EXPORT` / `XEXPORT`: write the active dataset to a portable file.
    pub fn export_por(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let name = cmd.name.as_str();
        let mut cur = Cur::new(&cmd.tokens);
        let mut to_save = self.data().clone();
        let mut path: Option<String> = None;
        let mut delete_unselected = false;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_kw("OUTFILE") || cur.match_kw("FILE") {
                path = Some(self.output_path(&mut cur, name)?);
            } else if cur.match_kw("TYPE") {
                cur.match_assign();
                if !cur.match_kw("COMM") && !cur.match_kw("TAPE") {
                    return fail(name, "Syntax error expecting COMM or TAPE.");
                }
            } else if cur.match_kw("DIGITS") {
                cur.match_assign();
                integer(&mut cur, name, "DIGITS", 1)?;
                self.emit_diag(
                    cmd.line,
                    "warning",
                    &format!("{name}: DIGITS was ignored. Numbers are written in full."),
                );
            } else if let Some(delete) = unselected(&mut cur, name)? {
                delete_unselected = delete;
            } else if !self.trim_dataset(&mut to_save, &mut cur, name, cmd.line)? {
                return unknown_subcommand(
                    &cur,
                    name,
                    "OUTFILE, TYPE, DIGITS, UNSELECTED, KEEP, DROP, RENAME or MAP",
                );
            }
            end_of_subcommand(&cur, name)?;
        }
        let Some(path) = path else {
            return fail(name, "Required subcommand OUTFILE was not specified.");
        };
        if delete_unselected && self.data().dict.filter.is_some() {
            let keep = self.case_keep(self.data().dict.filter);
            retain_cases(&mut to_save, &keep);
        }
        crate::fsio::write_por(self.session, &path, &to_save)?;
        self.remember_saved(path, to_save);
        Ok(())
    }

    /// `='file'` or `=handle` on `OUTFILE`.
    pub(crate) fn output_path(&self, cur: &mut Cur, name: &str) -> Result<String> {
        cur.match_assign();
        match cur.string() {
            Some(s) => Ok(s.to_string()),
            None => match cur.word() {
                Some(w) => Ok(self.handle_path(w)),
                None => fail(name, "Syntax error expecting a file name or handle."),
            },
        }
    }

    /// A later `GET` in the same run reads this copy.
    fn remember_saved(&mut self, path: String, data: Dataset) {
        self.saved.insert(norm_path(&path), data.clone());
        self.saved.insert(path, data);
    }

    /// `SAVE` / `XSAVE`: write the active dataset to an SPSS system file.
    ///
    /// `/RENAME`, `/KEEP`, `/DROP` and `/UNSELECTED=DELETE` shape only the file
    /// being written; the active dataset is left as it was, as in SPSS.
    /// Subcommands apply in the order given, so a `/KEEP` after `/RENAME` uses
    /// the new names. The write goes through [`crate::fsio`], so the session's
    /// file policy (hosted runs, unlicensed release builds) refuses it before a
    /// byte is written.
    pub fn save(&mut self, cmd: &Command) -> Result<()> {
        let name = cmd.name.as_str();
        let mut cur = Cur::new(&cmd.tokens);
        if cur.match_kw("TRANSLATE") {
            return self.save_translate(cmd, &mut cur);
        }
        self.flush()?;
        let mut to_save = self.data().clone();
        let mut path: Option<String> = None;
        let mut version = 3;
        let mut compression: Option<crate::fsio::Compression> = None;
        let mut delete_unselected = false;
        while !cur.at_end() {
            cur.match_punct('/');
            if cur.match_kw("OUTFILE") || cur.match_kw("FILE") {
                path = Some(self.output_path(&mut cur, name)?);
            } else if cur.match_kw("VERSION") {
                cur.match_assign();
                version = integer(&mut cur, name, "VERSION", 1)?;
            } else if let Some(delete) = unselected(&mut cur, name)? {
                delete_unselected = delete;
            } else if cur.match_kw("COMPRESSED") {
                compression = Some(crate::fsio::Compression::Bytecode);
            } else if cur.match_kw("UNCOMPRESSED") {
                compression = Some(crate::fsio::Compression::None);
            } else if cur.match_kw("ZCOMPRESSED") {
                compression = Some(crate::fsio::Compression::Zlib);
            } else if cur.match_kw("PERMISSIONS") {
                cur.match_assign();
                if cur.match_kw("READONLY") {
                    self.emit_diag(
                        cmd.line,
                        "warning",
                        &format!(
                            "{name}: PERMISSIONS=READONLY is not supported yet and was ignored."
                        ),
                    );
                } else if !cur.match_kw("WRITEABLE") {
                    return fail(name, "Syntax error expecting READONLY or WRITEABLE.");
                }
            } else if cur.match_kw("NAMES") {
                self.emit_diag(
                    cmd.line,
                    "warning",
                    &format!("{name}: NAMES is not supported yet and was ignored."),
                );
            } else if cur.match_kw("PASSWORD") {
                return fail(
                    name,
                    "PASSWORD (encrypted system files) is not supported; the file was not written",
                );
            } else if !self.trim_dataset(&mut to_save, &mut cur, name, cmd.line)? {
                return unknown_subcommand(
                    &cur,
                    name,
                    "OUTFILE, UNSELECTED, KEEP, DROP, RENAME, MAP, COMPRESSED, UNCOMPRESSED, ZCOMPRESSED, PERMISSIONS or VERSION",
                );
            }
            end_of_subcommand(&cur, name)?;
        }
        let path =
            path.ok_or_else(|| Error::semantic(format!("{name} requires OUTFILE='file.sav'")))?;
        if delete_unselected && self.data().dict.filter.is_some() {
            let keep = self.case_keep(self.data().dict.filter);
            retain_cases(&mut to_save, &keep);
        }
        if version == 2 {
            shorten_names(&mut to_save);
        }
        let compression = compression.unwrap_or_else(|| crate::fsio::default_compression(&path));
        crate::fsio::write_system_file(self.session, &path, &to_save, compression)?;
        self.remember_saved(path, to_save);
        Ok(())
    }
}

/// `/UNSELECTED=RETAIN|DELETE`: whether filtered-out cases are left out.
pub(crate) fn unselected(cur: &mut Cur, name: &str) -> Result<Option<bool>> {
    if !cur.match_kw("UNSELECTED") {
        return Ok(None);
    }
    cur.match_assign();
    if cur.match_kw("DELETE") {
        Ok(Some(true))
    } else if cur.match_kw("RETAIN") {
        Ok(Some(false))
    } else {
        fail(name, "Syntax error expecting RETAIN or DELETE.")
    }
}

/// SPSS v2 files hold 8-byte names (lower case, with `_a`, `_b`, … to tell
/// two apart).
fn shorten_names(data: &mut Dataset) {
    let mut used: Vec<String> = Vec::new();
    for var in &mut data.dict.vars {
        let base: String = var.name.to_ascii_lowercase().chars().take(8).collect();
        let short = if !used.contains(&base) {
            base
        } else {
            let prefix: String = var.name.to_ascii_lowercase().chars().take(6).collect();
            (b'a'..=b'z')
                .map(|ch| format!("{prefix}_{}", ch as char))
                .find(|cand| !used.contains(cand))
                .unwrap_or(base)
        };
        used.push(short.clone());
        var.name = short;
    }
}

/// `name format` pairs, up to the next subcommand.
fn delimited_fields(cur: &mut Cur, vars: &mut Vec<TextVar>) -> Result<()> {
    while !cur.at_end() && !cur.peek_punct('/') {
        let Some(name) = cur.word() else {
            return fail("GET DATA", "Syntax error expecting variable name.");
        };
        let Some(spec) = cur.word() else {
            return fail(
                "GET DATA",
                format!("Syntax error expecting a format after {name}, such as F8.2 or A20."),
            );
        };
        if spec.eq_ignore_ascii_case("AUTO") {
            vars.push(TextVar::auto(name));
            continue;
        }
        let mut input = parse_format_word(spec)
            .map_err(|e| Error::semantic(format!("GET DATA: {name}: {e}")))?;
        if input.width == 0 {
            input.width = default_input_width(input.kind);
        }
        vars.push(TextVar::new(name, input, output_format_from_input(input)));
    }
    Ok(())
}

/// `[/record] name first-last format`. Columns count from 0, unlike `DATA
/// LIST`. A `/` that isn't followed by a number starts the next subcommand.
fn fixed_fields(cur: &mut Cur, records: usize, vars: &mut Vec<TextVar>) -> Result<Vec<FixedField>> {
    const NAME: &str = "GET DATA";
    let mut fields = Vec::new();
    let mut record = 1;
    loop {
        let at = cur.save();
        if cur.match_punct('/') {
            if !matches!(cur.peek().map(|t| &t.kind), Some(TokenKind::Number(_))) {
                cur.restore(at);
                break;
            }
            let n = integer(cur, NAME, "the record number", record)?;
            if n > records {
                return fail(
                    NAME,
                    format!("Record {n} is past the {records} a case has (FIXCASE)."),
                );
            }
            record = n;
            continue;
        }
        if cur.at_end() {
            break;
        }
        let Some(name) = cur.word() else {
            return fail(NAME, "Syntax error expecting variable name.");
        };
        let columns = cur.number().and_then(|first| {
            let last = if cur.match_punct('-') {
                cur.number()?
            } else {
                match cur.peek().map(|t| &t.kind) {
                    // `0-7` can arrive as 0 and -7.
                    Some(TokenKind::Number(n)) if *n < 0.0 => -cur.number()?,
                    _ => first,
                }
            };
            (first >= 0.0 && last >= first && first.fract() == 0.0 && last.fract() == 0.0)
                .then_some((first as usize, last as usize))
        });
        let Some((first, last)) = columns else {
            return fail(
                NAME,
                format!("Syntax error expecting columns such as 0-7 after {name}."),
            );
        };
        let Some(spec) = cur.word() else {
            return fail(
                NAME,
                format!("Syntax error expecting a format after the columns of {name}."),
            );
        };
        let auto = spec.eq_ignore_ascii_case("AUTO");
        let given = if auto {
            Format::a(0)
        } else {
            parse_format_word(spec).map_err(|e| Error::semantic(format!("{NAME}: {name}: {e}")))?
        };
        let width = last - first + 1;
        let Ok(input_width) = u8::try_from(width) else {
            return fail(
                NAME,
                format!("{name} is {width} columns wide. Fixed fields can be up to 255."),
            );
        };
        // The columns set the input width; the format's own width and
        // decimals are for display.
        let input = Format::new(given.kind, input_width, 0);
        let output = if given.width == 0 || input.is_string() {
            output_format_from_input(input)
        } else {
            given
        };
        vars.push(if auto {
            TextVar::auto(name)
        } else {
            TextVar::new(name, input, output)
        });
        fields.push(FixedField {
            name: name.to_string(),
            record,
            column: first + 1,
            width,
            format: input,
        });
    }
    Ok(fields)
}
