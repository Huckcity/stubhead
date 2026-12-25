//! `AGGREGATE`, following PSPP's `aggregate.c` (the oracle is PSPP's
//! `aggregate.at`).
//!
//! The previous implementation dropped labelled and multi-variable targets,
//! ignored weights, user-missing values, `/MISSING=COLUMNWISE`, `/PRESORTED`,
//! `(D)` break directions and `OUTFILE='file'`, returned system-missing for
//! the PGT/PLT/PIN/POUT/FIN/FOUT/C* functions, and created nothing for an
//! unknown function, all without a word. Everything here either follows PSPP
//! or stops with an error.

use stubhead_core::{
    ColumnValues, Command, Dataset, Dictionary, Error, Format, FormatKind, Result, VarType,
    Variable,
};

use crate::Runtime;
use crate::commands::{Cur, keyword_matches, parse_var_list};
use crate::expr::Val;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum F {
    Sum,
    Mean,
    Median,
    Sd,
    Max,
    Min,
    Pgt,
    Plt,
    Pin,
    Pout,
    Fgt,
    Flt,
    Fin,
    Fout,
    Cgt,
    Clt,
    Cin,
    Cout,
    N,
    Nu,
    Nmiss,
    Numiss,
    First,
    Last,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Src {
    /// Source variables are optional (`N`, `NU`).
    Opt,
    Yes,
}

struct Info {
    f: F,
    name: &'static str,
    src: Src,
    n_args: usize,
    /// The result copies the source variable's type and format.
    clones_source: bool,
    w: u8,
    d: u8,
}

const fn info(
    f: F,
    name: &'static str,
    src: Src,
    n_args: usize,
    clones_source: bool,
    w: u8,
    d: u8,
) -> Info {
    Info {
        f,
        name,
        src,
        n_args,
        clones_source,
        w,
        d,
    }
}

/// PSPP's `AGGREGATE_FUNCTIONS` table.
const FUNCS: &[Info] = &[
    info(F::Sum, "SUM", Src::Yes, 0, false, 8, 2),
    info(F::Mean, "MEAN", Src::Yes, 0, false, 8, 2),
    info(F::Median, "MEDIAN", Src::Yes, 0, false, 8, 2),
    info(F::Sd, "SD", Src::Yes, 0, false, 8, 2),
    info(F::Max, "MAX", Src::Yes, 0, true, 0, 0),
    info(F::Min, "MIN", Src::Yes, 0, true, 0, 0),
    info(F::Pgt, "PGT", Src::Yes, 1, false, 5, 1),
    info(F::Plt, "PLT", Src::Yes, 1, false, 5, 1),
    info(F::Pin, "PIN", Src::Yes, 2, false, 5, 1),
    info(F::Pout, "POUT", Src::Yes, 2, false, 5, 1),
    info(F::Fgt, "FGT", Src::Yes, 1, false, 5, 3),
    info(F::Flt, "FLT", Src::Yes, 1, false, 5, 3),
    info(F::Fin, "FIN", Src::Yes, 2, false, 5, 3),
    info(F::Fout, "FOUT", Src::Yes, 2, false, 5, 3),
    info(F::Cgt, "CGT", Src::Yes, 1, false, 5, 1),
    info(F::Clt, "CLT", Src::Yes, 1, false, 5, 1),
    info(F::Cin, "CIN", Src::Yes, 2, false, 5, 1),
    info(F::Cout, "COUT", Src::Yes, 2, false, 5, 1),
    info(F::N, "N", Src::Opt, 0, false, 7, 0),
    info(F::Nu, "NU", Src::Opt, 0, false, 7, 0),
    info(F::Nmiss, "NMISS", Src::Yes, 0, false, 7, 0),
    info(F::Numiss, "NUMISS", Src::Yes, 0, false, 7, 0),
    info(F::First, "FIRST", Src::Yes, 0, true, 0, 0),
    info(F::Last, "LAST", Src::Yes, 0, true, 0, 0),
];

#[derive(Clone, Debug)]
enum Arg {
    Num(f64),
    Str(String),
}

struct AgrVar {
    name: String,
    label: Option<String>,
    f: F,
    /// `FUNC.` counts user-missing values as valid (PSPP `MV_SYSTEM`).
    system_only: bool,
    src: Option<usize>,
    args: Vec<Arg>,
}

enum Out {
    Active,
    File(String),
    Dataset(String),
}

/// One cell read from the source: a number (NaN = system-missing) or a string.
#[derive(Clone)]
pub(crate) enum Cell {
    Num(f64),
    Str(String),
}

pub(crate) fn cell(data: &Dataset, idx: usize, case: usize) -> Cell {
    match &data.columns[idx].values {
        ColumnValues::Num(v) => Cell::Num(v.get(case).copied().unwrap_or(f64::NAN)),
        ColumnValues::Str(v) => Cell::Str(v.get(case).cloned().flatten().unwrap_or_default()),
    }
}

/// PSPP compares strings as if right-padded with spaces.
fn rpad_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.trim_end_matches(' ').cmp(b.trim_end_matches(' '))
}

