//! MATRIX DATA: read correlation/covariance matrices into a dataset.

use stubhead_core::{
    ColumnValues, Command, Dataset, Error, Format, FormatKind, Measure, Result, VarType, Variable,
};

use crate::Runtime;
use crate::commands::Cur;
use crate::impls::column_for;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Triangle {
    Full,
    Lower,
    LowerNoDiag,
    Upper,
    UpperNoDiag,
}

struct Record {
    split_key: Vec<String>,
    factors: Vec<String>,
    rowtype: String,
    values: Vec<f64>,
    raw: Vec<String>,
}

pub fn matrix_data(rt: &mut Runtime, cmd: &Command) -> Result<()> {
    let mut cur = Cur::new(&cmd.tokens);
    if !cur.match_id("DATA") {
        return Err(Error::semantic("MATRIX DATA expected".to_string()));
    }
    let mut var_names: Vec<String> = Vec::new();
    let mut split: Vec<String> = Vec::new();
    let mut factors: Vec<String> = Vec::new();
    let mut contents: Vec<String> = Vec::new();
    let mut content_groups: Vec<Vec<String>> = Vec::new();
    let mut pooled_contents: Vec<String> = Vec::new();
    let mut within_contents: Vec<String> = Vec::new();
    let mut contents_explicit = false;
    let mut triangle = Triangle::Lower;
    let mut file: Option<String> = None;
    let mut n_sub: Option<f64> = None;
    let mut cells: Option<usize> = None;
    let mut cells_line: u32 = 0;

    while !cur.at_end() {
        cur.match_punct('/');
        if cur.match_id("VARIABLES") {
            cur.match_assign();
            while let Some(w) = cur.peek_word() {
                if cur.peek_punct('/') {
                    break;
                }
                let word = w.to_string();
                cur.next();
                if cur.match_id("TO") {
                    let end = cur.word().unwrap_or("");
                    var_names.extend(crate::commands::range_names(&word, end));
                } else {
                    var_names.push(word);
                }
            }
        } else if cur.match_id("FILE") {
            cur.match_assign();
            if let Some(s) = cur.string() {
                file = Some(s.to_string());
            } else if let Some(w) = cur.word() {
                file = Some(w.to_string());
            }
        } else if cur.match_id("SPLIT") {
            cur.match_assign();
            while let Some(w) = cur.peek_word() {
                if cur.peek_punct('/') {
                    break;
                }
                split.push(w.to_string());
                cur.next();
            }
        } else if cur.match_id("FACTORS") || cur.match_id("FACTOR") {
            cur.match_assign();
            while let Some(w) = cur.peek_word() {
                if cur.peek_punct('/') {
                    break;
                }
                factors.push(w.to_string());
                cur.next();
            }
        } else if cur.match_id("CONTENTS") || cur.match_id("CONTENT") {
            contents_explicit = true;
            cur.match_assign();
            loop {
                if cur.peek_punct('(') {
                    cur.next();
                    let mut group: Vec<String> = Vec::new();
                    while let Some(w) = cur.peek_word() {
                        if cur.peek_punct(')') {
                            break;
                        }
                        let normalised = normalise_rowtype(w);
                        group.push(normalised.clone());
                        contents.push(normalised.clone());
                        within_contents.push(normalised);
                        cur.next();
                    }
                    cur.match_punct(')');
                    content_groups.push(group);
                } else if let Some(w) = cur.peek_word() {
                    let normalised = normalise_rowtype(w);
                    contents.push(normalised.clone());
                    pooled_contents.push(normalised.clone());
                    content_groups.push(vec![normalised]);
                    cur.next();
                } else {
                    break;
                }
                if cur.at_end() || cur.peek_punct('/') {
                    break;
                }
            }
        } else if cur.match_id("FORMAT") {
            cur.match_assign();
            let mut layout = String::new();
            while let Some(w) = cur.peek_word() {
                let upper = w.to_ascii_uppercase();
                if upper == "LOWER" || upper == "UPPER" || upper == "FULL" {
                    layout = upper.clone();
                    if upper == "FULL" {
                        triangle = Triangle::Full;
                    } else if upper == "UPPER" {
                        triangle = Triangle::Upper;
                    } else if upper == "LOWER" {
                        triangle = Triangle::Lower;
                    }
                } else if upper == "DIAGONAL" {
                    triangle = match layout.as_str() {
                        "LOWER" => Triangle::Lower,
                        "UPPER" => Triangle::Upper,
                        _ => Triangle::Full,
                    };
                } else if upper == "NODIAGONAL" {
                    triangle = match layout.as_str() {
                        "LOWER" => Triangle::LowerNoDiag,
                        "UPPER" => Triangle::UpperNoDiag,
                        _ => Triangle::Full,
                    };
                } else {
                    break;
                }
                cur.next();
            }
        } else if cur.peek().is_some_and(|t| t.is_word("CELLS")) {
            cells_line = cur.peek().map(|t| t.line).unwrap_or(cmd.line);
            cur.next();
            cur.match_assign();
            cells = cur.number().map(|n| n as usize);
        } else if cur.match_id("N") {
            cur.match_assign();
            n_sub = cur.number();
            if n_sub.is_none() {
                while !cur.at_end() && !cur.peek_punct('/') {
                    cur.next();
                }
            }
        } else {
            cur.next();
        }
    }

    if var_names.is_empty() {
        return Err(Error::semantic(
            "MATRIX DATA requires VARIABLES".to_string(),
        ));
    }
    for name in var_names.iter_mut() {
        if name.eq_ignore_ascii_case("ROWTYPE_") {
            *name = "ROWTYPE_".to_string();
        } else if name.eq_ignore_ascii_case("VARNAME_") {
            *name = "VARNAME_".to_string();
        }
    }
    let rowtype_seen = var_names.iter().any(|n| n == "ROWTYPE_");
    if rowtype_seen && cells.is_some() {
        let line = if cells_line > 0 { cells_line } else { cmd.line };
        if let Some(src_line) = rt.source_lines.get(line.saturating_sub(1) as usize)
            && let Some(pos) = src_line.to_ascii_lowercase().find("cells")
        {
            rt.emit_diag_span(
                line,
                pos + 1,
                pos + 5,
                "warning",
                "MATRIX DATA: CELLS is ignored when VARIABLES includes ROWTYPE_.",
            );
        } else {
            rt.emit_diag(
                line,
                "warning",
                "MATRIX DATA: CELLS is ignored when VARIABLES includes ROWTYPE_.",
            );
        }
    }
    if contents.is_empty() {
        contents = vec![
            "MEAN".to_string(),
            "STDDEV".to_string(),
            "N".to_string(),
            "CORR".to_string(),
        ];
        content_groups = vec![
            vec!["MEAN".to_string()],
            vec!["STDDEV".to_string()],
            vec!["N".to_string()],
            vec!["CORR".to_string()],
        ];
    }

    let (lines, block_start_line): (Vec<String>, u32) = if let Some(path) = &file {
        let bytes = crate::fsio::read_bytes(rt.session, path)?;
        (
            String::from_utf8_lossy(&bytes)
                .replace("\r\n", "\n")
                .split('\n')
                .map(|l| l.to_string())
                .collect(),
            1,
        )
    } else {
        let idx = rt.block_cursor;
        rt.block_cursor += 1;
        rt.blocks
            .get(idx)
            .map(|b| (b.lines.clone(), b.start_line))
            .unwrap_or_default()
    };

    let split_count = split.len();
    let explicit_split = split
        .iter()
        .all(|name| var_names.iter().any(|v| v.eq_ignore_ascii_case(name)));
    let _split_fields = if explicit_split { split_count } else { 0 };
    let factor_count = factors.len();
    let mut data_vars: Vec<String> = Vec::new();
    for name in &var_names {
        if name == "ROWTYPE_"
            || name == "VARNAME_"
            || split.iter().any(|s| s.eq_ignore_ascii_case(name))
            || factors.iter().any(|s| s.eq_ignore_ascii_case(name))
        {
            continue;
        }
        data_vars.push(name.clone());
    }
    let n = data_vars.len();

    // Layout of non-data fields, in the order they were declared.
    #[derive(Clone, Copy)]
    enum Special {
        Split(usize),
        Factor(usize),
        RowType,
    }
    let mut layout: Vec<Special> = Vec::new();
    for name in &var_names {
        if name == "ROWTYPE_" {
            if rowtype_seen {
                layout.push(Special::RowType);
            }
        } else if name == "VARNAME_" {
            continue;
        } else if let Some(pos) = split.iter().position(|s| s.eq_ignore_ascii_case(name)) {
            if explicit_split {
                layout.push(Special::Split(pos));
            }
        } else if let Some(pos) = factors.iter().position(|s| s.eq_ignore_ascii_case(name)) {
            layout.push(Special::Factor(pos));
        }
    }

    let mut records: Vec<Record> = Vec::new();
    let mut warned_unexpected: Vec<(bool, String)> = Vec::new();
    for (line_offset, line) in lines.iter().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let fields = split_matrix_line(line);
        if fields.len() < layout.len() {
            continue;
        }
        let mut split_key: Vec<String> = vec![String::new(); split_count];
        let mut factor_vals: Vec<String> = vec![String::new(); factor_count];
        let mut rowtype = String::new();
        let mut idx = 0usize;
        for special in &layout {
            let field = fields[idx].trim().to_string();
            idx += 1;
            match special {
                Special::Split(i) => {
                    if *i < split_key.len() {
                        split_key[*i] = field;
                    }
                }
                Special::Factor(i) => {
                    if *i < factor_vals.len() {
                        factor_vals[*i] = field;
                    }
                }
                Special::RowType => {
                    let normalised = normalise_rowtype(&field);
                    if normalised == "UNKNOWN" {
                        return Err(Error::semantic(format!(
                            "unknown MATRIX DATA row type {field}"
                        )));
                    }
                    rowtype = normalised;
                }
            }
        }
        if contents_explicit && rowtype_seen && factor_count > 0 && !rowtype.is_empty() {
            let is_pooled = factor_vals
                .iter()
                .all(|f| f.trim() == "." || f.trim().is_empty());
            let expected_list = if is_pooled {
                &pooled_contents
            } else {
                &within_contents
            };
            if !expected_list.iter().any(|c| c == &rowtype) {
                let key = (is_pooled, rowtype.clone());
                if !warned_unexpected.contains(&key) {
                    warned_unexpected.push(key);
                    let kind_str = if is_pooled { "pooled" } else { "with-factors" };
                    let src_line = block_start_line + line_offset as u32;
                    rt.emit_diag(
                        src_line,
                        "warning",
                        &format!(
                            "Data contains {kind_str} row type {rowtype} not included in CONTENTS."
                        ),
                    );
                }
            }
        }
        let values: Vec<f64> = fields[idx..]
            .iter()
            .map(|s| parse_matrix_number(s))
            .collect();
        records.push(Record {
            split_key,
            factors: factor_vals,
            rowtype,
            values,
            raw: fields.clone(),
        });
    }

    // Dictionary: split variables first, then ROWTYPE_/VARNAME_, then data.
    let mut dict = stubhead_core::Dictionary::default();
    let mut columns: Vec<stubhead_core::Column> = Vec::new();
    let push_var = |dict: &mut stubhead_core::Dictionary,
                    columns: &mut Vec<stubhead_core::Column>,
                    var: Variable| {
        columns.push(column_for(&var));
        dict.vars.push(var);
    };
    for name in &split {
        let mut v = Variable::new(name.clone(), VarType::Numeric);
        v.print_format = Format::new(FormatKind::F, 4, 0);
        v.write_format = v.print_format;
        v.measure = Measure::Nominal;
        push_var(&mut dict, &mut columns, v);
    }
    let mut rowtype_var = Variable::new("ROWTYPE_", VarType::String(8));
    rowtype_var.print_format = Format::a(8);
    rowtype_var.write_format = Format::a(8);
    rowtype_var.measure = Measure::Nominal;
    rowtype_var.alignment = stubhead_core::Alignment::Left;
    push_var(&mut dict, &mut columns, rowtype_var);
    for name in &factors {
        let mut v = Variable::new(name.clone(), VarType::Numeric);
        v.print_format = Format::new(FormatKind::F, 4, 0);
        v.write_format = v.print_format;
        v.measure = Measure::Nominal;
        push_var(&mut dict, &mut columns, v);
    }
    let mut varname_var = Variable::new("VARNAME_", VarType::String(8));
    varname_var.print_format = Format::a(8);
    varname_var.write_format = Format::a(8);
    varname_var.measure = Measure::Nominal;
    varname_var.alignment = stubhead_core::Alignment::Left;
    push_var(&mut dict, &mut columns, varname_var);
    for name in &data_vars {
        let mut v = Variable::new(name.clone(), VarType::Numeric);
        v.print_format = Format::new(FormatKind::F, 10, 4);
        v.write_format = v.print_format;
        v.measure = Measure::Scale;
        push_var(&mut dict, &mut columns, v);
    }
    dict.split = split.iter().filter_map(|name| dict.by_name(name)).collect();

    let mut rows: Vec<Row> = Vec::new();
    let corr_rows_needed = |triangle: Triangle| match triangle {
        Triangle::Full | Triangle::Lower | Triangle::Upper => n,
        Triangle::LowerNoDiag | Triangle::UpperNoDiag => n.saturating_sub(1),
    };
    let make_row = |split_values: &[String],
                    rowtype: &str,
                    varname: &str,
                    factors: &[String],
                    values: &[f64]| {
        #[allow(clippy::field_reassign_with_default)]
        let mut row = Row::default();
        row.split = split_values.to_vec();
        row.rowtype = rowtype.to_string();
        row.varname = varname.to_string();
        row.factors = factors
            .iter()
            .map(|f| {
                let t = f.trim();
                if t == "." || t.is_empty() {
                    crate::expr::Val::Sysmis
                } else if let Ok(x) = t.parse::<f64>() {
                    crate::expr::Val::Num(x)
                } else {
                    crate::expr::Val::Str(t.to_string())
                }
            })
            .collect();
        row.values = values.to_vec();
        row
    };

    if rowtype_seen {
        // Group records into cells by split and factor values.
        let mut groups: Vec<(Vec<String>, Vec<Record>)> = Vec::new();
        for record in records {
            let mut key = record.split_key.clone();
            key.extend(record.factors.iter().cloned());
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, list)) => list.push(record),
                None => groups.push((key, vec![record])),
            }
        }
        if groups.is_empty() {
            groups.push((Vec::new(), Vec::new()));
        }
        for (group_index, (key, group)) in groups.iter().enumerate() {
            let split_values: Vec<String> = if explicit_split {
                key.iter().take(split_count).cloned().collect()
            } else {
                split
                    .iter()
                    .map(|_| format!("{}", group_index + 1))
                    .collect()
            };
            let factor_values: Vec<String> = key
                .iter()
                .skip(if explicit_split { split_count } else { 0 })
                .take(factor_count)
                .cloned()
                .collect();
            let mut mat_type: Option<String> = None;
            let mut mat_rows: Vec<&Record> = Vec::new();
            let flush_mat = |rows: &mut Vec<Row>,
                             mat_type: &mut Option<String>,
                             mat_rows: &mut Vec<&Record>| {
                if let Some(mtype) = mat_type.take() {
                    let fill_diag = mtype == "CORR";
                    let matrix = build_matrix_opt(mat_rows, n, triangle, fill_diag);
                    for (i, name) in data_vars.iter().enumerate() {
                        rows.push(make_row(
                            &split_values,
                            &mtype,
                            name,
                            &factor_values,
                            &matrix[i],
                        ));
                    }
                    mat_rows.clear();
                }
            };
            if let Some(n_obs) = n_sub
                && (!contents.iter().any(|c| c == "N") || !group.iter().any(|r| r.rowtype == "N"))
            {
                rows.push(make_row(
                    &split_values,
                    "N",
                    "",
                    &factor_values,
                    &vec![n_obs; n],
                ));
            }
            for record in group {
                let is_mat = matches!(
                    record.rowtype.as_str(),
                    "CORR" | "COV" | "PROX" | "SSCP" | "MAT"
                );
                if is_mat {
                    if mat_type.as_deref() != Some(record.rowtype.as_str()) {
                        flush_mat(&mut rows, &mut mat_type, &mut mat_rows);
                        mat_type = Some(record.rowtype.clone());
                    }
                    mat_rows.push(record);
                    continue;
                }
                flush_mat(&mut rows, &mut mat_type, &mut mat_rows);
                rows.push(make_row(
                    &split_values,
                    &record.rowtype,
                    "",
                    &record.factors,
                    &record.values,
                ));
            }
            flush_mat(&mut rows, &mut mat_type, &mut mat_rows);
        }
    } else if let Some(cell_count) = cells {
        // CELLS=n: scalar rows are interleaved by content/cell; CORR rows are
        // shared, carry a missing factor and are just raw numbers.
        let scalar_contents: Vec<&String> =
            contents.iter().filter(|c| c.as_str() != "CORR").collect();
        let has_corr = contents.iter().any(|c| c == "CORR");
        let per_cell = scalar_contents.len();
        let scalar_rows = cell_count * per_cell;
        let scalar_records: Vec<&Record> = records.iter().take(scalar_rows).collect();
        let shared_corr: Vec<CorrRecord> = records
            .iter()
            .skip(scalar_rows)
            .map(|r| CorrRecord {
                values: r
                    .raw
                    .iter()
                    .map(|s| s.trim().parse::<f64>().unwrap_or(f64::NAN))
                    .collect(),
            })
            .collect();
        let _ = per_cell;
        let mut cursor = 0usize;
        if let Some(n_obs) = n_sub {
            for cell in 0..cell_count {
                let split_values: Vec<String> = if explicit_split {
                    Vec::new()
                } else {
                    split.iter().map(|_| format!("{}", cell + 1)).collect()
                };
                rows.push(make_row(
                    &split_values,
                    "N",
                    "",
                    &vec![".".to_string(); factor_count],
                    &vec![n_obs; n],
                ));
            }
        }
        for group in &content_groups {
            for cell in 0..cell_count {
                for content in group {
                    if let Some(record) = scalar_records.get(cursor) {
                        cursor += 1;
                        let split_values: Vec<String> = if explicit_split {
                            record.split_key.clone()
                        } else {
                            split.iter().map(|_| format!("{}", cell + 1)).collect()
                        };
                        rows.push(make_row(
                            &split_values,
                            content,
                            "",
                            &record.factors,
                            &record.values,
                        ));
                    }
                }
            }
        }
        let _ = scalar_contents;
        if has_corr {
            let needed = corr_rows_needed(triangle);
            let slice: Vec<&CorrRecord> = shared_corr.iter().take(needed).collect();
            let matrix = build_matrix_corr(&slice, n, triangle);
            let split_values: Vec<String> = if explicit_split {
                Vec::new()
            } else {
                split.iter().map(|_| "1".to_string()).collect()
            };
            for (i, name) in data_vars.iter().enumerate() {
                rows.push(make_row(
                    &split_values,
                    "CORR",
                    name,
                    &vec![".".to_string(); factor_count],
                    &matrix[i],
                ));
            }
        }
    } else {
        // No CELLS: each cell is a contiguous block of contents (+ CORR).
        let mut cursor = 0usize;
        let mut cell_index = 0usize;
        while cursor < records.len() {
            let mut produced = false;
            if let Some(n_obs) = n_sub
                && !contents.iter().any(|c| c == "N")
            {
                let split_values: Vec<String> = if explicit_split {
                    records
                        .get(cursor)
                        .map(|r| r.split_key.clone())
                        .unwrap_or_default()
                } else {
                    split
                        .iter()
                        .map(|_| format!("{}", cell_index + 1))
                        .collect()
                };
                rows.push(make_row(
                    &split_values,
                    "N",
                    "",
                    &vec![".".to_string(); factor_count],
                    &vec![n_obs; n],
                ));
            }
            for content in &contents {
                if content == "CORR" {
                    let needed = corr_rows_needed(triangle);
                    let slice: Vec<&Record> = records.iter().skip(cursor).take(needed).collect();
                    cursor += needed;
                    if slice.is_empty() {
                        continue;
                    }
                    let matrix = build_matrix(&slice, n, triangle);
                    let split_values: Vec<String> = if explicit_split {
                        slice
                            .first()
                            .map(|r| r.split_key.clone())
                            .unwrap_or_default()
                    } else {
                        split
                            .iter()
                            .map(|_| format!("{}", cell_index + 1))
                            .collect()
                    };
                    for (i, name) in data_vars.iter().enumerate() {
                        rows.push(make_row(
                            &split_values,
                            "CORR",
                            name,
                            &vec![".".to_string(); factor_count],
                            &matrix[i],
                        ));
                    }
                    produced = true;
                } else if let Some(record) = records.get(cursor) {
                    cursor += 1;
                    let split_values: Vec<String> = if explicit_split {
                        record.split_key.clone()
                    } else {
                        split
                            .iter()
                            .map(|_| format!("{}", cell_index + 1))
                            .collect()
                    };
                    rows.push(make_row(
                        &split_values,
                        content,
                        "",
                        &record.factors,
                        &record.values,
                    ));
                    produced = true;
                }
            }
            if !produced {
                break;
            }
            cell_index += 1;
        }
    }

    let n_cases = rows.len();
    dict.n_cases = n_cases;
    let mut data = Dataset {
        dict,
        columns,
        deleted: Vec::new(),
    };
    for (case, row) in rows.iter().enumerate() {
        let mut col = 0usize;
        for value in &row.split {
            if let Ok(x) = value.trim().parse::<f64>() {
                crate::set_case_value(&mut data, col, case, crate::expr::Val::Num(x));
            } else {
                crate::set_case_value(
                    &mut data,
                    col,
                    case,
                    crate::expr::Val::Str(value.trim().to_string()),
                );
            }
            col += 1;
        }
        crate::set_case_value(
            &mut data,
            col,
            case,
            crate::expr::Val::Str(row.rowtype.clone()),
        );
        col += 1;
        for factor in &row.factors {
            crate::set_case_value(&mut data, col, case, factor.clone());
            col += 1;
        }
        if row.varname.is_empty() {
            crate::set_case_value(&mut data, col, case, crate::expr::Val::Sysmis);
        } else {
            crate::set_case_value(
                &mut data,
                col,
                case,
                crate::expr::Val::Str(row.varname.clone()),
            );
        }
        col += 1;
        for i in 0..n {
            let value = row.values.get(i).copied();
            crate::set_case_value(
                &mut data,
                col + i,
                case,
                value
                    .map(crate::expr::Val::Num)
                    .unwrap_or(crate::expr::Val::Sysmis),
            );
        }
    }
    rt.leave_named_dataset()?;
    crate::impls::install_matrix_dataset(rt, data);
    Ok(())
}

