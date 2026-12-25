//! `MATCH FILES`, `ADD FILES`, `UPDATE` and the `DATASET` commands.
//!
//! The merge commands follow PSPP's `combine-files.c` (the oracle is
//! `match-files.at`, `add-files.at` and `update.at`), with SPSS's own checks
//! on top: a file that is not sorted on the BY variables and a `TABLE` with
//! two cases for one key stop the command, where PSPP goes on and leaves out
//! or picks matches without saying so.
//!
//! Until 25 Dec 2026 `ADD FILES` and `UPDATE` did nothing at all, `/TABLE`
//! was treated as `/FILE` (every lookup row nobody matched became a case),
//! `/DROP`, `/RENAME`, `/IN`, `/FIRST` and `/LAST` were skipped, named
//! datasets could not be merged, and `DATASET ACTIVATE` overwrote the dataset
//! that was active. None of it gave an error.

use std::cmp::Ordering;

use stubhead_core::{
    Cell as OutCell, ColumnValues, Command, Dataset, Error, Format, FormatKind, OutputItem, Result,
    Table, VarType, Variable,
};

use crate::aggregate::{Cell, cell, key_cmp};
use crate::commands::{Cur, parse_var_list};
use crate::impls::{
    keep_variables, norm_path, parse_rename_pairs, prune_mrsets, rename_variables, reorder_cases,
};
use crate::{Runtime, Source, ensure_columns, remove_variables};

/// The name of a dataset nobody has named. `$` cannot start a dataset name.
const UNNAMED: &str = "$DATASET1";

fn is_unnamed(name: &str) -> bool {
    name.starts_with('$')
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Add,
    Match,
    Update,
}

struct Input {
    /// How messages name the file: `*`, `` `x.sav' `` or a dataset name.
    label: String,
    data: Dataset,
    table: bool,
    in_var: Option<String>,
    sort: bool,
    /// BY variables, as columns of `data`.
    by: Vec<usize>,
    /// Column of `data` for each merged variable.
    source: Vec<Option<usize>>,
}

/// One output case: the input rows it is made of, in the order their values
/// are applied (a later one wins), and whether missing values are applied.
struct OutCase {
    parts: Vec<(usize, usize, bool)>,
}

impl Input {
    fn n(&self) -> usize {
        self.data.n_cases()
    }

    fn key(&self, case: usize) -> Vec<Cell> {
        self.by.iter().map(|&i| cell(&self.data, i, case)).collect()
    }
}

fn cmp_keys(a: &[Cell], b: &[Cell], desc: &[bool]) -> Ordering {
    for ((x, y), d) in a.iter().zip(b).zip(desc) {
        let o = key_cmp(x, y);
        if o.is_ne() {
            return if *d { o.reverse() } else { o };
        }
    }
    Ordering::Equal
}

fn end_of_subcommand(cur: &Cur, name: &str) -> Result<()> {
    if cur.at_end() || cur.peek_punct('/') {
        Ok(())
    } else {
        Err(Error::semantic(format!(
            "{name}: Syntax error expecting end of command."
        )))
    }
}

/// `/IN=name`, `/FIRST=name` and `/LAST=name`; the equals sign is optional.
fn new_name(cur: &mut Cur, name: &str) -> Result<String> {
    cur.match_assign();
    cur.word()
        .map(str::to_string)
        .ok_or_else(|| Error::semantic(format!("{name}: Syntax error expecting identifier.")))
}