fn same_key(a: &Cell, b: &Cell) -> bool {
    match (a, b) {
        (Cell::Num(x), Cell::Num(y)) => x == y || (x.is_nan() && y.is_nan()),
        (Cell::Str(x), Cell::Str(y)) => rpad_cmp(x, y).is_eq(),
        _ => false,
    }
}

pub(crate) fn key_cmp(a: &Cell, b: &Cell) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        // System-missing sorts first, as PSPP's SYSMIS (-DBL_MAX) does.
        (Cell::Num(x), Cell::Num(y)) => match (x.is_nan(), y.is_nan()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        },
        (Cell::Str(x), Cell::Str(y)) => rpad_cmp(x, y),
        _ => Ordering::Equal,
    }
}

/// `/NAME` (with its slash) at the cursor: consume both and return true.
fn match_sub(cur: &mut Cur, name: &str) -> bool {
    let at = cur.save();
    if cur.match_punct('/')
        && let Some(w) = cur.peek_word()
        && keyword_matches(w, name)
    {
        cur.next();
        return true;
    }
    cur.restore(at);
    false
}

/// `a1 TO a3` in a list of new names, as DATA LIST writes them.
fn expand_new_names(first: &str, last: &str) -> Result<Vec<String>> {
    let split = |s: &str| {
        let digits = s.len() - s.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        let (p, n) = s.split_at(s.len() - digits);
        (p.to_string(), n.to_string())
    };
    let (p1, n1) = split(first);
    let (p2, n2) = split(last);
    let bad = || {
        Error::semantic(format!(
            "AGGREGATE: {first} TO {last} must name variables with the same prefix and ascending numbers"
        ))
    };
    if n1.is_empty() || n2.is_empty() || !p1.eq_ignore_ascii_case(&p2) {
        return Err(bad());
    }
    let (a, b): (u64, u64) = (
        n1.parse().map_err(|_| bad())?,
        n2.parse().map_err(|_| bad())?,
    );
    if a > b || b - a > 32_767 {
        return Err(bad());
    }
    Ok((a..=b)
        .map(|i| format!("{p1}{i:0width$}", width = n1.len()))
        .collect())
}

fn read_arg(cur: &mut Cur) -> Option<Arg> {
    if let Some(s) = cur.string() {
        return Some(Arg::Str(s.to_string()));
    }
    if let Some(n) = cur.number() {
        return Some(Arg::Num(n));
    }
    let at = cur.save();
    if cur.match_punct('-')
        && let Some(n) = cur.number()
    {
        return Some(Arg::Num(-n));
    }
    cur.restore(at);
    None
}

struct Diag {
    line: u32,
    span: Option<(usize, usize)>,
    msg: String,
}

/// The 1-based column span of the last `n_args` items inside `fname(...)` on
/// a source line, for PSPP-style diagnostics.
fn arg_span(text: &str, fname: &str, n_args: usize) -> Option<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = text.to_lowercase().chars().collect();
    let needle: Vec<char> = fname.to_lowercase().chars().collect();
    if lower.len() != chars.len() || needle.is_empty() {
        return None;
    }
    let mut start = (0..chars.len()).find(|&i| {
        lower[i..].starts_with(&needle)
            && (i == 0 || !(chars[i - 1].is_alphanumeric() || chars[i - 1] == '_'))
            && lower[i + needle.len()..]
                .iter()
                .find(|c| !c.is_whitespace())
                == Some(&'(')
    })?;
    start += needle.len();
    while chars[start] != '(' {
        start += 1;
    }
    let mut items: Vec<(usize, usize)> = Vec::new();
    let mut i = start + 1;
    while i < chars.len() && chars[i] != ')' {
        let c = chars[i];
        if c.is_whitespace() || c == ',' {
            i += 1;
        } else if c == '\'' || c == '"' {
            let b = i;
            i += 1;
            while i < chars.len() && chars[i] != c {
                i += 1;
            }
            items.push((b, i));
            i += 1;
        } else {
            let b = i;
            while i < chars.len()
                && !(chars[i].is_whitespace() || chars[i] == ',' || chars[i] == ')')
            {
                i += 1;
            }
            items.push((b, i - 1));
        }
    }
    if items.len() < n_args || n_args == 0 {
        return None;
    }
    let first = items[items.len() - n_args].0;
    let last = items[items.len() - 1].1;
    Some((first + 1, last + 1))
}

