//! SPSS `MATRIX ... END MATRIX` language engine (`SAVE`, `MGET`, `MSAVE`, `PRINT`, `COMPUTE`).

use std::collections::HashMap;

use stubhead_core::{
    Cell, Column, ColumnValues, Command, Dataset, Dictionary, Error, Format, FormatKind, Measure,
    OutputItem, Result, Table, Value, VarType, Variable,
};

use crate::Runtime;
use crate::commands::{Cur, parse_format_word, range_names};
use crate::format::{format_cell, format_num};

#[derive(Clone, Debug)]
enum MatElem {
    Num(f64),
    Str(String),
}

impl MatElem {
    fn as_num(&self) -> f64 {
        match self {
            MatElem::Num(x) => *x,
            MatElem::Str(_) => f64::NAN,
        }
    }
    fn as_str(&self) -> String {
        match self {
            MatElem::Str(s) => s.clone(),
            MatElem::Num(x) => format!("{x}"),
        }
    }
}

#[derive(Clone, Debug)]
struct Matrix {
    rows: usize,
    cols: usize,
    data: Vec<MatElem>,
}

impl Matrix {
    fn new(rows: usize, cols: usize, data: Vec<MatElem>) -> Self {
        Matrix { rows, cols, data }
    }
    fn get(&self, r: usize, c: usize) -> &MatElem {
        &self.data[r * self.cols + c]
    }
    fn to_nums(&self) -> Vec<f64> {
        self.data.iter().map(|e| e.as_num()).collect()
    }
    fn to_strs(&self) -> Vec<String> {
        self.data.iter().map(|e| e.as_str()).collect()
    }
}

struct OpenSave {
    outfile: String, // "*" for active dataset, or file path
    dataset: Dataset,
}

struct OpenMSave {
    outfile: String,
    dataset: Dataset,
    split_names: Vec<String>,
    factor_names: Vec<String>,
    var_names: Vec<String>,
    last_split: Vec<f64>,
    last_factor: Vec<f64>,
}

struct MatrixState {
    vars: HashMap<String, Matrix>,
    open_save: Option<OpenSave>,
    open_msave: Option<OpenMSave>,
}

impl MatrixState {
    fn new() -> Self {
        MatrixState {
            vars: HashMap::new(),
            open_save: None,
            open_msave: None,
        }
    }

    fn flush_save(&mut self, rt: &mut Runtime) -> Result<()> {
        if let Some(save) = self.open_save.take() {
            write_or_install(rt, &save.outfile, save.dataset)?;
        }
        Ok(())
    }

    fn flush_msave(&mut self, rt: &mut Runtime) -> Result<()> {
        if let Some(msave) = self.open_msave.take() {
            write_or_install(rt, &msave.outfile, msave.dataset)?;
        }
        Ok(())
    }
}

fn write_or_install(rt: &mut Runtime, outfile: &str, dataset: Dataset) -> Result<()> {
    if outfile == "*" {
        crate::impls::install_matrix_dataset(rt, dataset);
    } else {
        crate::fsio::check(rt.session, stubhead_core::FileOp::Write, outfile)?;
        rt.saved.insert(outfile.to_string(), dataset.clone());
        let _ = crate::fsio::write_sav(rt.session, outfile, &dataset);
    }
    Ok(())
}

/// Execute a `MATRIX ... END MATRIX.` program block.
pub fn run_matrix_program(rt: &mut Runtime, commands: &[Command], i: &mut usize) -> Result<()> {
    rt.flush()?;
    *i += 1; // consume `MATRIX.`
    let mut body: Vec<Command> = Vec::new();
    while *i < commands.len() {
        let cmd = &commands[*i];
        if cmd.name.eq_ignore_ascii_case("END")
            && cmd.tokens.first().is_some_and(|t| t.is_word("MATRIX"))
        {
            *i += 1;
            break;
        }
        body.push(cmd.clone());
        *i += 1;
    }

    let mut state = MatrixState::new();
    for cmd in &body {
        match cmd.name.to_ascii_uppercase().as_str() {
            "SAVE" => exec_save(rt, &mut state, cmd)?,
            "MGET" => exec_mget(rt, &mut state, cmd)?,
            "MSAVE" => exec_msave(rt, &mut state, cmd)?,
            "PRINT" => exec_print(rt, &state, cmd)?,
            "COMPUTE" => exec_compute(&mut state, cmd)?,
            "RELEASE" => {
                for tok in &cmd.tokens {
                    if let Some(w) = tok.word() {
                        state.vars.remove(&w.to_ascii_uppercase());
                    }
                }
            }
            _ => {}
        }
    }
    state.flush_save(rt)?;
    state.flush_msave(rt)?;
    Ok(())
}