#[derive(Default)]
struct CorrRecord {
    values: Vec<f64>,
}

#[derive(Default)]
struct Row {
    split: Vec<String>,
    rowtype: String,
    varname: String,
    factors: Vec<crate::expr::Val>,
    values: Vec<f64>,
}

fn normalise_rowtype(raw: &str) -> String {
    let upper = raw
        .trim()
        .trim_matches('\'')
        .trim_matches('"')
        .to_ascii_uppercase();
    if upper.starts_with("N_") || upper == "N" {
        return "N".to_string();
    }
    match upper.as_str() {
        "MEAN" => "MEAN".to_string(),
        "SD" | "STDDEV" => "STDDEV".to_string(),
        "CORR" | "COR" => "CORR".to_string(),
        "COV" | "COVARIANCE" => "COV".to_string(),
        "PROX" | "SIG" | "COUNT" | "DFE" | "MSE" | "SSCP" | "MAT" => upper,
        _ => "UNKNOWN".to_string(),
    }
}

fn split_matrix_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut fields: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == ',') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] == '\'' || chars[i] == '"' {
            let q = chars[i];
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != q {
                s.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            fields.push(s);
            continue;
        }
        let mut tok = String::new();
        // Leading '+' or '-' starts a signed number token.
        if chars[i] == '+' || chars[i] == '-' {
            tok.push(chars[i]);
            i += 1;
        }
        let mut saw_digit = false;
        let mut saw_alpha = false;
        while i < chars.len() {
            let c = chars[i];
            if c.is_whitespace() || c == ',' {
                break;
            }
            if c == '+' || c == '-' {
                // Only part of the same token if it is an exponent sign immediately after e/E/d/D
                // inside a numeric token (i.e. we already saw a digit before e/E/d/D).
                let prev = tok.chars().last();
                if saw_digit && matches!(prev, Some('e' | 'E' | 'd' | 'D')) {
                    tok.push(c);
                    i += 1;
                    continue;
                }
                break;
            }
            if c.is_ascii_digit() {
                saw_digit = true;
            } else if c.is_ascii_alphabetic() {
                saw_alpha = true;
            }
            tok.push(c);
            i += 1;
            let _ = saw_alpha;
        }
        if !tok.is_empty() {
            fields.push(tok);
        }
    }
    fields
}