/// Per-group accumulator for one aggregate variable (PSPP `struct agr_var`).
#[derive(Default)]
struct Acc {
    dbl: f64,
    w: f64,
    int1: u64,
    saw_missing: bool,
    string: Option<String>,
    /// MEDIAN: (value, weight); SD: (value, weight).
    pairs: Vec<(f64, f64)>,
}

impl Runtime<'_> {
    pub fn aggregate(&mut self, cmd: &Command) -> Result<()> {
        self.flush()?;
        let src = self.data().clone();
        let mut cur = Cur::new(&cmd.tokens);
        let mut warnings: Vec<Diag> = Vec::new();

        // OUTFILE comes first; without it the results are added to the
        // active dataset (MODE=ADDVARIABLES), as in SPSS and PSPP.
        let mut out = Out::Active;
        let mut add = true;
        let mut outfile_given = false;
        if match_sub(&mut cur, "OUTFILE") || cur.match_kw("OUTFILE") {
            outfile_given = true;
            add = false;
            cur.match_assign();
            if cur.match_punct('*') {
                out = Out::Active;
                if cur.match_kw("MODE") {
                    cur.match_assign();
                    if cur.match_kw("ADDVARIABLES") {
                        add = true;
                    } else if !cur.match_kw("REPLACE") {
                        return Err(Error::semantic(
                            "AGGREGATE: Syntax error expecting ADDVARIABLES or REPLACE."
                                .to_string(),
                        ));
                    }
                }
            } else if let Some(s) = cur.string() {
                out = Out::File(s.to_string());
            } else if let Some(w) = cur.word() {
                if self.handles.contains_key(&w.to_ascii_uppercase()) {
                    out = Out::File(self.handle_path(w));
                } else {
                    out = Out::Dataset(w.to_string());
                }
            } else {
                return Err(Error::semantic(
                    "AGGREGATE: OUTFILE needs *, a file name in quotes or a dataset name."
                        .to_string(),
                ));
            }
        }
        let _ = outfile_given;

        let mut columnwise = false;
        let mut presorted = false;
        let mut break_vars: Vec<usize> = Vec::new();
        let mut descending: Vec<bool> = Vec::new();
        let mut saw_direction = false;
        loop {
            if match_sub(&mut cur, "MISSING") {
                cur.match_assign();
                if !cur.match_kw("COLUMNWISE") {
                    return Err(Error::semantic(
                        "AGGREGATE: Syntax error expecting COLUMNWISE.".to_string(),
                    ));
                }
                columnwise = true;
            } else if match_sub(&mut cur, "DOCUMENT") {
            } else if match_sub(&mut cur, "PRESORTED") {
                presorted = true;
            } else if match_sub(&mut cur, "BREAK") {
                cur.match_assign();
                loop {
                    let group = parse_var_list(&src, &mut cur, false)?;
                    if group.is_empty() {
                        break;
                    }
                    let mut desc = false;
                    if cur.match_punct('(') {
                        saw_direction = true;
                        match cur.word().map(|w| w.to_ascii_uppercase()).as_deref() {
                            Some("A" | "UP") => {}
                            Some("D" | "DOWN") => desc = true,
                            _ => {
                                return Err(Error::semantic(
                                    "AGGREGATE: Syntax error expecting A or D.".to_string(),
                                ));
                            }
                        }
                        if !cur.match_punct(')') {
                            return Err(Error::semantic(
                                "AGGREGATE: Syntax error expecting `)'.".to_string(),
                            ));
                        }
                    }
                    for idx in group {
                        if !break_vars.contains(&idx) {
                            break_vars.push(idx);
                            descending.push(desc);
                        }
                    }
                }
            } else {
                break;
            }
        }
        if presorted && saw_direction {
            warnings.push(Diag {
                line: cmd.line,
                span: None,
                msg: "AGGREGATE: When the input data is presorted, specifying sorting directions with (A) or (D) has no effect.  Output data will be sorted the same way as the input data."
                    .to_string(),
            });
        }

        let aggs =
            self.parse_aggregate_functions(&mut cur, &src, add, &break_vars, &mut warnings)?;

        for w in &warnings {
            match w.span {
                Some((a, b)) => self.emit_diag_span(w.line, a, b, "warning", &w.msg),
                None => self.emit_diag(w.line, "warning", &w.msg),
            }
        }

        // Group the cases.
        let keep = self.case_keep(src.dict.filter);
        let n = src.n_cases();
        let keys: Vec<Vec<Cell>> = (0..n)
            .map(|c| break_vars.iter().map(|&i| cell(&src, i, c)).collect())
            .collect();
        let eq = |a: usize, b: usize| keys[a].iter().zip(&keys[b]).all(|(x, y)| same_key(x, y));
        let mut groups: Vec<Vec<usize>> = Vec::new();
        if add && !presorted {
            // ADDVARIABLES does not need sorted data in SPSS: a break value
            // is one group wherever its cases are.
            for c in 0..n {
                match groups.iter_mut().find(|g| eq(g[0], c)) {
                    Some(g) => g.push(c),
                    None => groups.push(vec![c]),
                }
            }
        } else {
            let mut order: Vec<usize> = (0..n).collect();
            if !presorted {
                order.sort_by(|&a, &b| {
                    for (k, desc) in descending.iter().enumerate() {
                        let o = key_cmp(&keys[a][k], &keys[b][k]);
                        let o = if *desc { o.reverse() } else { o };
                        if o.is_ne() {
                            return o;
                        }
                    }
                    std::cmp::Ordering::Equal
                });
            }
            for c in order {
                match groups.last_mut() {
                    Some(g) if eq(g[0], c) => g.push(c),
                    _ => groups.push(vec![c]),
                }
            }
        }
        // A group whose cases are all filtered out does not exist.
        if !add {
            groups.retain(|g| g.iter().any(|&c| keep[c]));
        }

        // The output dictionary.
        let mut result = if add {
            let mut d = src.clone();
            d.dict.split.clear();
            d
        } else {
            let mut dict = Dictionary::default();
            let mut columns = Vec::new();
            for &idx in &break_vars {
                dict.vars.push(src.dict.vars[idx].clone());
                columns.push(stubhead_core::Column {
                    values: match &src.columns[idx].values {
                        ColumnValues::Num(_) => ColumnValues::Num(Vec::new()),
                        ColumnValues::Str(_) => ColumnValues::Str(Vec::new()),
                    },
                });
            }
            dict.file_label = src.dict.file_label.clone();
            dict.n_cases = groups.len();
            for col in &mut columns {
                match &mut col.values {
                    ColumnValues::Num(v) => v.resize(groups.len(), f64::NAN),
                    ColumnValues::Str(v) => v.resize(groups.len(), None),
                }
            }
            Dataset {
                dict,
                columns,
                deleted: Vec::new(),
            }
        };
        let weighted = src.dict.weight.is_some();
        let mut dest_idx = Vec::new();
        for av in &aggs {
            let fi = FUNCS
                .iter()
                .find(|i| i.f == av.f)
                .expect("function in table");
            let mut var = match av.src {
                Some(s) if fi.clones_source => {
                    let mut v = src.dict.vars[s].clone();
                    v.name = av.name.clone();
                    v.label.clear();
                    v
                }
                _ => {
                    let mut v = Variable::new(av.name.clone(), VarType::Numeric);
                    let (w, d) = if matches!(av.f, F::N | F::Nmiss) && weighted {
                        (8, 2)
                    } else {
                        (fi.w, fi.d)
                    };
                    v.print_format = Format::new(FormatKind::F, w, d);
                    v.write_format = v.print_format;
                    v
                }
            };
            if let Some(l) = &av.label {
                var.label = l.clone();
            }
            dest_idx.push(crate::add_variable(&mut result, var, None));
        }

        // Accumulate and write each group.
        for (row, g) in groups.iter().enumerate() {
            let values: Vec<Val> = aggs
                .iter()
                .map(|av| {
                    let acc = accumulate(&src, av, g.iter().copied().filter(|&c| keep[c]));
                    finish(&src, av, acc, columnwise)
                })
                .collect();
            if add {
                for &c in g {
                    for (k, v) in values.iter().enumerate() {
                        crate::set_case_value(&mut result, dest_idx[k], c, v.clone());
                    }
                }
            } else {
                let first = g.iter().copied().find(|&c| keep[c]).unwrap_or(g[0]);
                for (bi, &idx) in break_vars.iter().enumerate() {
                    let v = match cell(&src, idx, first) {
                        Cell::Num(x) if x.is_nan() => Val::Sysmis,
                        Cell::Num(x) => Val::Num(x),
                        Cell::Str(s) => Val::Str(s),
                    };
                    crate::set_case_value(&mut result, bi, row, v);
                }
                for (k, v) in values.into_iter().enumerate() {
                    crate::set_case_value(&mut result, dest_idx[k], row, v);
                }
            }
        }

        match out {
            Out::Active => {
                // The active dataset is replaced, so TEMPORARY is moot.
                self.temporary = None;
                *self.data_mut() = result;
            }
            Out::File(path) => {
                let compression = crate::fsio::default_compression(&path);
                crate::fsio::write_system_file(self.session, &path, &result, compression)?;
                self.saved.insert(path.clone(), result.clone());
                self.saved.insert(crate::impls::norm_path(&path), result);
            }
            Out::Dataset(name) => {
                match self
                    .session
                    .datasets
                    .iter()
                    .position(|(n, _)| n.eq_ignore_ascii_case(&name))
                {
                    Some(pos) => self.session.datasets[pos].1 = result,
                    None => self.session.datasets.push((name, result)),
                }
            }
        }
        Ok(())
    }

    fn parse_aggregate_functions(
        &mut self,
        cur: &mut Cur,
        src: &Dataset,
        add: bool,
        break_vars: &[usize],
        warnings: &mut Vec<Diag>,
    ) -> Result<Vec<AgrVar>> {
        if !cur.match_punct('/') {
            return Err(Error::semantic(match cur.peek() {
                None => "AGGREGATE: no aggregate variables were given; expecting /name = FUNCTION(variables)".to_string(),
                Some(_) => "AGGREGATE: Syntax error expecting `/'.".to_string(),
            }));
        }
        let mut aggs: Vec<AgrVar> = Vec::new();
        loop {
            // Target names, each optionally followed by a label in quotes.
            let mut dests: Vec<(String, Option<String>)> = Vec::new();
            while !cur.match_assign() {
                let Some(first) = cur.word() else {
                    return Err(Error::semantic(
                        "AGGREGATE: Syntax error expecting a target variable name and `='."
                            .to_string(),
                    ));
                };
                if first.starts_with('#') {
                    return Err(Error::semantic(format!(
                        "AGGREGATE: scratch variable {first} cannot be an aggregate target."
                    )));
                }
                if cur.match_id("TO") {
                    let Some(last) = cur.word() else {
                        return Err(Error::semantic(
                            "AGGREGATE: Syntax error expecting a variable name after TO."
                                .to_string(),
                        ));
                    };
                    for name in expand_new_names(first, last)? {
                        dests.push((name, None));
                    }
                } else {
                    dests.push((first.to_string(), None));
                }
                if let Some(label) = cur.string() {
                    dests.last_mut().expect("just pushed").1 = Some(label.to_string());
                }
            }

            let fname_line = cur.peek().map_or(0, |t| t.line);
            let Some(fname) = cur.word() else {
                return Err(Error::semantic(
                    "AGGREGATE: Syntax error expecting aggregation function.".to_string(),
                ));
            };
            let (base, system_only) = match fname.strip_suffix('.') {
                Some(b) => (b, true),
                None => (fname, false),
            };
            let Some(fi) = FUNCS.iter().find(|i| i.name.eq_ignore_ascii_case(base)) else {
                return Err(Error::semantic(format!(
                    "AGGREGATE: Unknown aggregation function {fname}."
                )));
            };

            let mut srcs: Vec<usize> = Vec::new();
            let mut args: Vec<Arg> = Vec::new();
            if cur.match_punct('(') {
                srcs = parse_var_list(src, cur, true)?;
                if srcs.is_empty() {
                    return Err(Error::semantic(format!(
                        "AGGREGATE: {} needs source variables in its parentheses.",
                        fi.name
                    )));
                }
                if matches!(fi.f, F::Sum | F::Mean | F::Median | F::Sd) {
                    if let Some(&s) = srcs
                        .iter()
                        .find(|&&s| !src.dict.vars[s].var_type.is_numeric())
                    {
                        return Err(Error::semantic(format!(
                            "AGGREGATE: {} is not a numeric variable; {} needs numeric variables.",
                            src.dict.vars[s].name, fi.name
                        )));
                    }
                } else if fi.n_args > 0 {
                    let numeric = src.dict.vars[srcs[0]].var_type.is_numeric();
                    if srcs
                        .iter()
                        .any(|&s| src.dict.vars[s].var_type.is_numeric() != numeric)
                    {
                        return Err(Error::semantic(format!(
                            "AGGREGATE: the source variables of {} must all be numeric or all be strings.",
                            fi.name
                        )));
                    }
                }
                let numeric = src.dict.vars[srcs[0]].var_type.is_numeric();
                for i in 0..fi.n_args {
                    cur.match_punct(',');
                    let Some(arg) = read_arg(cur) else {
                        return Err(Error::semantic(format!(
                            "AGGREGATE: Missing argument {} to {}.",
                            i + 1,
                            fi.name
                        )));
                    };
                    if matches!(arg, Arg::Num(_)) != numeric {
                        return Err(Error::semantic(format!(
                            "AGGREGATE: Arguments to {} must be of same type as source variables.",
                            fi.name
                        )));
                    }
                    args.push(arg);
                }
                if !cur.match_punct(')') {
                    return Err(Error::semantic(format!(
                        "AGGREGATE: Syntax error expecting `)' after the arguments to {}.",
                        fi.name
                    )));
                }
                if srcs.len() != dests.len() {
                    return Err(Error::semantic(format!(
                        "AGGREGATE: Number of source variables ({}) does not match number of target variables ({}).",
                        srcs.len(),
                        dests.len()
                    )));
                }
                if matches!(fi.f, F::Pin | F::Pout | F::Fin | F::Fout) && args.len() == 2 {
                    let swap = match (&args[0], &args[1]) {
                        (Arg::Num(a), Arg::Num(b)) => a > b,
                        (Arg::Str(a), Arg::Str(b)) => rpad_cmp(a, b).is_gt(),
                        _ => false,
                    };
                    if swap {
                        args.swap(0, 1);
                        let span = self
                            .source_lines
                            .get(fname_line.saturating_sub(1) as usize)
                            .and_then(|text| arg_span(text, fname, fi.n_args));
                        warnings.push(Diag {
                            line: fname_line,
                            span,
                            msg: format!(
                                "AGGREGATE: The value arguments passed to the {} function are out of order.  They will be treated as if they had been specified in the correct order.",
                                fi.name
                            ),
                        });
                    }
                }
            } else if fi.src == Src::Yes {
                return Err(Error::semantic(format!(
                    "AGGREGATE: Syntax error expecting `(' after {}.",
                    fi.name
                )));
            }

            for (i, (name, label)) in dests.into_iter().enumerate() {
                if aggs.iter().any(|a| a.name.eq_ignore_ascii_case(&name)) {
                    return Err(Error::semantic(format!(
                        "AGGREGATE: Duplicate target variable name {name}."
                    )));
                }
                if let Some(existing) = src.dict.by_name(&name) {
                    if add {
                        return Err(Error::semantic(format!(
                            "AGGREGATE: Variable name {name} duplicates the name of a variable in the active file dictionary."
                        )));
                    }
                    if break_vars.contains(&existing) {
                        return Err(Error::semantic(format!(
                            "AGGREGATE: Variable name {name} duplicates the name of a break variable."
                        )));
                    }
                }
                aggs.push(AgrVar {
                    name,
                    label,
                    f: fi.f,
                    system_only,
                    src: srcs.get(i).copied(),
                    args: args.clone(),
                });
            }

            if !cur.match_punct('/') {
                if cur.at_end() {
                    return Ok(aggs);
                }
                return Err(Error::semantic(
                    "AGGREGATE: Syntax error expecting end of command.".to_string(),
                ));
            }
            if cur.at_end() {
                return Ok(aggs);
            }
        }
    }
}