/// Parse a matrix expression (matrix literal `{...}`, scalar, variable name, or unary/binary op).
fn parse_mat_expr(cur: &mut Cur, state: &MatrixState) -> Result<(Matrix, Option<String>)> {
    if cur.match_punct('{') {
        let mut rows: Vec<Vec<MatElem>> = Vec::new();
        let mut row: Vec<MatElem> = Vec::new();
        while !cur.at_end() && !cur.match_punct('}') {
            if cur.match_punct(';') {
                if !row.is_empty() {
                    rows.push(std::mem::take(&mut row));
                }
                continue;
            }
            if cur.match_punct(',') {
                continue;
            }
            if cur.match_punct('-') {
                let n = cur
                    .number()
                    .ok_or_else(|| Error::semantic("number expected after `-`".to_string()))?;
                row.push(MatElem::Num(-n));
            } else if cur.match_punct('+') {
                let n = cur
                    .number()
                    .ok_or_else(|| Error::semantic("number expected after `+`".to_string()))?;
                row.push(MatElem::Num(n));
            } else if let Some(n) = cur.number() {
                row.push(MatElem::Num(n));
            } else if let Some(s) = cur.string() {
                row.push(MatElem::Str(s.to_string()));
            } else if let Some(w) = cur.word() {
                if let Some(m) = state.vars.get(&w.to_ascii_uppercase()) {
                    for e in &m.data {
                        row.push(e.clone());
                    }
                } else {
                    row.push(MatElem::Str(w.to_string()));
                }
            } else {
                cur.next();
            }
        }
        if !row.is_empty() {
            rows.push(row);
        }
        let nrows = rows.len();
        let ncols = rows.first().map(|r| r.len()).unwrap_or(0);
        let mut data = Vec::with_capacity(nrows * ncols);
        for r in rows {
            for c in 0..ncols {
                data.push(r.get(c).cloned().unwrap_or(MatElem::Num(0.0)));
            }
        }
        return Ok((Matrix::new(nrows, ncols, data), None));
    }

    if cur.match_punct('-') {
        let n = cur
            .number()
            .ok_or_else(|| Error::semantic("number expected after `-`".to_string()))?;
        return Ok((Matrix::new(1, 1, vec![MatElem::Num(-n)]), None));
    }
    if cur.match_punct('+') {
        let n = cur
            .number()
            .ok_or_else(|| Error::semantic("number expected after `+`".to_string()))?;
        return Ok((Matrix::new(1, 1, vec![MatElem::Num(n)]), None));
    }
    if let Some(n) = cur.number() {
        return Ok((Matrix::new(1, 1, vec![MatElem::Num(n)]), None));
    }
    if let Some(s) = cur.string() {
        return Ok((Matrix::new(1, 1, vec![MatElem::Str(s.to_string())]), None));
    }
    if let Some(w) = cur.word() {
        let up = w.to_ascii_uppercase();
        if let Some(m) = state.vars.get(&up) {
            return Ok((m.clone(), Some(w.to_string())));
        }
        return Err(Error::semantic(format!("unknown matrix variable {w}")));
    }
    Err(Error::semantic("matrix expression expected".to_string()))
}

fn parse_ident_list(cur: &mut Cur) -> Vec<String> {
    let mut out = Vec::new();
    while !cur.at_end() && !cur.peek_punct('/') {
        if cur.match_punct(',') {
            continue;
        }
        let Some(w) = cur.word() else {
            break;
        };
        if cur.match_id("TO") {
            if let Some(end_w) = cur.word() {
                out.extend(range_names(w, end_w));
            }
        } else {
            out.push(w.to_string());
        }
    }
    out
}

fn exec_compute(state: &mut MatrixState, cmd: &Command) -> Result<()> {
    let mut cur = Cur::new(&cmd.tokens);
    let target = cur
        .word()
        .ok_or_else(|| Error::semantic("COMPUTE target expected".to_string()))?
        .to_ascii_uppercase();
    cur.match_assign();
    let (mat, _) = parse_mat_expr(&mut cur, state)?;
    state.vars.insert(target, mat);
    Ok(())
}

