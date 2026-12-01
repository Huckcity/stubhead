//! MATRIX DATA: read correlation/covariance matrices into a dataset.

use stubhead_core::{
    Command, Dataset, Error, Format, FormatKind, Measure, Result, VarType, Variable,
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
    let mut triangle = Triangle::Lower;
    let mut file: Option<String> = None;
    let mut n_sub: Option<f64> = None;
    let mut cells: Option<usize> = None;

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
        } else if cur.match_id("CONTENTS") {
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
                        contents.push(normalised);
                        cur.next();
                    }
                    cur.match_punct(')');
                    content_groups.push(group);
                } else if let Some(w) = cur.peek_word() {
                    let normalised = normalise_rowtype(w);
                    contents.push(normalised.clone());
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
                    layout = upper;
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
        } else if cur.match_id("CELLS") {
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

    let lines: Vec<String> = if let Some(path) = &file {
        let bytes = std::fs::read(path).map_err(|e| Error::Io {
            context: format!("reading {path}"),
            source: e,
        })?;
        String::from_utf8_lossy(&bytes)
            .replace("\r\n", "\n")
            .split('\n')
            .map(|l| l.to_string())
            .collect()
    } else {
        let idx = rt.block_cursor;
        rt.block_cursor += 1;
        rt.blocks
            .get(idx)
            .map(|b| b.lines.clone())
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

    let delim = crate::Delimited {
        soft: " \t".to_string(),
        hard: ",+".to_string(),
        quotes: "'\"".to_string(),
        skip: 0,
        span: false,
        nvars: 0,
    };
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
    for line in &lines {
        if line.trim().is_empty() {
            continue;
        }
        let mut fields: Vec<String> = crate::split_delimited(line, &delim)
            .into_iter()
            .map(|f| f.unwrap_or_default())
            .collect();
        if fields.len() == 1 {
            // Plus and minus signs are also field delimiters.
            let single = &fields[0];
            if single.contains('+') || single.contains('-') {
                fields = single
                    .split(['+', '-'])
                    .filter(|f| !f.trim().is_empty())
                    .map(|f| f.trim().to_string())
                    .collect();
            }
        }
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
        let values: Vec<f64> = fields[idx..]
            .iter()
            .map(|s| s.trim().parse::<f64>().unwrap_or(f64::NAN))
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
            let mut corr: Vec<&Record> = Vec::new();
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
                if record.rowtype == "CORR" {
                    corr.push(record);
                    continue;
                }
                rows.push(make_row(
                    &split_values,
                    &record.rowtype,
                    "",
                    &record.factors,
                    &record.values,
                ));
            }
            if !corr.is_empty() {
                let matrix = build_matrix(&corr, n, triangle);
                for (i, name) in data_vars.iter().enumerate() {
                    rows.push(make_row(
                        &split_values,
                        "CORR",
                        name,
                        &factor_values,
                        &matrix[i],
                    ));
                }
            }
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
        "PROX" | "SIG" => upper,
        _ => "UNKNOWN".to_string(),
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
                Triangle::LowerNoDiag => (i, j),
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