/// PSPP's case weight: missing, user-missing or negative weights count as 0.
fn case_weight(data: &Dataset, case: usize) -> f64 {
    let Some(wi) = data.dict.weight else {
        return 1.0;
    };
    match cell(data, wi, case) {
        Cell::Num(w) if !data.dict.vars[wi].missing.is_missing_num(w) && w >= 0.0 => w,
        _ => 0.0,
    }
}

fn accumulate(data: &Dataset, av: &AgrVar, cases: impl Iterator<Item = usize>) -> Acc {
    let mut acc = Acc::default();
    match av.f {
        F::Min => acc.dbl = f64::MAX,
        F::Max => acc.dbl = -f64::MAX,
        _ => {}
    }
    for c in cases {
        let weight = case_weight(data, c);
        let Some(si) = av.src else {
            acc.w += weight;
            if av.f == F::Nu {
                acc.int1 += 1;
            }
            continue;
        };
        let var = &data.dict.vars[si];
        let v = cell(data, si, c);
        let missing = match &v {
            Cell::Num(x) => x.is_nan() || (!av.system_only && var.missing.is_missing_num(*x)),
            Cell::Str(s) => !av.system_only && var.missing.is_missing_str(s.trim_end_matches(' ')),
        };
        if missing {
            match av.f {
                F::Nmiss => acc.dbl += weight,
                F::Numiss => acc.int1 += 1,
                _ => {}
            }
            acc.saw_missing = true;
            continue;
        }
        acc.w += weight;
        let cmp0 = |arg: &Arg| match (arg, &v) {
            (Arg::Num(a), Cell::Num(x)) => x.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal),
            (Arg::Str(a), Cell::Str(s)) => rpad_cmp(s, a),
            _ => std::cmp::Ordering::Equal,
        };
        match av.f {
            F::Sum | F::Mean => {
                if let Cell::Num(x) = v {
                    acc.dbl += x * weight;
                    acc.int1 = 1;
                }
            }
            F::Median | F::Sd => {
                if let Cell::Num(x) = v {
                    acc.pairs.push((x, weight));
                }
            }
            F::Max | F::Min => {
                let want = if av.f == F::Max {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Less
                };
                match &v {
                    Cell::Num(x) => {
                        if acc.int1 == 0 || x.partial_cmp(&acc.dbl) == Some(want) {
                            acc.dbl = *x;
                        }
                    }
                    Cell::Str(s) => {
                        let better = match &acc.string {
                            None => true,
                            Some(cur) => rpad_cmp(s, cur) == want,
                        };
                        if better {
                            acc.string = Some(s.clone());
                        }
                    }
                }
                acc.int1 = 1;
            }
            F::Fgt | F::Pgt | F::Cgt => {
                if cmp0(&av.args[0]).is_gt() {
                    acc.dbl += weight;
                }
            }
            F::Flt | F::Plt | F::Clt => {
                if cmp0(&av.args[0]).is_lt() {
                    acc.dbl += weight;
                }
            }
            F::Fin | F::Pin | F::Cin => {
                if cmp0(&av.args[0]).is_ge() && cmp0(&av.args[1]).is_le() {
                    acc.dbl += weight;
                }
            }
            F::Fout | F::Pout | F::Cout => {
                if cmp0(&av.args[0]).is_lt() || cmp0(&av.args[1]).is_gt() {
                    acc.dbl += weight;
                }
            }
            F::N => acc.dbl += weight,
            F::Nu => acc.int1 += 1,
            F::First | F::Last => {
                if av.f == F::Last || acc.int1 == 0 {
                    match &v {
                        Cell::Num(x) => acc.dbl = *x,
                        Cell::Str(s) => acc.string = Some(s.clone()),
                    }
                    acc.int1 = 1;
                }
            }
            F::Nmiss | F::Numiss => {}
        }
    }
    acc
}