fn exec_save(rt: &mut Runtime, state: &mut MatrixState, cmd: &Command) -> Result<()> {
    let mut cur = Cur::new(&cmd.tokens);
    let (mat, _) = parse_mat_expr(&mut cur, state)?;

    let mut outfile: Option<String> = None;
    let mut var_names: Vec<String> = Vec::new();
    let mut names_vec: Option<Vec<String>> = None;
    let mut string_vars: Vec<String> = Vec::new();

    while !cur.at_end() {
        cur.match_punct('/');
        let Some(sub) = cur.word() else {
            cur.next();
            continue;
        };
        cur.match_assign();
        match sub.to_ascii_uppercase().as_str() {
            "OUTFILE" => {
                if cur.match_punct('*') {
                    outfile = Some("*".to_string());
                } else if let Some(s) = cur.string() {
                    outfile = Some(s.to_string());
                } else if let Some(w) = cur.word() {
                    outfile = Some(w.to_string());
                }
            }
            "VARIABLES" | "VAR" => {
                var_names = parse_ident_list(&mut cur);
            }
            "NAMES" => {
                let (m, _) = parse_mat_expr(&mut cur, state)?;
                names_vec = Some(m.to_strs());
            }
            "STRINGS" => {
                string_vars = parse_ident_list(&mut cur);
            }
            _ => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    cur.next();
                }
            }
        }
    }

    if let Some(path) = outfile {
        state.flush_save(rt)?;
        let cols_names: Vec<String> = if let Some(nv) = names_vec {
            nv.into_iter().take(mat.cols).collect()
        } else if !var_names.is_empty() {
            var_names.into_iter().take(mat.cols).collect()
        } else {
            (1..=mat.cols).map(|k| format!("COL{k}")).collect()
        };
        let mut final_names = cols_names;
        while final_names.len() < mat.cols {
            final_names.push(format!("COL{}", final_names.len() + 1));
        }
        let mut dict = Dictionary::default();
        let mut columns = Vec::with_capacity(mat.cols);
        for name in &final_names {
            let is_str = string_vars.iter().any(|s| s.eq_ignore_ascii_case(name));
            let mut var = if is_str {
                let mut v = Variable::new(name.clone(), VarType::String(8));
                v.print_format = Format::a(8);
                v.write_format = Format::a(8);
                v.measure = Measure::Nominal;
                v
            } else {
                let mut v = Variable::new(name.clone(), VarType::Numeric);
                v.print_format = Format::new(FormatKind::F, 8, 2);
                v.write_format = Format::new(FormatKind::F, 8, 2);
                v.measure = Measure::Scale;
                v
            };
            var.alignment = if is_str {
                stubhead_core::Alignment::Left
            } else {
                stubhead_core::Alignment::Right
            };
            columns.push(Column {
                values: if is_str {
                    ColumnValues::Str(Vec::new())
                } else {
                    ColumnValues::Num(Vec::new())
                },
            });
            dict.vars.push(var);
        }
        state.open_save = Some(OpenSave {
            outfile: path,
            dataset: Dataset {
                dict,
                columns,
                deleted: Vec::new(),
            },
        });
    }

    let save = state.open_save.as_mut().ok_or_else(|| {
        Error::semantic("MATRIX SAVE requires /OUTFILE on first SAVE".to_string())
    })?;
    for r in 0..mat.rows {
        for (c, col) in save.dataset.columns.iter_mut().enumerate() {
            let elem = if c < mat.cols {
                Some(mat.get(r, c))
            } else {
                None
            };
            match &mut col.values {
                ColumnValues::Num(v) => {
                    v.push(elem.map(|e| e.as_num()).unwrap_or(f64::NAN));
                }
                ColumnValues::Str(v) => {
                    v.push(elem.map(|e| e.as_str()));
                }
            }
        }
        save.dataset.dict.n_cases += 1;
    }
    Ok(())
}