/// The merged dictionary, without cases. `clashes` are variables that are
/// numeric in one file and strings in another.
fn merge_dictionaries(inputs: &[Input]) -> (Dataset, Vec<(usize, String)>) {
    let mut out = Dataset::default();
    let mut clashes = Vec::new();
    for input in inputs {
        let dict = &input.data.dict;
        if out.dict.file_label.is_empty() {
            out.dict.file_label = dict.file_label.clone();
        }
        if out.dict.encoding.is_empty() {
            out.dict.encoding = dict.encoding.clone();
        }
        out.dict.documents.extend(dict.documents.iter().cloned());
        for var in &dict.vars {
            let Some(at) = out.dict.by_name(&var.name) else {
                let mut var = var.clone();
                var.segments.clear();
                out.columns.push(crate::impls::column_for(&var));
                out.dict.vars.push(var);
                continue;
            };
            let have = &mut out.dict.vars[at];
            match (&have.var_type, &var.var_type) {
                (VarType::Numeric, VarType::Numeric) => {}
                (VarType::String(a), VarType::String(b)) => {
                    let (a, b) = (*a, *b);
                    if b > a {
                        have.var_type = VarType::String(b);
                        have.print_format = var.print_format;
                        have.write_format = var.write_format;
                    }
                }
                _ => {
                    let ty = |numeric| if numeric { "numeric" } else { "a string" };
                    let first = inputs
                        .iter()
                        .find(|i| i.data.dict.by_name(&var.name).is_some())
                        .map_or("*", |i| i.label.as_str());
                    clashes.push((
                        at,
                        format!(
                            "Variable {} has different types in different files: {} in file {first}, {} in file {}. RENAME or DROP one of them.",
                            have.name,
                            ty(have.is_numeric()),
                            ty(var.is_numeric()),
                            input.label
                        ),
                    ));
                    continue;
                }
            }
            if have.label.is_empty() {
                have.label = var.label.clone();
            }
            if have.value_labels.is_none() {
                have.value_labels = var.value_labels.clone();
            }
            if have.missing == stubhead_core::MissingRules::None {
                have.missing = var.missing.clone();
            }
        }
    }
    for input in inputs {
        for set in &input.data.dict.mrsets {
            if out.dict.by_mrset(&set.name).is_none() {
                out.dict.mrsets.push(set.clone());
            }
        }
    }
    // Weighted only when every file is weighted by the same variable. FILTER
    // and SPLIT FILE end when a merge replaces the active dataset.
    let weight = |i: &Input| {
        i.data
            .dict
            .weight
            .map(|w| i.data.dict.vars[w].name.to_ascii_lowercase())
    };
    if let Some(first) = inputs.first().and_then(weight)
        && inputs.iter().all(|i| weight(i).as_deref() == Some(&first))
    {
        out.dict.weight = out.dict.by_name(&first);
    }
    (out, clashes)
}