/// PSPP's PC_HAVERAGE percentile over (value, weight) pairs with total
/// weight `w` (`percentiles.c`, `order-stats.c`).
fn haverage(pairs: &mut [(f64, f64)], w: f64, p: f64) -> f64 {
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let tc = (w + 1.0) * p;
    let (mut y, mut c, mut cc) = (f64::NAN, 0.0, 0.0);
    let (mut y_p1, mut c_p1) = (f64::NAN, 0.0);
    let mut update = |y_i: f64, c_i: f64, cc_i: f64| {
        if cc_i <= tc {
            cc = cc_i;
            c = c_i;
            y = y_i;
        }
        if cc_i > tc && c_p1 == 0.0 {
            c_p1 = c_i;
            y_p1 = y_i;
        }
    };
    let mut prev: Option<f64> = None;
    let (mut c_i, mut cc_i) = (0.0, 0.0);
    for &(x, wt) in pairs.iter() {
        if wt <= 0.0 || !x.is_finite() {
            continue;
        }
        match prev {
            Some(p) if x == p => c_i += wt,
            _ => {
                if let Some(p) = prev {
                    update(p, c_i, cc_i);
                }
                prev = Some(x);
                c_i = wt;
            }
        }
        cc_i += wt;
    }
    if let Some(p) = prev {
        update(p, c_i, cc_i);
    }
    if c == 0.0 {
        return if c_p1 == 0.0 { f64::NAN } else { y_p1 };
    }
    if c_p1 == 0.0 {
        return y;
    }
    let g = (tc - cc) / c_p1;
    let g_star = tc - cc;
    if g_star >= 1.0 {
        y_p1
    } else if c_p1 >= 1.0 {
        (1.0 - g_star) * y + g_star * y_p1
    } else {
        (1.0 - g) * y + g * y_p1
    }
}