fn parse_matrix_number(raw: &str) -> f64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return f64::NAN;
    }
    if let Ok(v) = trimmed.parse::<f64>() {
        return v;
    }
    let normalized = trimmed.replace(['d', 'D'], "e");
    normalized.parse::<f64>().unwrap_or(f64::NAN)
}

fn build_matrix_opt(
    rows: &[&Record],
    n: usize,
    triangle: Triangle,
    fill_diag: bool,
) -> Vec<Vec<f64>> {
    let mut matrix = vec![vec![f64::NAN; n]; n];
    for (i, row) in rows.iter().enumerate() {
        if i >= n {
            break;
        }
        for (j, value) in row.values.iter().enumerate() {
            let (r, c) = match triangle {
                Triangle::Full => (i, j),
                Triangle::Lower => (i, j),
                Triangle::LowerNoDiag => (i + 1, j),
                Triangle::Upper => (i, i + j),
                Triangle::UpperNoDiag => (i, i + 1 + j),
            };
            if r < n && c < n {
                matrix[r][c] = *value;
                if triangle != Triangle::Full {
                    matrix[c][r] = *value;
                }
            }
        }
        if fill_diag
            && matches!(triangle, Triangle::Lower | Triangle::Upper)
            && row.values.len() <= i
        {
            matrix[i][i] = 1.0;
        }
    }
    if fill_diag {
        for i in 0..n {
            if matrix[i][i].is_nan() {
                matrix[i][i] = 1.0;
            }
        }
    }
    matrix
}