fn exec_print(rt: &mut Runtime, state: &MatrixState, cmd: &Command) -> Result<()> {
    let mut cur = Cur::new(&cmd.tokens);
    let (mat, expr_name) = parse_mat_expr(&mut cur, state)?;
    let mut fmt = Format::new(FormatKind::F, 10, 2);
    let mut title = expr_name.unwrap_or_default();

    while !cur.at_end() {
        cur.match_punct('/');
        let Some(sub) = cur.word() else {
            cur.next();
            continue;
        };
        cur.match_assign();
        match sub.to_ascii_uppercase().as_str() {
            "FORMAT" => {
                if let Some(w) = cur.word() {
                    if let Ok(f) = parse_format_word(w) {
                        fmt = f;
                    }
                } else if let Some(s) = cur.string()
                    && let Ok(f) = parse_format_word(s)
                {
                    fmt = f;
                }
            }
            "TITLE" => {
                if let Some(s) = cur.string() {
                    title = s.to_string();
                }
            }
            _ => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    cur.next();
                }
            }
        }
    }

    let mut lines = Vec::new();
    if !title.is_empty() {
        lines.push(title);
    }
    let width = fmt.width as usize;
    for r in 0..mat.rows {
        let mut cells = Vec::with_capacity(mat.cols);
        for c in 0..mat.cols {
            let s = match mat.get(r, c) {
                MatElem::Num(x) => {
                    let raw = format_num(fmt, *x);
                    let char_len = raw.chars().count();
                    if char_len < width {
                        format!("{}{}", " ".repeat(width - char_len), raw)
                    } else {
                        raw
                    }
                }
                MatElem::Str(s) => s.clone(),
            };
            cells.push(s);
        }
        let line = cells.join(" ").trim_start().to_string();
        lines.push(line);
    }
    rt.session.emit(OutputItem::Text(lines.join("\n")));
    Ok(())
}

fn rowtype_prefix(rt: &str) -> &'static str {
    match rt.trim().to_ascii_uppercase().as_str() {
        "MEAN" => "MN",
        "STDDEV" | "SD" => "SD",
        "N" | "N_VECTOR" | "N_SCALAR" => "NC",
        "N_MATRIX" => "NM",
        "CORR" => "CR",
        "COV" => "CV",
        "COUNT" => "CN",
        "DFE" => "DF",
        "MSE" => "MS",
        "PROX" => "PR",
        "SSCP" => "SC",
        _ => "MA",
    }
}

fn canonical_rowtype(rt: &str) -> String {
    match rt.trim().to_ascii_uppercase().as_str() {
        "SD" => "STDDEV".to_string(),
        other => other.to_string(),
    }
}