impl Runtime<'_> {
    /// `*`, a file name in quotes, a dataset name or a file handle, in the
    /// order SPSS looks them up. Also returns the name used in messages.
    fn merge_input(&mut self, cur: &mut Cur, name: &str) -> Result<(String, Dataset)> {
        if cur.match_punct('*') {
            if self.data().dict.vars.is_empty() {
                return Err(Error::semantic(format!(
                    "{name}: Cannot specify the active dataset since none has been defined."
                )));
            }
            if self.temporary.is_some() {
                return Err(Error::semantic(format!(
                    "{name}: This command may not be used after TEMPORARY when the active dataset is an input source."
                )));
            }
            return Ok(("*".to_string(), self.data().clone()));
        }
        let path = if let Some(s) = cur.string() {
            s.to_string()
        } else if let Some(w) = cur.word() {
            if let Some(at) = self.dataset_index(w) {
                return Ok((w.to_string(), self.session.datasets[at].1.clone()));
            }
            if !self.handles.contains_key(&w.to_ascii_uppercase()) {
                return Err(Error::semantic(format!(
                    "{name}: There is no dataset or file handle named {w}."
                )));
            }
            self.handle_path(w)
        } else {
            return Err(Error::semantic(format!(
                "{name}: Syntax error expecting *, a file name in quotes, a dataset name or a file handle."
            )));
        };
        let data = match self
            .saved
            .get(&path)
            .or_else(|| self.saved.get(&norm_path(&path)))
        {
            Some(saved) => saved.clone(),
            None => crate::fsio::read_sav(self.session, &path)?,
        };
        Ok((format!("`{path}'"), data))
    }

    /// `MATCH FILES`, `ADD FILES` and `UPDATE`.
    pub fn combine_files(&mut self, cmd: &Command) -> Result<()> {
        let (kind, name) = match cmd.name.as_str() {
            "ADD" => (Kind::Add, "ADD FILES"),
            "UPDATE" => (Kind::Update, "UPDATE"),
            _ => (Kind::Match, "MATCH FILES"),
        };
        let fail = |msg: String| Err(Error::semantic(format!("{name}: {msg}")));
        self.flush()?;
        let mut cur = Cur::new(&cmd.tokens);
        if kind != Kind::Update && !cur.match_kw("FILES") {
            return fail("Syntax error expecting FILES.".to_string());
        }

        // The input files, each with its own RENAME, IN and SORT.
        let mut inputs: Vec<Input> = Vec::new();
        let mut uses_active = false;
        cur.match_punct('/');
        loop {
            let table = if cur.match_id("FILE") {
                false
            } else if kind == Kind::Match && cur.match_kw("TABLE") {
                true
            } else {
                break;
            };
            cur.match_assign();
            uses_active |= cur.peek_punct('*');
            let (label, mut data) = self.merge_input(&mut cur, name)?;
            ensure_columns(&mut data);
            let mut input = Input {
                label,
                data,
                table,
                in_var: None,
                sort: false,
                by: Vec::new(),
                source: Vec::new(),
            };
            loop {
                end_of_subcommand(&cur, name)?;
                cur.match_punct('/');
                if cur.match_kw("RENAME") {
                    cur.match_assign();
                    let pairs = parse_rename_pairs(&input.data, &mut cur)
                        .map_err(|e| Error::semantic(format!("{name}: {e}")))?;
                    if pairs.is_empty() {
                        return fail("Syntax error expecting names on RENAME.".to_string());
                    }
                    rename_variables(&mut input.data, &pairs)
                        .map_err(|e| Error::semantic(format!("{name}: {e}")))?;
                } else if cur.match_id("IN") {
                    if input.in_var.is_some() {
                        return fail(
                            "Multiple IN subcommands for a single FILE or TABLE.".to_string(),
                        );
                    }
                    input.in_var = Some(new_name(&mut cur, name)?);
                } else if cur.match_kw("SORT") {
                    input.sort = true;
                } else {
                    break;
                }
            }
            inputs.push(input);
        }
        if inputs.is_empty() {
            return fail("Syntax error expecting FILE or TABLE.".to_string());
        }

        let (mut merged, clashes) = merge_dictionaries(&inputs);
        let clash_at = |merged: &Dataset, wanted: &str| {
            merged
                .dict
                .by_name(wanted)
                .and_then(|i| clashes.iter().find(|(at, _)| *at == i))
                .map(|(_, msg)| msg.clone())
        };
        let mut first_clashes: Vec<(String, String)> = clashes
            .iter()
            .map(|(i, msg)| (merged.dict.vars[*i].name.clone(), msg.clone()))
            .collect();

        // Subcommands for the whole command. BY is looked up in the merged
        // dictionary, before DROP and KEEP can remove its variables.
        let everything = merged.clone();
        let mut by: Vec<String> = Vec::new();
        let mut desc: Vec<bool> = Vec::new();
        let mut first_var: Option<String> = None;
        let mut last_var: Option<String> = None;
        while !cur.at_end() {
            if cur.match_id("BY") {
                if !by.is_empty() {
                    return fail("Subcommand BY may only be specified once.".to_string());
                }
                cur.match_assign();
                while !cur.at_end() && !cur.peek_punct('/') {
                    let vars = parse_var_list(&everything, &mut cur, false)
                        .map_err(|e| Error::semantic(format!("{name}: {e}")))?;
                    if vars.is_empty() {
                        return fail("Syntax error expecting variable name.".to_string());
                    }
                    let mut down = false;
                    if cur.match_punct('(') {
                        down = match cur.word().map(str::to_ascii_uppercase).as_deref() {
                            Some("A" | "UP") => false,
                            Some("D" | "DOWN") => true,
                            _ => return fail("Syntax error expecting A or D.".to_string()),
                        };
                        if !cur.match_punct(')') {
                            return fail("Syntax error expecting `)'.".to_string());
                        }
                    }
                    for i in vars {
                        by.push(everything.dict.vars[i].name.clone());
                        desc.push(down);
                    }
                }
                if by.is_empty() {
                    return fail("Syntax error expecting variable name.".to_string());
                }
            } else if kind != Kind::Update && cur.match_kw("FIRST") {
                if first_var.is_some() {
                    return fail("Subcommand FIRST may only be specified once.".to_string());
                }
                first_var = Some(new_name(&mut cur, name)?);
            } else if kind != Kind::Update && cur.match_kw("LAST") {
                if last_var.is_some() {
                    return fail("Subcommand LAST may only be specified once.".to_string());
                }
                last_var = Some(new_name(&mut cur, name)?);
            } else if cur.match_kw("MAP") {
                self.emit_diag(
                    cmd.line,
                    "warning",
                    &format!("{name}: MAP is not supported yet and was ignored."),
                );
            } else if cur.match_kw("DROP") {
                cur.match_assign();
                let listed = parse_var_list(&merged, &mut cur, false)
                    .map_err(|e| Error::semantic(format!("{name}: {e}")))?;
                if listed.is_empty() {
                    return fail("Syntax error expecting variable name.".to_string());
                }
                if listed.len() == merged.dict.vars.len() {
                    return fail("Cannot DROP all variables from dictionary.".to_string());
                }
                remove_variables(&mut merged, &listed);
                merged.deleted.clear();
                prune_mrsets(&mut merged);
            } else if cur.match_kw("KEEP") {
                cur.match_assign();
                let listed = parse_var_list(&merged, &mut cur, false)
                    .map_err(|e| Error::semantic(format!("{name}: {e}")))?;
                if listed.is_empty() {
                    return fail("Syntax error expecting variable name.".to_string());
                }
                keep_variables(&mut merged, &listed);
            } else {
                let word = cur.peek_word().unwrap_or("");
                return match word.to_ascii_uppercase().as_str() {
                    "FILE" | "TABLE" => fail(format!(
                        "{word} must come before BY, KEEP, DROP, FIRST and LAST."
                    )),
                    "IN" | "RENAME" | "SORT" => fail(format!(
                        "{word} must directly follow the FILE it applies to."
                    )),
                    _ if kind == Kind::Update => fail(format!(
                        "Syntax error at `{word}': expecting BY, MAP, DROP or KEEP."
                    )),
                    _ => fail(format!(
                        "Syntax error at `{word}': expecting BY, FIRST, LAST, MAP, DROP or KEEP."
                    )),
                };
            }
            end_of_subcommand(&cur, name)?;
            cur.match_punct('/');
        }

        // Checks that need the whole command.
        first_clashes
            .retain(|(var, _)| merged.dict.by_name(var).is_some() || by.iter().any(|b| b == var));
        if let Some((_, msg)) = first_clashes.first() {
            return fail(msg.clone());
        }
        for b in &by {
            if let Some(msg) = clash_at(&everything, b) {
                return fail(msg);
            }
        }
        if by.is_empty() {
            if kind == Kind::Update {
                return fail("Required subcommand BY was not specified.".to_string());
            }
            if inputs.iter().any(|i| i.table) {
                return fail("BY is required when TABLE is specified.".to_string());
            }
            if inputs.iter().any(|i| i.sort) {
                return fail("BY is required when SORT is specified.".to_string());
            }
            for (sub, var) in [("FIRST", &first_var), ("LAST", &last_var)] {
                if var.is_some() {
                    return fail(format!("BY is required when {sub} is specified."));
                }
            }
        }
        if inputs.iter().all(|i| i.table) {
            return fail("At least one FILE is required beside TABLE.".to_string());
        }
        let mut new_vars: Vec<(&str, String)> = Vec::new();
        for i in &inputs {
            if let Some(v) = &i.in_var {
                new_vars.push(("IN", v.clone()));
            }
        }
        for (sub, var) in [("FIRST", &first_var), ("LAST", &last_var)] {
            if let Some(v) = var {
                new_vars.push((sub, v.clone()));
            }
        }
        for (k, (sub, var)) in new_vars.iter().enumerate() {
            if merged.dict.by_name(var).is_some()
                || new_vars[..k]
                    .iter()
                    .any(|(_, v)| v.eq_ignore_ascii_case(var))
            {
                return fail(format!(
                    "Variable name {var} specified on {sub} subcommand duplicates an existing variable name."
                ));
            }
        }

        // Find the BY variables in each file, then sort it or check that it
        // is sorted.
        for input in &mut inputs {
            for b in &by {
                match input.data.dict.by_name(b) {
                    Some(i) => input.by.push(i),
                    None => {
                        return fail(format!("File {} lacks BY variable {b}.", input.label));
                    }
                }
            }
        }
        for input in &mut inputs {
            if input.sort {
                let keys: Vec<Vec<Cell>> = (0..input.n()).map(|c| input.key(c)).collect();
                let mut order: Vec<usize> = (0..input.n()).collect();
                order.sort_by(|&a, &b| cmp_keys(&keys[a], &keys[b], &desc));
                reorder_cases(&mut input.data, &order);
            }
            if by.is_empty() {
                continue;
            }
            for c in 1..input.n() {
                match cmp_keys(&input.key(c - 1), &input.key(c), &desc) {
                    Ordering::Greater => {
                        return fail(format!(
                            "File {} is not sorted on the BY variables (case {} is out of order). Run SORT CASES BY {} on it first, or add /SORT after that file.",
                            input.label,
                            c + 1,
                            by.join(" ")
                        ));
                    }
                    Ordering::Equal if input.table => {
                        return fail(format!(
                            "TABLE {} has more than one case for the same BY values (cases {} and {}), so there is no single row to look up.",
                            input.label,
                            c,
                            c + 1
                        ));
                    }
                    _ => {}
                }
            }
        }

        let (cases, runs, repeats) = if by.is_empty() {
            (unkeyed_cases(kind, &inputs), Vec::new(), 0)
        } else {
            keyed_cases(kind, &inputs, &desc)
        };
        if repeats > 0 {
            let msg = if kind == Kind::Update {
                format!("{name}: Encountered {repeats} sets of duplicate cases in the master file.")
            } else {
                format!(
                    "{name}: The BY variables do not identify single cases for {repeats} {} that more than one FILE has. The repeated cases were paired in file order; use TABLE for a file that should be looked up.",
                    if repeats == 1 { "key" } else { "keys" }
                )
            };
            self.emit_diag(cmd.line, "warning", &msg);
        }

        // Write the output cases.
        for input in &mut inputs {
            input.source = merged
                .dict
                .vars
                .iter()
                .map(|v| input.data.dict.by_name(&v.name))
                .collect();
        }
        let n = cases.len();
        for (v, column) in merged.columns.iter_mut().enumerate() {
            match &mut column.values {
                ColumnValues::Num(out) => {
                    *out = vec![f64::NAN; n];
                    for (row, case) in cases.iter().enumerate() {
                        for &(file, c, keep_missing) in &case.parts {
                            let input = &inputs[file];
                            let Some(src) = input.source[v] else { continue };
                            if let Cell::Num(x) = cell(&input.data, src, c)
                                && (keep_missing
                                    || !(x.is_nan() || input.data.dict.vars[src].is_missing_num(x)))
                            {
                                out[row] = x;
                            }
                        }
                    }
                }
                ColumnValues::Str(out) => {
                    *out = vec![None; n];
                    for (row, case) in cases.iter().enumerate() {
                        for &(file, c, keep_missing) in &case.parts {
                            let input = &inputs[file];
                            let Some(src) = input.source[v] else { continue };
                            if let Cell::Str(s) = cell(&input.data, src, c)
                                && (keep_missing
                                    || !(s.trim().is_empty()
                                        || input.data.dict.vars[src].missing.is_missing_str(&s)))
                            {
                                out[row] = Some(s);
                            }
                        }
                    }
                }
            }
        }
        merged.dict.n_cases = n;
        for (file, input) in inputs.iter().enumerate() {
            if let Some(var) = &input.in_var {
                let flags = cases
                    .iter()
                    .map(|c| f64::from(c.parts.iter().any(|p| p.0 == file)))
                    .collect();
                push_flag(&mut merged, var, flags);
            }
        }
        if let Some(var) = &first_var {
            let mut flags = vec![0.0; n];
            runs.iter().for_each(|&(a, _)| flags[a] = 1.0);
            push_flag(&mut merged, var, flags);
        }
        if let Some(var) = &last_var {
            let mut flags = vec![0.0; n];
            runs.iter().for_each(|&(_, b)| flags[b] = 1.0);
            push_flag(&mut merged, var, flags);
        }

        // The result becomes the active dataset. With FILE=* it replaces it;
        // otherwise a named active dataset stays open beside the result.
        self.temporary = None;
        if !uses_active {
            self.leave_named_dataset()?;
        }
        *self.data_mut() = merged;
        self.reset_active_state();
        Ok(())
    }

    fn dataset_index(&self, name: &str) -> Option<usize> {
        self.session
            .datasets
            .iter()
            .position(|(n, _)| !is_unnamed(n) && n.eq_ignore_ascii_case(name))
    }

    /// The active dataset has just been replaced or switched.
    fn reset_active_state(&mut self) {
        self.temporary = None;
        self.materialized = true;
        self.instrs.clear();
        self.has_data_source = !self.data().dict.vars.is_empty();
        self.source = if self.has_data_source {
            Source::Loaded
        } else {
            Source::None
        };
        self.vectors.clear();
        self.scratch_vars.clear();
        self.scratch_rows.clear();
    }

    /// Before a command that opens new data: a dataset with a name and
    /// contents stays open, and the new data goes into an unnamed one, as in
    /// SPSS. Transformations still pending on it are run first.
    pub(crate) fn leave_named_dataset(&mut self) -> Result<()> {
        let active = self.session.active;
        if is_unnamed(&self.session.datasets[active].0) || self.data().dict.vars.is_empty() {
            return Ok(());
        }
        self.flush()?;
        self.end_temporary();
        self.flush()?;
        self.session
            .datasets
            .push((UNNAMED.to_string(), Dataset::default()));
        self.session.active = self.session.datasets.len() - 1;
        self.reset_active_state();
        Ok(())
    }

    /// Close every dataset `drop` picks except the active one.
    fn close_datasets(&mut self, drop: impl Fn(&str) -> bool) {
        let active = self.session.active;
        let mut index = 0;
        let mut now_active = 0;
        let mut kept = 0;
        self.session.datasets.retain(|(n, _)| {
            let keep = index == active || !drop(n);
            if index == active {
                now_active = kept;
            }
            kept += usize::from(keep);
            index += 1;
            keep
        });
        self.session.active = now_active;
    }

    pub fn dataset_cmd(&mut self, cmd: &Command) -> Result<()> {
        let mut cur = Cur::new(&cmd.tokens);
        let sub = cur.word().unwrap_or("").to_ascii_uppercase();
        let command = format!("DATASET {sub}");
        let fail = |msg: String| Err(Error::semantic(format!("{command}: {msg}")));
        if sub == "DISPLAY" {
            end_of_subcommand(&cur, &command)?;
            self.display_datasets();
            return Ok(());
        }
        if !matches!(
            sub.as_str(),
            "NAME" | "ACTIVATE" | "COPY" | "DECLARE" | "CLOSE"
        ) {
            return Err(Error::semantic(format!(
                "DATASET: Syntax error at `{sub}': expecting ACTIVATE, CLOSE, COPY, DECLARE, DISPLAY or NAME."
            )));
        }
        let current = self.session.active;
        if sub == "CLOSE" {
            if cur.match_punct('*') {
                self.session.datasets[current].0 = UNNAMED.to_string();
            } else if let Some(w) = cur.word() {
                if w.eq_ignore_ascii_case("ALL") {
                    self.close_datasets(|_| true);
                    let current = self.session.active;
                    self.session.datasets[current].0 = UNNAMED.to_string();
                } else {
                    match self.dataset_index(w) {
                        Some(at) if at == current => {
                            self.session.datasets[at].0 = UNNAMED.to_string();
                        }
                        Some(_) => self.close_datasets(|n| n.eq_ignore_ascii_case(w)),
                        None => return fail(format!("There is no dataset named {w}.")),
                    }
                }
            } else {
                return fail("Syntax error expecting a dataset name, * or ALL.".to_string());
            }
            return end_of_subcommand(&cur, &command);
        }

        let Some(name) = cur.word().map(str::to_string) else {
            return fail("Syntax error expecting identifier.".to_string());
        };
        if cur.match_id("WINDOW") {
            cur.match_assign();
            let words: &[&str] = match sub.as_str() {
                "NAME" | "ACTIVATE" => &["ASIS", "FRONT"],
                _ => &["MINIMIZED", "FRONT", "HIDDEN"],
            };
            if !words.iter().any(|w| cur.match_kw(w)) {
                return fail(format!("Syntax error expecting {}.", words.join(" or ")));
            }
        }
        end_of_subcommand(&cur, &command)?;

        match sub.as_str() {
            "NAME" => {
                self.close_datasets(|n| n.eq_ignore_ascii_case(&name));
                let current = self.session.active;
                self.session.datasets[current].0 = name;
            }
            "DECLARE" => {
                if self.dataset_index(&name).is_none() {
                    self.session.datasets.push((name, Dataset::default()));
                }
            }
            "COPY" => {
                self.flush()?;
                let data = self.data().clone();
                self.close_datasets(|n| n.eq_ignore_ascii_case(&name));
                let current = self.session.active;
                if self.session.datasets[current].0.eq_ignore_ascii_case(&name) {
                    // The copy takes over the name.
                    self.session.datasets[current].0 = UNNAMED.to_string();
                }
                self.session.datasets.push((name, data));
            }
            _ => {
                let Some(at) = self.dataset_index(&name) else {
                    return fail(format!("There is no dataset named {name}."));
                };
                if at == current {
                    return Ok(());
                }
                self.flush()?;
                self.end_temporary();
                self.flush()?;
                self.session.active = at;
                // An unnamed dataset cannot be reached again, so it closes.
                self.close_datasets(is_unnamed);
                self.reset_active_state();
            }
        }
        Ok(())
    }

    fn display_datasets(&mut self) {
        let active = self.session.active;
        let mut rows: Vec<String> = self
            .session
            .datasets
            .iter()
            .enumerate()
            .map(|(i, (n, _))| {
                let n = if is_unnamed(n) { "unnamed dataset" } else { n };
                if i == active {
                    format!("{n} (active dataset)")
                } else {
                    n.to_string()
                }
            })
            .collect();
        // PSPP lists the unnamed dataset first, then the names in order.
        rows.sort_by_key(|r| (!r.starts_with("unnamed dataset"), r.to_ascii_lowercase()));
        let mut table = Table::new("Datasets", Vec::new());
        for r in rows {
            table.push_row(vec![OutCell::Text(r)]);
        }
        self.session.emit(OutputItem::Table(table));
    }
}