/// SPSS `MCONVERT`: convert between covariance and correlation+stddev matrices.
pub fn mconvert(rt: &mut Runtime, cmd: &Command) -> Result<()> {
    rt.flush()?;
    let mut cur = Cur::new(&cmd.tokens);
    let mut in_file: Option<String> = None;
    let mut out_file: Option<String> = None;
    let mut append = false;

    while !cur.at_end() {
        cur.match_punct('/');
        let Some(w) = cur.word() else {
            cur.next();
            continue;
        };
        match w.to_ascii_uppercase().as_str() {
            "MATRIX" => {
                cur.match_assign();
            }
            "IN" => {
                if cur.match_punct('(') {
                    if cur.match_punct('*') {
                        in_file = None;
                    } else if let Some(s) = cur.string() {
                        in_file = Some(s.to_string());
                    } else if let Some(id) = cur.word() {
                        in_file = Some(id.to_string());
                    }
                    while !cur.at_end() && !cur.match_punct(')') {
                        cur.next();
                    }
                }
            }
            "OUT" => {
                if cur.match_punct('(') {
                    if cur.match_punct('*') {
                        out_file = None;
                    } else if let Some(s) = cur.string() {
                        out_file = Some(s.to_string());
                    } else if let Some(id) = cur.word() {
                        out_file = Some(id.to_string());
                    }
                    while !cur.at_end() && !cur.match_punct(')') {
                        cur.next();
                    }
                }
            }
            "APPEND" => append = true,
            "REPLACE" => append = false,
            _ => {}
        }
    }

    let input: Dataset = if let Some(ref path) = in_file {
        if let Some(saved) = rt.saved.get(path) {
            saved.clone()
        } else {
            crate::fsio::read_sav(rt.session, path)?
        }
    } else {
        rt.data().clone()
    };

    let rowtype_idx = input
        .dict
        .by_name("ROWTYPE_")
        .ok_or_else(|| Error::semantic("MCONVERT: matrix file missing ROWTYPE_".to_string()))?;
    let varname_idx = input
        .dict
        .by_name("VARNAME_")
        .ok_or_else(|| Error::semantic("MCONVERT: matrix file missing VARNAME_".to_string()))?;

    let split_indices: Vec<usize> = (0..rowtype_idx).collect();
    let factor_indices: Vec<usize> = ((rowtype_idx + 1)..varname_idx).collect();
    let data_indices: Vec<usize> = ((varname_idx + 1)..input.dict.vars.len()).collect();
    let data_names: Vec<String> = data_indices
        .iter()
        .map(|&idx| input.dict.vars[idx].name.clone())
        .collect();
    let nvars = data_indices.len();

    #[derive(Clone)]
    struct MatRow {
        splits: Vec<stubhead_core::Value>,
        factors: Vec<stubhead_core::Value>,
        rowtype: String,
        varname: String,
        vals: Vec<f64>,
    }

    let n_cases = input.n_cases();
    let mut all_rows: Vec<MatRow> = Vec::with_capacity(n_cases);
    for c in 0..n_cases {
        let splits: Vec<stubhead_core::Value> = split_indices
            .iter()
            .map(|&idx| {
                input
                    .value(idx, c)
                    .unwrap_or(stubhead_core::Value::Num(f64::NAN))
            })
            .collect();
        let factors: Vec<stubhead_core::Value> = factor_indices
            .iter()
            .map(|&idx| {
                input
                    .value(idx, c)
                    .unwrap_or(stubhead_core::Value::Num(f64::NAN))
            })
            .collect();
        let rowtype = match input.value(rowtype_idx, c) {
            Some(stubhead_core::Value::Str(s)) => normalise_rowtype(&s),
            _ => String::new(),
        };
        let varname = match input.value(varname_idx, c) {
            Some(stubhead_core::Value::Str(s)) => s.trim().to_string(),
            _ => String::new(),
        };
        let vals: Vec<f64> = data_indices
            .iter()
            .map(|&idx| match input.value(idx, c) {
                Some(stubhead_core::Value::Num(x)) => x,
                _ => f64::NAN,
            })
            .collect();
        all_rows.push(MatRow {
            splits,
            factors,
            rowtype,
            varname,
            vals,
        });
    }

    // Group consecutive rows by (split, factor) key.
    let key_of = |r: &MatRow| -> Vec<String> {
        let mut k = Vec::new();
        for v in r.splits.iter().chain(r.factors.iter()) {
            match v {
                stubhead_core::Value::Num(x) if x.is_nan() => k.push(".".to_string()),
                stubhead_core::Value::Num(x) => k.push(format!("{x}")),
                stubhead_core::Value::Str(s) => k.push(s.trim().to_string()),
            }
        }
        k
    };

    let mut groups: Vec<Vec<MatRow>> = Vec::new();
    let mut last_key: Option<Vec<String>> = None;
    for r in all_rows {
        let k = key_of(&r);
        if last_key.as_ref() == Some(&k) {
            if let Some(g) = groups.last_mut() {
                g.push(r);
            }
        } else {
            last_key = Some(k);
            groups.push(vec![r]);
        }
    }

    let mut out_rows: Vec<MatRow> = Vec::new();
    for grp in groups {
        let sample_splits = grp[0].splits.clone();
        let sample_factors = grp[0].factors.clone();
        let cov_rows: Vec<&MatRow> = grp.iter().filter(|r| r.rowtype == "COV").collect();
        let corr_rows: Vec<&MatRow> = grp.iter().filter(|r| r.rowtype == "CORR").collect();
        let sd_row: Option<&MatRow> = grp.iter().find(|r| r.rowtype == "STDDEV");

        if !cov_rows.is_empty() && corr_rows.is_empty() {
            // Convert COV -> CORR + STDDEV.
            let mut sds = vec![f64::NAN; nvars];
            for i in 0..nvars {
                let diag = cov_rows
                    .get(i)
                    .and_then(|r| r.vals.get(i))
                    .copied()
                    .unwrap_or(f64::NAN);
                if diag >= 0.0 {
                    sds[i] = diag.sqrt();
                }
            }
            if append {
                for r in &grp {
                    out_rows.push((*r).clone());
                }
            } else {
                for r in &grp {
                    if r.rowtype != "COV" {
                        out_rows.push((*r).clone());
                    }
                }
            }
            for i in 0..nvars {
                let mut cvals = vec![f64::NAN; nvars];
                for j in 0..nvars {
                    if i == j {
                        cvals[j] = 1.0;
                    } else {
                        let cov_ij = cov_rows
                            .get(i)
                            .and_then(|r| r.vals.get(j))
                            .copied()
                            .unwrap_or(f64::NAN);
                        let denom = sds[i] * sds[j];
                        if denom > 0.0 && cov_ij.is_finite() {
                            cvals[j] = cov_ij / denom;
                        }
                    }
                }
                out_rows.push(MatRow {
                    splits: sample_splits.clone(),
                    factors: sample_factors.clone(),
                    rowtype: "CORR".to_string(),
                    varname: data_names[i].clone(),
                    vals: cvals,
                });
            }
            if sd_row.is_none() {
                out_rows.push(MatRow {
                    splits: sample_splits.clone(),
                    factors: sample_factors.clone(),
                    rowtype: "STDDEV".to_string(),
                    varname: String::new(),
                    vals: sds,
                });
            }
        } else if !corr_rows.is_empty()
            && cov_rows.is_empty()
            && let Some(sd) = sd_row
        {
            // Convert CORR + STDDEV -> COV.
            if append {
                for r in &grp {
                    out_rows.push((*r).clone());
                }
            } else {
                for r in &grp {
                    if r.rowtype != "CORR" {
                        out_rows.push((*r).clone());
                    }
                }
            }
            for i in 0..nvars {
                let mut cvals = vec![f64::NAN; nvars];
                for j in 0..nvars {
                    let corr_ij = corr_rows
                        .get(i)
                        .and_then(|r| r.vals.get(j))
                        .copied()
                        .unwrap_or(f64::NAN);
                    let si = sd.vals.get(i).copied().unwrap_or(f64::NAN);
                    let sj = sd.vals.get(j).copied().unwrap_or(f64::NAN);
                    if corr_ij.is_finite() && si.is_finite() && sj.is_finite() {
                        cvals[j] = corr_ij * si * sj;
                    }
                }
                out_rows.push(MatRow {
                    splits: sample_splits.clone(),
                    factors: sample_factors.clone(),
                    rowtype: "COV".to_string(),
                    varname: data_names[i].clone(),
                    vals: cvals,
                });
            }
        } else {
            for r in grp {
                out_rows.push(r);
            }
        }
    }

    // Build output dataset with the exact same dictionary as input.
    let mut out_ds = Dataset {
        dict: input.dict.clone(),
        columns: input.dict.vars.iter().map(column_for).collect(),
        deleted: Vec::new(),
    };
    out_ds.dict.n_cases = out_rows.len();
    for r in out_rows {
        for (si, &col_idx) in split_indices.iter().enumerate() {
            push_value(&mut out_ds.columns[col_idx], &r.splits[si]);
        }
        if let ColumnValues::Str(v) = &mut out_ds.columns[rowtype_idx].values {
            v.push(Some(r.rowtype));
        }
        for (fi, &col_idx) in factor_indices.iter().enumerate() {
            push_value(&mut out_ds.columns[col_idx], &r.factors[fi]);
        }
        if let ColumnValues::Str(v) = &mut out_ds.columns[varname_idx].values {
            v.push(Some(r.varname));
        }
        for (di, &col_idx) in data_indices.iter().enumerate() {
            if let ColumnValues::Num(v) = &mut out_ds.columns[col_idx].values {
                v.push(r.vals.get(di).copied().unwrap_or(f64::NAN));
            }
        }
    }

    if let Some(path) = out_file {
        crate::fsio::check(rt.session, stubhead_core::FileOp::Write, &path)?;
        rt.saved.insert(path.clone(), out_ds.clone());
        let _ = crate::fsio::write_sav(rt.session, &path, &out_ds);
    } else {
        crate::impls::install_matrix_dataset(rt, out_ds);
    }
    Ok(())
}