fn exec_mget(rt: &mut Runtime, state: &mut MatrixState, cmd: &Command) -> Result<()> {
    let mut cur = Cur::new(&cmd.tokens);
    let mut file_path: Option<String> = None;
    let mut types_filter: Vec<String> = Vec::new();

    while !cur.at_end() {
        cur.match_punct('/');
        let Some(sub) = cur.word() else {
            cur.next();
            continue;
        };
        cur.match_assign();
        match sub.to_ascii_uppercase().as_str() {
            "FILE" => {
                if cur.match_punct('*') {
                    file_path = None;
                } else if let Some(s) = cur.string() {
                    file_path = Some(s.to_string());
                } else if let Some(w) = cur.word() {
                    file_path = Some(w.to_string());
                }
            }
            "TYPE" => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.match_punct(',') {
                        continue;
                    }
                    if let Some(w) = cur.word() {
                        types_filter.push(canonical_rowtype(w));
                    } else {
                        break;
                    }
                }
            }
            _ => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    cur.next();
                }
            }
        }
    }

    let dataset: Dataset = if let Some(ref path) = file_path {
        if let Some(saved) = rt.saved.get(path) {
            saved.clone()
        } else {
            crate::fsio::read_sav(rt.session, path)?
        }
    } else {
        rt.data().clone()
    };

    let rowtype_idx = dataset
        .dict
        .by_name("ROWTYPE_")
        .ok_or_else(|| Error::semantic("MGET: matrix file missing ROWTYPE_".to_string()))?;
    let varname_idx = dataset
        .dict
        .by_name("VARNAME_")
        .ok_or_else(|| Error::semantic("MGET: matrix file missing VARNAME_".to_string()))?;

    // Columns before ROWTYPE_ are split variables; between ROWTYPE_ and VARNAME_ are factors;
    // after VARNAME_ are continuous data variables.
    let split_indices: Vec<usize> = (0..rowtype_idx).collect();
    let factor_indices: Vec<usize> = ((rowtype_idx + 1)..varname_idx).collect();
    let data_indices: Vec<usize> = ((varname_idx + 1)..dataset.dict.vars.len()).collect();

    // Group consecutive rows by (split_vals, factor_vals, rowtype).
    struct MgetGroup {
        split_vals: Vec<String>,
        factor_vals: Vec<String>,
        factor_all_missing: bool,
        rowtype: String,
        rows: Vec<Vec<f64>>,
    }
    let mut groups: Vec<MgetGroup> = Vec::new();
    let n_cases = dataset.n_cases();
    for c in 0..n_cases {
        let rtype_raw = match dataset.value(rowtype_idx, c) {
            Some(Value::Str(s)) => s,
            _ => String::new(),
        };
        let rtype = canonical_rowtype(&rtype_raw);
        if !types_filter.is_empty() && !types_filter.iter().any(|t| t == &rtype) {
            continue;
        }
        let split_vals: Vec<String> = split_indices
            .iter()
            .map(|&idx| format_mget_key(&dataset, idx, c))
            .collect();
        let mut factor_vals: Vec<String> = Vec::with_capacity(factor_indices.len());
        let mut all_missing = true;
        for &idx in &factor_indices {
            let is_miss = match dataset.value(idx, c) {
                Some(Value::Num(x)) => x.is_nan(),
                None => true,
                Some(Value::Str(s)) => s.trim().is_empty(),
            };
            if !is_miss {
                all_missing = false;
            }
            factor_vals.push(format_mget_key(&dataset, idx, c));
        }
        let row_vals: Vec<f64> = data_indices
            .iter()
            .map(|&idx| match dataset.value(idx, c) {
                Some(Value::Num(x)) => x,
                _ => f64::NAN,
            })
            .collect();

        if let Some(last) = groups.last_mut()
            && last.split_vals == split_vals
            && last.factor_vals == factor_vals
            && last.rowtype == rtype
        {
            last.rows.push(row_vals);
        } else {
            groups.push(MgetGroup {
                split_vals,
                factor_vals,
                factor_all_missing: all_missing,
                rowtype: rtype,
                rows: vec![row_vals],
            });
        }
    }

    // Assign sequential split numbers and per-split factor cell numbers.
    let mut split_order: Vec<Vec<String>> = Vec::new();
    let mut factor_order_per_split: HashMap<usize, Vec<Vec<String>>> = HashMap::new();

    struct MgetSummaryRow {
        name: String,
        svals: Vec<String>,
        fvals: Vec<String>,
        nrows: usize,
        ncols: usize,
    }
    let mut summary_rows: Vec<MgetSummaryRow> = Vec::new();
    let ncols = data_indices.len();

    for grp in groups {
        let split_num = if !split_indices.is_empty() {
            if let Some(pos) = split_order.iter().position(|k| k == &grp.split_vals) {
                pos + 1
            } else {
                split_order.push(grp.split_vals.clone());
                split_order.len()
            }
        } else {
            0
        };
        let factor_num = if !factor_indices.is_empty() && !grp.factor_all_missing {
            let list = factor_order_per_split.entry(split_num).or_default();
            if let Some(pos) = list.iter().position(|k| k == &grp.factor_vals) {
                pos + 1
            } else {
                list.push(grp.factor_vals.clone());
                list.len()
            }
        } else {
            0
        };

        let mut name = rowtype_prefix(&grp.rowtype).to_string();
        if factor_num > 0 {
            name.push_str(&format!("F{factor_num}"));
        }
        if split_num > 0 {
            name.push_str(&format!("S{split_num}"));
        }

        let nrows = grp.rows.len();
        let mut flat = Vec::with_capacity(nrows * ncols);
        for row in grp.rows {
            for x in row {
                flat.push(MatElem::Num(x));
            }
        }
        let key = name.to_ascii_uppercase();
        if state.vars.contains_key(&key) {
            rt.emit_diag(
                cmd.line,
                "warning",
                &format!("MATRIX: Matrix data file contains variable with existing name {name}."),
            );
            continue;
        }
        state.vars.insert(key, Matrix::new(nrows, ncols, flat));
        summary_rows.push(MgetSummaryRow {
            name,
            svals: grp.split_vals,
            fvals: grp.factor_vals,
            nrows,
            ncols,
        });
    }

    if !summary_rows.is_empty() {
        let mut col_titles = vec![String::new()];
        if !split_indices.is_empty() {
            col_titles.push("Split Values".to_string());
            for _ in 1..split_indices.len() {
                col_titles.push(String::new());
            }
        }
        if !factor_indices.is_empty() {
            col_titles.push("Factors".to_string());
            for _ in 1..factor_indices.len() {
                col_titles.push(String::new());
            }
        }
        col_titles.push("Dimensions".to_string());
        col_titles.push(String::new());

        let mut table = Table::new("Matrix Variables Created by MGET", col_titles);

        let mut subheader = vec![Cell::Text(String::new())];
        for &idx in &split_indices {
            subheader.push(Cell::Text(dataset.dict.vars[idx].name.clone()));
        }
        for &idx in &factor_indices {
            subheader.push(Cell::Text(dataset.dict.vars[idx].name.clone()));
        }
        subheader.push(Cell::Text("Rows".to_string()));
        subheader.push(Cell::Text("Columns".to_string()));
        table.push_row(subheader);

        for MgetSummaryRow {
            name,
            svals,
            fvals,
            nrows,
            ncols,
        } in summary_rows
        {
            let mut row = vec![Cell::Text(name)];
            for sv in svals {
                row.push(Cell::Text(sv));
            }
            for fv in fvals {
                row.push(Cell::Text(fv));
            }
            row.push(Cell::Num(nrows as f64, 0));
            row.push(Cell::Num(ncols as f64, 0));
            table.push_row(row);
        }
        rt.session.emit(OutputItem::Table(table));
    }
    Ok(())
}