fn push_flag(data: &mut Dataset, name: &str, flags: Vec<f64>) {
    let mut var = Variable::new(name, VarType::Numeric);
    var.print_format = Format::new(FormatKind::F, 1, 0);
    var.write_format = var.print_format;
    var.measure = stubhead_core::Measure::Nominal;
    data.dict.vars.push(var);
    data.columns.push(stubhead_core::Column {
        values: ColumnValues::Num(flags),
    });
}

/// Without BY: `ADD FILES` appends, `MATCH FILES` pairs cases by position.
fn unkeyed_cases(kind: Kind, inputs: &[Input]) -> Vec<OutCase> {
    if kind == Kind::Add {
        return inputs
            .iter()
            .enumerate()
            .flat_map(|(f, i)| {
                (0..i.n()).map(move |c| OutCase {
                    parts: vec![(f, c, true)],
                })
            })
            .collect();
    }
    let n = inputs.iter().map(Input::n).max().unwrap_or(0);
    (0..n)
        .map(|c| OutCase {
            // The first file that has the case wins, so it is applied last.
            parts: (0..inputs.len())
                .rev()
                .filter(|&f| c < inputs[f].n())
                .map(|f| (f, c, true))
                .collect(),
        })
        .collect()
}

/// With BY: walk the sorted files together, one key at a time. Returns the
/// cases, the first and last output case of each key, and how many keys had
/// repeated cases worth a warning.
fn keyed_cases(
    kind: Kind,
    inputs: &[Input],
    desc: &[bool],
) -> (Vec<OutCase>, Vec<(usize, usize)>, usize) {
    let mut out: Vec<OutCase> = Vec::new();
    let mut runs = Vec::new();
    let mut repeats = 0;
    let mut pos = vec![0usize; inputs.len()];
    loop {
        // The smallest key not used yet. TABLE cases never start an output
        // case of their own.
        let mut key: Option<Vec<Cell>> = None;
        for (f, i) in inputs.iter().enumerate() {
            if i.table || pos[f] >= i.n() {
                continue;
            }
            let k = i.key(pos[f]);
            if key
                .as_ref()
                .is_none_or(|best| cmp_keys(&k, best, desc).is_lt())
            {
                key = Some(k);
            }
        }
        let Some(key) = key else { break };
        // The cases each file has for this key.
        let mut rows: Vec<std::ops::Range<usize>> = Vec::with_capacity(inputs.len());
        for (f, i) in inputs.iter().enumerate() {
            while i.table && pos[f] < i.n() && cmp_keys(&i.key(pos[f]), &key, desc).is_lt() {
                pos[f] += 1;
            }
            let start = pos[f];
            let mut end = start;
            while end < i.n() && cmp_keys(&i.key(end), &key, desc).is_eq() {
                end += 1;
            }
            if !i.table {
                pos[f] = end;
            }
            rows.push(start..end);
        }
        let from = out.len();
        match kind {
            Kind::Add => {
                for (f, r) in rows.iter().enumerate() {
                    out.extend(r.clone().map(|c| OutCase {
                        parts: vec![(f, c, true)],
                    }));
                }
            }
            Kind::Match => {
                let with_key = |f: usize| !inputs[f].table && !rows[f].is_empty();
                let files = (0..rows.len()).filter(|&f| with_key(f)).count();
                let longest = (0..rows.len())
                    .filter(|&f| with_key(f))
                    .map(|f| rows[f].len())
                    .max()
                    .unwrap_or(0);
                if files > 1 && longest > 1 {
                    repeats += 1;
                }
                for k in 0..longest {
                    let mut parts = Vec::new();
                    for f in (0..rows.len()).rev() {
                        if inputs[f].table {
                            if !rows[f].is_empty() {
                                parts.push((f, rows[f].start, true));
                            }
                        } else if k < rows[f].len() {
                            parts.push((f, rows[f].start + k, true));
                        }
                    }
                    out.push(OutCase { parts });
                }
            }
            Kind::Update => {
                // Transactions change the first master case with the key; a
                // key the master lacks starts from the first transaction.
                let mut parts: Vec<(usize, usize, bool)> = Vec::new();
                for (f, r) in rows.iter().enumerate() {
                    for c in r.clone().take(if f == 0 { 1 } else { usize::MAX }) {
                        parts.push((f, c, parts.is_empty()));
                    }
                }
                out.push(OutCase { parts });
                if rows[0].len() > 1 {
                    repeats += 1;
                    out.extend(rows[0].clone().skip(1).map(|c| OutCase {
                        parts: vec![(0, c, true)],
                    }));
                }
            }
        }
        runs.push((from, out.len() - 1));
    }
    (out, runs, repeats)
}