fn push_value(col: &mut stubhead_core::Column, val: &stubhead_core::Value) {
    match (&mut col.values, val) {
        (ColumnValues::Num(v), stubhead_core::Value::Num(x)) => v.push(*x),
        (ColumnValues::Num(v), _) => v.push(f64::NAN),
        (ColumnValues::Str(v), stubhead_core::Value::Str(s)) => v.push(Some(s.clone())),
        (ColumnValues::Str(v), _) => v.push(None),
    }
}

fn build_matrix_corr(rows: &[&CorrRecord], n: usize, triangle: Triangle) -> Vec<Vec<f64>> {
    let mut matrix = vec![vec![f64::NAN; n]; n];
    for (i, row) in rows.iter().enumerate() {
        if i >= n {
            break;
        }
        for (j, value) in row.values.iter().enumerate() {
            let (r, c) = match triangle {
                Triangle::Full => (i, j),
                Triangle::Lower | Triangle::LowerNoDiag => (i, j),
                Triangle::Upper => (i, i + j),
                Triangle::UpperNoDiag => (i, i + 1 + j),
            };
            if r < n && c < n {
                matrix[r][c] = *value;
                matrix[c][r] = *value;
            }
        }
        if matches!(triangle, Triangle::Lower | Triangle::Upper) && row.values.len() <= i {
            matrix[i][i] = 1.0;
        }
    }
    for i in 0..n {
        if matrix[i][i].is_nan() {
            matrix[i][i] = 1.0;
        }
    }
    matrix
}