fn format_mget_key(dataset: &Dataset, idx: usize, case: usize) -> String {
    match dataset.value(idx, case) {
        Some(Value::Num(x)) if x.is_nan() => ".".to_string(),
        _ => format_cell(dataset, idx, case).trim().to_string(),
    }
}

fn exec_msave(rt: &mut Runtime, state: &mut MatrixState, cmd: &Command) -> Result<()> {
    let mut cur = Cur::new(&cmd.tokens);
    let (mat, _) = parse_mat_expr(&mut cur, state)?;

    let mut outfile: Option<String> = None;
    let mut rowtype = "CORR".to_string();
    let mut var_names: Option<Vec<String>> = None;
    let mut factor_vals: Option<Vec<f64>> = None;
    let mut fnames: Option<Vec<String>> = None;
    let mut split_vals: Option<Vec<f64>> = None;
    let mut snames: Option<Vec<String>> = None;

    while !cur.at_end() {
        cur.match_punct('/');
        let Some(sub) = cur.word() else {
            cur.next();
            continue;
        };
        cur.match_assign();
        match sub.to_ascii_uppercase().as_str() {
            "OUTFILE" => {
                if cur.match_punct('*') {
                    outfile = Some("*".to_string());
                } else if let Some(s) = cur.string() {
                    outfile = Some(s.to_string());
                } else if let Some(w) = cur.word() {
                    outfile = Some(w.to_string());
                }
            }
            "TYPE" => {
                if let Some(w) = cur.word() {
                    rowtype = canonical_rowtype(w);
                }
            }
            "VARIABLES" | "VAR" => {
                var_names = Some(parse_ident_list(&mut cur));
            }
            "FACTOR" => {
                let (m, _) = parse_mat_expr(&mut cur, state)?;
                factor_vals = Some(m.to_nums());
            }
            "FNAMES" => {
                fnames = Some(parse_ident_list(&mut cur));
            }
            "SPLIT" => {
                let (m, _) = parse_mat_expr(&mut cur, state)?;
                split_vals = Some(m.to_nums());
            }
            "SNAMES" => {
                snames = Some(parse_ident_list(&mut cur));
            }
            _ => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    cur.next();
                }
            }
        }
    }

    if let Some(path) = outfile {
        state.flush_msave(rt)?;
        let n_splits = split_vals.as_ref().map(|v| v.len()).unwrap_or(0);
        let n_factors = factor_vals.as_ref().map(|v| v.len()).unwrap_or(0);
        let split_names: Vec<String> = match snames {
            Some(list) => list.into_iter().take(n_splits).collect(),
            None => (1..=n_splits).map(|k| format!("SPL{k}")).collect(),
        };
        let factor_names: Vec<String> = match fnames {
            Some(list) => list.into_iter().take(n_factors).collect(),
            None => (1..=n_factors).map(|k| format!("FAC{k}")).collect(),
        };
        let cont_names: Vec<String> = match var_names {
            Some(list) => list.into_iter().take(mat.cols).collect(),
            None => (1..=mat.cols).map(|k| format!("COL{k}")).collect(),
        };

        let mut dict = Dictionary::default();
        let mut columns = Vec::new();
        let push_num = |dict: &mut Dictionary, columns: &mut Vec<Column>, name: &str| {
            let mut v = Variable::new(name.to_string(), VarType::Numeric);
            v.print_format = Format::new(FormatKind::F, 8, 2);
            v.write_format = v.print_format;
            v.measure = Measure::Scale;
            dict.vars.push(v);
            columns.push(Column {
                values: ColumnValues::Num(Vec::new()),
            });
        };
        let push_str = |dict: &mut Dictionary, columns: &mut Vec<Column>, name: &str| {
            let mut v = Variable::new(name.to_string(), VarType::String(8));
            v.print_format = Format::a(8);
            v.write_format = Format::a(8);
            v.measure = Measure::Nominal;
            v.alignment = stubhead_core::Alignment::Left;
            dict.vars.push(v);
            columns.push(Column {
                values: ColumnValues::Str(Vec::new()),
            });
        };

        for s in &split_names {
            push_num(&mut dict, &mut columns, s);
        }
        push_str(&mut dict, &mut columns, "ROWTYPE_");
        for f in &factor_names {
            push_num(&mut dict, &mut columns, f);
        }
        push_str(&mut dict, &mut columns, "VARNAME_");
        for c in &cont_names {
            push_num(&mut dict, &mut columns, c);
        }

        state.open_msave = Some(OpenMSave {
            outfile: path,
            dataset: Dataset {
                dict,
                columns,
                deleted: Vec::new(),
            },
            split_names,
            factor_names,
            var_names: cont_names,
            last_split: split_vals.clone().unwrap_or_default(),
            last_factor: factor_vals.clone().unwrap_or_default(),
        });
    }

    let msave = state.open_msave.as_mut().ok_or_else(|| {
        Error::semantic("MATRIX MSAVE requires /OUTFILE on first MSAVE".to_string())
    })?;
    if let Some(sv) = split_vals {
        msave.last_split = sv;
    }
    if let Some(fv) = factor_vals {
        msave.last_factor = fv;
    }

    let is_matrix_type = matches!(
        rowtype.as_str(),
        "CORR" | "COV" | "PROX" | "MAT" | "SSCP" | "N_MATRIX"
    );
    let n_splits = msave.split_names.len();
    let n_factors = msave.factor_names.len();
    let n_cont = msave.var_names.len();

    for r in 0..mat.rows {
        let mut col_idx = 0usize;
        for si in 0..n_splits {
            let val = msave.last_split.get(si).copied().unwrap_or(f64::NAN);
            if let ColumnValues::Num(v) = &mut msave.dataset.columns[col_idx].values {
                v.push(val);
            }
            col_idx += 1;
        }
        if let ColumnValues::Str(v) = &mut msave.dataset.columns[col_idx].values {
            v.push(Some(rowtype.clone()));
        }
        col_idx += 1;
        for fi in 0..n_factors {
            let val = msave.last_factor.get(fi).copied().unwrap_or(f64::NAN);
            if let ColumnValues::Num(v) = &mut msave.dataset.columns[col_idx].values {
                v.push(val);
            }
            col_idx += 1;
        }
        let varname = if is_matrix_type {
            msave.var_names.get(r).cloned().unwrap_or_default()
        } else {
            String::new()
        };
        if let ColumnValues::Str(v) = &mut msave.dataset.columns[col_idx].values {
            v.push(Some(varname));
        }
        col_idx += 1;
        for ci in 0..n_cont {
            let val = if ci < mat.cols {
                mat.get(r, ci).as_num()
            } else {
                f64::NAN
            };
            if let ColumnValues::Num(v) = &mut msave.dataset.columns[col_idx].values {
                v.push(val);
            }
            col_idx += 1;
        }
        msave.dataset.dict.n_cases += 1;
    }
    Ok(())
}