fn num(x: f64) -> Val {
    if x.is_nan() { Val::Sysmis } else { Val::Num(x) }
}

fn finish(data: &Dataset, av: &AgrVar, mut acc: Acc, columnwise: bool) -> Val {
    let is_string = av
        .src
        .is_some_and(|s| !data.dict.vars[s].var_type.is_numeric());
    if columnwise && acc.saw_missing && !matches!(av.f, F::N | F::Nu | F::Nmiss | F::Numiss) {
        return Val::Sysmis;
    }
    match av.f {
        F::Sum => {
            if acc.int1 == 1 {
                num(acc.dbl)
            } else {
                Val::Sysmis
            }
        }
        F::Mean => {
            if acc.w != 0.0 {
                num(acc.dbl / acc.w)
            } else {
                Val::Sysmis
            }
        }
        F::Median => num(haverage(&mut acc.pairs, acc.w, 0.5)),
        F::Sd => {
            let w: f64 = acc.pairs.iter().map(|p| p.1).sum();
            if w > 1.0 {
                let mean = acc.pairs.iter().map(|(x, wt)| x * wt).sum::<f64>() / w;
                let d1: f64 = acc.pairs.iter().map(|(x, wt)| (x - mean) * wt).sum();
                let d2: f64 = acc
                    .pairs
                    .iter()
                    .map(|(x, wt)| (x - mean).powi(2) * wt)
                    .sum();
                let var = (d2 - d1 * d1 / w) / (w - 1.0);
                num(var.sqrt())
            } else {
                Val::Sysmis
            }
        }
        F::Max | F::Min | F::First | F::Last => {
            if acc.int1 == 0 {
                Val::Sysmis
            } else if is_string {
                Val::Str(acc.string.unwrap_or_default())
            } else {
                num(acc.dbl)
            }
        }
        F::Fgt | F::Flt | F::Fin | F::Fout => {
            if acc.w != 0.0 {
                num(acc.dbl / acc.w)
            } else {
                Val::Sysmis
            }
        }
        F::Pgt | F::Plt | F::Pin | F::Pout => {
            if acc.w != 0.0 {
                num(acc.dbl / acc.w * 100.0)
            } else {
                Val::Sysmis
            }
        }
        F::Cgt | F::Clt | F::Cin | F::Cout => num(acc.dbl),
        F::N => num(acc.w),
        F::Nu | F::Numiss => Val::Num(acc.int1 as f64),
        F::Nmiss => num(acc.dbl),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haverage_matches_pspp_median() {
        // aggregate.at, MODE=ADDVARIABLES: {8, 9, 20} -> 9; {3, 4} -> 3.5.
        assert_eq!(
            haverage(&mut [(8.0, 1.0), (9.0, 1.0), (20.0, 1.0)], 3.0, 0.5),
            9.0
        );
        assert_eq!(haverage(&mut [(4.0, 1.0), (3.0, 1.0)], 2.0, 0.5), 3.5);
    }

    #[test]
    fn arg_spans_match_pspp_columns() {
        assert_eq!(
            arg_span("        /NFOUT23 = fout(n, 3, 2)", "fout", 2),
            Some((28, 31))
        );
        assert_eq!(
            arg_span("        /SFOUT23I = fout.(s, '3', '2')", "fout.", 2),
            Some((30, 37))
        );
    }

    #[test]
    fn new_names_expand() {
        assert_eq!(
            expand_new_names("m1", "m3").unwrap(),
            vec!["m1", "m2", "m3"]
        );
        assert!(expand_new_names("a1", "b3").is_err());
    }
}