fn build_matrix(rows: &[&Record], n: usize, triangle: Triangle) -> Vec<Vec<f64>> {
    let mut matrix = vec![vec![f64::NAN; n]; n];
    for (i, row) in rows.iter().enumerate() {
        if i >= n {
            break;
        }
        for (j, value) in row.values.iter().enumerate() {
            let (r, c) = match triangle {
                Triangle::Full => (i, j),
                Triangle::Lower => (i, j),
                Triangle::LowerNoDiag => (i + 1, j),
                Triangle::Upper => (i, i + j),
                Triangle::UpperNoDiag => (i, i + 1 + j),
            };
            if r < n && c < n {
                matrix[r][c] = *value;
                if triangle != Triangle::Full {
                    matrix[c][r] = *value;
                }
            }
        }
        if matches!(triangle, Triangle::Lower | Triangle::Upper) && row.values.len() <= i {
            matrix[i][i] = 1.0;
        }
    }
    for i in 0..n {
        if matrix[i][i].is_nan() {
            matrix[i][i] = 1.0;
        }
    }
    matrix
}

/// Implement `DEBUG MATRIX READ.` used by PSPP's matrix reader conformance tests.
pub fn debug_matrix_read(rt: &mut Runtime, cmd: &Command) -> Result<()> {
    use stubhead_core::{Cell, OutputItem, Table, Value};

    rt.flush()?;
    let ds = rt.data().clone();
    let Some(rowtype_idx) = ds.dict.by_name("ROWTYPE_") else {
        return Ok(());
    };
    let Some(varname_idx) = ds.dict.by_name("VARNAME_") else {
        return Ok(());
    };
    let data_indices: Vec<usize> = ((varname_idx + 1)..ds.dict.vars.len()).collect();
    let var_names: Vec<String> = data_indices
        .iter()
        .map(|&i| ds.dict.vars[i].name.clone())
        .collect();
    let n_cols = data_indices.len();

    let mut corr_rows: Vec<(String, Vec<f64>)> = Vec::new();
    let mut cov_rows: Vec<(String, Vec<f64>)> = Vec::new();
    let mut n_row: Option<Vec<f64>> = None;
    let mut mean_row: Option<Vec<f64>> = None;
    let mut stddev_row: Option<Vec<f64>> = None;

    for c in 0..ds.n_cases() {
        let rt_str = match ds.value(rowtype_idx, c) {
            Some(Value::Str(s)) => s.trim().to_ascii_uppercase(),
            _ => continue,
        };
        let vn_str = match ds.value(varname_idx, c) {
            Some(Value::Str(s)) => s.trim().to_string(),
            _ => String::new(),
        };
        let vals: Vec<f64> = data_indices
            .iter()
            .map(|&i| match ds.value(i, c) {
                Some(Value::Num(x)) => x,
                _ => f64::NAN,
            })
            .collect();
        match rt_str.as_str() {
            "CORR" => corr_rows.push((vn_str, vals)),
            "COV" => cov_rows.push((vn_str, vals)),
            "N" | "N_VECTOR" => n_row = Some(vals),
            "MEAN" => mean_row = Some(vals),
            "STDDEV" => stddev_row = Some(vals),
            _ => {}
        }
    }

    let fmt3 = Format::new(FormatKind::F, 8, 3);
    let mut header = vec![String::new(), String::new(), String::new()];
    header.extend(var_names.iter().cloned());
    let mut table = Table::new("Debug Matrix Reader", header);
    let mut first_row = true;

    let mut push_matrix_block = |rt: &mut Runtime,
                                 rtype_code: &str,
                                 label: &str,
                                 entries: &[(String, Vec<f64>)]| {
        if entries.is_empty() {
            return;
        }
        let mut matched: Vec<Option<&[f64]>> = vec![None; n_cols];
        let mut known = 0usize;
        let mut unknown = 0usize;
        for (vn, vals) in entries {
            if let Some(pos) = var_names.iter().position(|n| n.eq_ignore_ascii_case(vn)) {
                if matched[pos].is_none() {
                    known += 1;
                }
                matched[pos] = Some(vals.as_slice());
            } else {
                unknown += 1;
            }
        }
        if known != n_cols || unknown > 0 {
            rt.emit_diag(
                    cmd.line,
                    "warning",
                    &format!(
                        "DEBUG MATRIX READ: {rtype_code} matrix has {n_cols} columns but {known} rows named variables to be analyzed (and {unknown} rows named unknown variables)."
                    ),
                );
        }
        for (vi, vname) in var_names.iter().enumerate() {
            let mut row = Vec::with_capacity(3 + n_cols);
            row.push(Cell::Text(if first_row {
                first_row = false;
                "1".to_string()
            } else {
                String::new()
            }));
            row.push(Cell::Text(if vi == 0 {
                label.to_string()
            } else {
                String::new()
            }));
            row.push(Cell::Text(vname.clone()));
            for ci in 0..n_cols {
                let v = matched[vi]
                    .and_then(|s| s.get(ci).copied())
                    .unwrap_or(f64::NAN);
                row.push(Cell::Text(crate::format::format_num(fmt3, v)));
            }
            table.push_row(row);
        }
    };

    push_matrix_block(rt, "CORR", "Correlation", &corr_rows);
    push_matrix_block(rt, "COV", "Covariance", &cov_rows);

    for (label, opt) in [
        ("N", &n_row),
        ("Mean", &mean_row),
        ("Standard Deviation", &stddev_row),
    ] {
        if let Some(vals) = opt {
            let mut row = Vec::with_capacity(3 + n_cols);
            row.push(Cell::Text(if first_row {
                first_row = false;
                "1".to_string()
            } else {
                String::new()
            }));
            row.push(Cell::Text(label.to_string()));
            row.push(Cell::Text("Value".to_string()));
            for &v in vals {
                row.push(Cell::Text(crate::format::format_num(fmt3, v)));
            }
            table.push_row(row);
        }
    }

    rt.session.emit(OutputItem::Table(table));
    Ok(())
}
