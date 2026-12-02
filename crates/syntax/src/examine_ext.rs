//! `EXAMINE` syntax extensions: `/ID`, `/PLOT` (Shapiro-Wilk Tests of Normality),
//! missing-weight diagnostics, and weighted `BY` Total+Factor output alignment.

use stubhead_core::{
    Cell, Command, Dataset, OutputItem, Result, Table, Token, TokenKind, Value, Variable,
};

use crate::Runtime;
use crate::commands::Cur;
use crate::factor_matrix::fmt_f;
use crate::format::format_num;

struct ExamineSpec {
    deps: Vec<usize>,
    factor: Option<usize>,
    nototal: bool,
    id_var: Option<usize>,
    has_plot: bool,
    extreme_n: Option<usize>,
    by_token_range: Option<(usize, usize)>,
}

pub fn run(rt: &mut Runtime, cmd: &Command) -> Result<()> {
    rt.flush()?;
    let spec = parse_examine_spec(rt.data(), cmd);

    // Check for invalid (missing, <= 0, or user-missing) weights.
    let has_invalid_weight = has_invalid_weight_cases(rt.data());
    if has_invalid_weight {
        let warn_line = command_end_line(rt, cmd);
        rt.emit_diag(
            warn_line,
            "warning",
            "EXAMINE: At least one case in the data file had a weight value that was user-missing, system-missing, zero, or negative.  These case(s) were ignored.",
        );
    }

    let is_weighted = rt.data().dict.weight.is_some();
    let emit_total_before_by =
        spec.factor.is_some() && !spec.nototal && is_weighted && spec.by_token_range.is_some();

    if emit_total_before_by {
        let (by_start, by_end) = spec.by_token_range.unwrap();
        let mut total_tokens = Vec::with_capacity(cmd.tokens.len());
        total_tokens.extend_from_slice(&cmd.tokens[..by_start]);
        total_tokens.extend_from_slice(&cmd.tokens[by_end..]);
        let total_cmd = Command {
            name: cmd.name.clone(),
            tokens: total_tokens,
            line: cmd.line,
        };
        let out_before = rt.session.output.len();
        rt.dispatch_stats(&total_cmd)?;
        postprocess_examine_pass(
            rt,
            out_before,
            &spec,
            false,
            is_weighted,
            has_invalid_weight,
        );
    }

    let out_before = rt.session.output.len();
    rt.dispatch_stats(cmd)?;
    postprocess_examine_pass(
        rt,
        out_before,
        &spec,
        spec.factor.is_some(),
        is_weighted,
        has_invalid_weight,
    );

    Ok(())
}

fn postprocess_examine_pass(
    rt: &mut Runtime,
    out_before: usize,
    spec: &ExamineSpec,
    is_factored: bool,
    is_weighted: bool,
    has_invalid_weight: bool,
) {
    // 1. In CLI file mode with /PLOT, strip Chart items (PSPP CSV outputs Tests of Normality).
    if spec.has_plot && !rt.source_name.is_empty() {
        let mut idx = out_before;
        while idx < rt.session.output.len() {
            if matches!(rt.session.output[idx], OutputItem::Chart(_)) {
                rt.session.output.remove(idx);
            } else {
                idx += 1;
            }
        }
    }

    // 2. When weighted, format Case Processing Summary N cells using weight variable's format,
    //    and place Extreme Values before Descriptives (matching PSPP order).
    if is_weighted {
        if let Some(wi) = rt.data().dict.weight {
            let wfmt = rt.data().dict.vars[wi].print_format;
            for item in &mut rt.session.output[out_before..] {
                if let OutputItem::Table(t) = item
                    && t.title == "Case Processing Summary"
                {
                    let n_cols: [usize; 3] = if is_factored { [2, 4, 6] } else { [1, 3, 5] };
                    for row in t.rows.iter_mut().skip(2) {
                        for &ci in &n_cols {
                            if let Some(cell) = row.get_mut(ci) {
                                let num_opt = match cell {
                                    Cell::Num(v, _) => Some(*v),
                                    Cell::Text(s) => s.trim().parse::<f64>().ok(),
                                    _ => None,
                                };
                                if let Some(v) = num_opt {
                                    *cell = Cell::Text(format_num(wfmt, v));
                                }
                            }
                        }
                    }
                }
            }
        }
        // Reorder Extreme Values before Descriptives within this pass if both exist.
        let desc_pos = rt.session.output[out_before..]
            .iter()
            .position(|it| matches!(it, OutputItem::Table(t) if t.title == "Descriptives"))
            .map(|p| p + out_before);
        let ext_pos = rt.session.output[out_before..]
            .iter()
            .position(|it| matches!(it, OutputItem::Table(t) if t.title == "Extreme Values"))
            .map(|p| p + out_before);
        if let (Some(dp), Some(ep)) = (desc_pos, ext_pos)
            && ep > dp
        {
            let ext_item = rt.session.output.remove(ep);
            rt.session.output.insert(dp, ext_item);
        }
    }

    // 3. When invalid weights exist and Extreme Values is shown without factor, rebuild
    //    Extreme Values including all non-missing dep cases (matches PSPP examine.c).
    if has_invalid_weight
        && !is_factored
        && let Some(ext_n) = spec.extreme_n
        && let Some(t) = build_unfiltered_extremes(rt.data(), &spec.deps, ext_n, spec.id_var)
        && let Some(pos) = rt.session.output[out_before..]
            .iter()
            .position(|it| matches!(it, OutputItem::Table(tb) if tb.title == "Extreme Values"))
    {
        rt.session.output[out_before + pos] = OutputItem::Table(t);
    }

    // 4. Apply /ID variable to Extreme Values table.
    if let Some(id_idx) = spec.id_var {
        let id_name = display_var_name(&rt.data().dict.vars[id_idx]);
        let ds = rt.data().clone();
        for item in &mut rt.session.output[out_before..] {
            if let OutputItem::Table(t) = item
                && t.title == "Extreme Values"
            {
                let id_col = t.column_titles.iter().position(|c| c == "Case Number");
                if let Some(col) = id_col {
                    t.column_titles[col] = id_name.clone();
                    for row in &mut t.rows {
                        if let Some(cell) = row.get_mut(col) {
                            let case_1based: Option<usize> = match cell {
                                Cell::Num(v, _) => Some(v.round() as usize),
                                Cell::Text(s) => s.trim().parse::<usize>().ok(),
                                _ => None,
                            };
                            if let Some(c1) = case_1based
                                && c1 >= 1
                                && c1 <= ds.n_cases()
                            {
                                let label = format_id_val(&ds, id_idx, c1 - 1);
                                *cell = Cell::Text(label);
                            }
                        }
                    }
                }
            }
        }
    }

    // 5. Emit Tests of Normality (Shapiro-Wilk) when /PLOT is requested.
    if spec.has_plot {
        let factor = if is_factored { spec.factor } else { None };
        let dec = rt.default_format.decimals as usize;
        if let Some(norm_table) = build_shapiro_wilk_table(rt.data(), &spec.deps, factor, dec) {
            rt.session.emit(OutputItem::Table(norm_table));
        }
    }
}

fn parse_examine_spec(ds: &Dataset, cmd: &Command) -> ExamineSpec {
    let mut deps = Vec::new();
    let mut factor = None;
    let mut nototal = false;
    let mut id_var = None;
    let mut has_plot = false;
    let mut extreme_n = None;
    let mut by_token_range = None;

    let toks = &cmd.tokens;
    let mut i = 0usize;
    let mut in_vars = true;
    while i < toks.len() {
        if matches!(toks[i].kind, TokenKind::Punct('/')) {
            if let Some(next_w) = toks.get(i + 1).and_then(|t| t.word()) {
                let up = next_w.to_ascii_uppercase();
                match up.as_str() {
                    "VARIABLES" | "VAR" => {
                        in_vars = true;
                        i += 2;
                        if toks
                            .get(i)
                            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
                        {
                            i += 1;
                        }
                        continue;
                    }
                    "NOTOTAL" => {
                        in_vars = false;
                        nototal = true;
                        i += 2;
                        continue;
                    }
                    "TOTAL" => {
                        in_vars = false;
                        nototal = false;
                        i += 2;
                        continue;
                    }
                    "ID" => {
                        in_vars = false;
                        i += 2;
                        if toks
                            .get(i)
                            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
                        {
                            i += 1;
                        }
                        if let Some(w) = toks.get(i).and_then(|t| t.word()) {
                            id_var = ds.dict.by_name(w);
                            i += 1;
                        }
                        continue;
                    }
                    "PLOT" => {
                        in_vars = false;
                        i += 2;
                        if toks
                            .get(i)
                            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
                        {
                            i += 1;
                        }
                        let mut any_non_none = false;
                        while i < toks.len() && !matches!(toks[i].kind, TokenKind::Punct('/')) {
                            if let Some(w) = toks[i].word()
                                && !w.eq_ignore_ascii_case("NONE")
                            {
                                any_non_none = true;
                            }
                            i += 1;
                        }
                        has_plot = any_non_none;
                        continue;
                    }
                    "STATISTICS" | "STAT" => {
                        in_vars = false;
                        i += 2;
                        if toks
                            .get(i)
                            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
                        {
                            i += 1;
                        }
                        while i < toks.len() && !matches!(toks[i].kind, TokenKind::Punct('/')) {
                            if let Some(w) = toks[i].word()
                                && w.to_ascii_uppercase().starts_with("EXTREME")
                            {
                                let mut n = 5usize;
                                if toks
                                    .get(i + 1)
                                    .is_some_and(|t| matches!(t.kind, TokenKind::Punct('(')))
                                {
                                    if let Some(Token {
                                        kind: TokenKind::Number(v),
                                        ..
                                    }) = toks.get(i + 2)
                                    {
                                        n = (*v).max(1.0) as usize;
                                    }
                                    i += 3;
                                    if toks
                                        .get(i)
                                        .is_some_and(|t| matches!(t.kind, TokenKind::Punct(')')))
                                    {
                                        i += 1;
                                    }
                                    extreme_n = Some(n);
                                    continue;
                                }
                                extreme_n = Some(n);
                            }
                            i += 1;
                        }
                        continue;
                    }
                    _ => {
                        in_vars = false;
                        i += 1;
                        continue;
                    }
                }
            } else {
                in_vars = false;
                i += 1;
                continue;
            }
        }

        if in_vars && let Some(w) = toks[i].word() {
            let up = w.to_ascii_uppercase();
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
            if up == "BY" {
                let start = i;
                i += 1;
                if let Some(fw) = toks.get(i).and_then(|t| t.word()) {
                    factor = ds.dict.by_name(fw);
                    i += 1;
                }
                by_token_range = Some((start, i));
                continue;
            }
            if let Some(idx) = ds.dict.by_name(w)
                && !deps.contains(&idx)
            {
                deps.push(idx);
            }
        }
        i += 1;
    }

    // Keep Cur imported/used for future extensions if needed
    let _ = Cur::new(toks);

    ExamineSpec {
        deps,
        factor,
        nototal,
        id_var,
        has_plot,
        extreme_n,
        by_token_range,
    }
}

pub(crate) fn command_end_line(rt: &Runtime, cmd: &Command) -> u32 {
    let mut line = cmd.tokens.last().map(|t| t.line).unwrap_or(cmd.line);
    if !rt.source_lines.is_empty() && line >= 1 {
        let start = (line - 1) as usize;
        if let Some(cur_src) = rt.source_lines.get(start)
            && !cur_src.trim_end().ends_with('.')
        {
            for (ofs, next_src) in rt.source_lines.iter().enumerate().skip(start + 1) {
                let t = next_src.trim();
                if t == "." || t.ends_with('.') {
                    line = (ofs + 1) as u32;
                    break;
                }
                if !t.is_empty() {
                    break;
                }
            }
        }
    }
    line
}

fn has_invalid_weight_cases(ds: &Dataset) -> bool {
    let Some(wi) = ds.dict.weight else {
        return false;
    };
    let wvar = &ds.dict.vars[wi];
    for case in 0..ds.n_cases() {
        match ds.value(wi, case) {
            Some(Value::Num(v)) => {
                if !v.is_finite() || v <= 0.0 || wvar.missing.is_missing_num(v) {
                    return true;
                }
            }
            _ => return true,
        }
    }
    false
}

fn display_var_name(var: &Variable) -> String {
    if !var.label.is_empty() {
        var.label.clone()
    } else {
        var.name.clone()
    }
}

fn format_id_val(ds: &Dataset, id_idx: usize, case: usize) -> String {
    let var = &ds.dict.vars[id_idx];
    match ds.value(id_idx, case) {
        Some(Value::Str(s)) => s.trim_end().to_string(),
        Some(Value::Num(x)) => {
            if let Some(vl) = &var.value_labels
                && let Some(lbl) = vl.get_num(x)
            {
                lbl.to_string()
            } else {
                format_num(var.print_format, x)
            }
        }
        None => String::new(),
    }
}

fn build_unfiltered_extremes(
    ds: &Dataset,
    deps: &[usize],
    n_ext: usize,
    id_var: Option<usize>,
) -> Option<Table> {
    if deps.is_empty() {
        return None;
    }
    let id_hdr = id_var
        .map(|i| display_var_name(&ds.dict.vars[i]))
        .unwrap_or_else(|| "Case Number".to_string());
    let mut t = Table::new(
        "Extreme Values",
        vec![
            String::new(),
            String::new(),
            String::new(),
            id_hdr,
            "Value".to_string(),
        ],
    );
    for &vi in deps {
        let var = &ds.dict.vars[vi];
        let vlabel = display_var_name(var);
        let mut pairs: Vec<(usize, f64)> = Vec::new();
        for case in 0..ds.n_cases() {
            if let Some(Value::Num(x)) = ds.value(vi, case)
                && x.is_finite()
                && !var.missing.is_missing_num(x)
            {
                pairs.push((case, x));
            }
        }
        let k = n_ext.min(pairs.len());
        if k == 0 {
            continue;
        }
        // Highest: value desc, case index desc (PSPP tie-break)
        let mut high = pairs.clone();
        high.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.0.cmp(&a.0))
        });
        // Lowest: value asc, case index asc (PSPP tie-break)
        let mut low = pairs;
        low.sort_by(|a, b| {
            a.1.partial_cmp(&b.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        for rank in 0..k {
            let (case, val) = high[rank];
            let id_str = id_var
                .map(|i| format_id_val(ds, i, case))
                .unwrap_or_else(|| (case + 1).to_string());
            t.rows.push(vec![
                Cell::Text(if rank == 0 {
                    vlabel.clone()
                } else {
                    String::new()
                }),
                Cell::Text(if rank == 0 {
                    "Highest".to_string()
                } else {
                    String::new()
                }),
                Cell::Text((rank + 1).to_string()),
                Cell::Text(id_str),
                Cell::Text(format_num(var.print_format, val)),
            ]);
        }
        for rank in 0..k {
            let (case, val) = low[rank];
            let id_str = id_var
                .map(|i| format_id_val(ds, i, case))
                .unwrap_or_else(|| (case + 1).to_string());
            t.rows.push(vec![
                Cell::Text(String::new()),
                Cell::Text(if rank == 0 {
                    "Lowest".to_string()
                } else {
                    String::new()
                }),
                Cell::Text((rank + 1).to_string()),
                Cell::Text(id_str),
                Cell::Text(format_num(var.print_format, val)),
            ]);
        }
    }
    Some(t)
}

fn build_shapiro_wilk_table(
    ds: &Dataset,
    deps: &[usize],
    factor: Option<usize>,
    dec: usize,
) -> Option<Table> {
    if deps.is_empty() {
        return None;
    }
    let mut t = if let Some(fi) = factor {
        let flbl = display_var_name(&ds.dict.vars[fi]);
        let mut tb = Table::new(
            "Tests of Normality",
            vec![
                String::new(),
                flbl,
                "Shapiro-Wilk".to_string(),
                String::new(),
                String::new(),
            ],
        );
        tb.rows.push(vec![
            Cell::Text(String::new()),
            Cell::Text(String::new()),
            Cell::Text("Statistic".to_string()),
            Cell::Text("df".to_string()),
            Cell::Text("Sig.".to_string()),
        ]);
        tb
    } else {
        let mut tb = Table::new(
            "Tests of Normality",
            vec![
                String::new(),
                "Shapiro-Wilk".to_string(),
                String::new(),
                String::new(),
            ],
        );
        tb.rows.push(vec![
            Cell::Text(String::new()),
            Cell::Text("Statistic".to_string()),
            Cell::Text("df".to_string()),
            Cell::Text("Sig.".to_string()),
        ]);
        tb
    };

    let weight_idx = ds.dict.weight;
    let mut any_row = false;

    for &vi in deps {
        let var = &ds.dict.vars[vi];
        let vlabel = display_var_name(var);
        if let Some(fi) = factor {
            let fvar = &ds.dict.vars[fi];
            // Collect distinct factor levels in sorted order.
            let mut groups: Vec<(String, f64, Vec<f64>)> = Vec::new();
            for case in 0..ds.n_cases() {
                let w = match weight_idx {
                    Some(wi) => match ds.value(wi, case) {
                        Some(Value::Num(wv))
                            if wv.is_finite()
                                && wv > 0.0
                                && !ds.dict.vars[wi].missing.is_missing_num(wv) =>
                        {
                            wv.trunc() as usize
                        }
                        _ => continue,
                    },
                    None => 1,
                };
                if w == 0 {
                    continue;
                }
                let x = match ds.value(vi, case) {
                    Some(Value::Num(v)) if v.is_finite() && !var.missing.is_missing_num(v) => v,
                    _ => continue,
                };
                let (key_str, sort_num) = match ds.value(fi, case) {
                    Some(Value::Num(gv)) if gv.is_finite() && !fvar.missing.is_missing_num(gv) => {
                        let lbl = fvar
                            .value_labels
                            .as_ref()
                            .and_then(|vl| vl.get_num(gv))
                            .map(str::to_string)
                            .unwrap_or_else(|| format_num(fvar.print_format, gv));
                        (lbl, gv)
                    }
                    Some(Value::Str(s)) => (s.trim_end().to_string(), f64::NAN),
                    _ => continue,
                };
                if let Some(g) = groups.iter_mut().find(|(k, _, _)| *k == key_str) {
                    for _ in 0..w {
                        g.2.push(x);
                    }
                } else {
                    let mut vals = Vec::with_capacity(w);
                    for _ in 0..w {
                        vals.push(x);
                    }
                    groups.push((key_str, sort_num, vals));
                }
            }
            groups.sort_by(|a, b| {
                if a.1.is_finite() && b.1.is_finite() {
                    a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)
                } else {
                    a.0.cmp(&b.0)
                }
            });
            for (gi, (glbl, _, mut vals)) in groups.into_iter().enumerate() {
                if let Some((w_stat, df, sig)) = shapiro_wilk(&mut vals) {
                    any_row = true;
                    t.rows.push(vec![
                        Cell::Text(if gi == 0 {
                            vlabel.clone()
                        } else {
                            String::new()
                        }),
                        Cell::Text(glbl),
                        Cell::Text(fmt_f(w_stat, dec)),
                        Cell::Text(df.to_string()),
                        Cell::Text(fmt_f(sig, dec)),
                    ]);
                }
            }
        } else {
            let mut vals: Vec<f64> = Vec::new();
            for case in 0..ds.n_cases() {
                let w = match weight_idx {
                    Some(wi) => match ds.value(wi, case) {
                        Some(Value::Num(wv))
                            if wv.is_finite()
                                && wv > 0.0
                                && !ds.dict.vars[wi].missing.is_missing_num(wv) =>
                        {
                            wv.trunc() as usize
                        }
                        _ => continue,
                    },
                    None => 1,
                };
                if let Some(Value::Num(x)) = ds.value(vi, case)
                    && x.is_finite()
                    && !var.missing.is_missing_num(x)
                {
                    for _ in 0..w {
                        vals.push(x);
                    }
                }
            }
            if let Some((w_stat, df, sig)) = shapiro_wilk(&mut vals) {
                any_row = true;
                t.rows.push(vec![
                    Cell::Text(vlabel),
                    Cell::Text(fmt_f(w_stat, dec)),
                    Cell::Text(df.to_string()),
                    Cell::Text(fmt_f(sig, dec)),
                ]);
            }
        }
    }

    if any_row { Some(t) } else { None }
}

/// Royston's Algorithm AS R94 (1995) Shapiro-Wilk normality test, matching PSPP `shapiro-wilk.c`.
fn shapiro_wilk(vals: &mut [f64]) -> Option<(f64, usize, f64)> {
    let n = vals.len();
    if !(3..=5000).contains(&n) {
        return None;
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let nf = n as f64;
    let mean = vals.iter().sum::<f64>() / nf;
    let denom: f64 = vals.iter().map(|&x| (x - mean) * (x - mean)).sum();
    if denom <= 0.0 {
        return Some((1.0, n, 1.0));
    }

    let poly = |coeffs: &[f64], x: f64| -> f64 {
        let mut r = 0.0;
        let mut xp = 1.0;
        for &c in coeffs {
            r += c * xp;
            xp *= x;
        }
        r
    };

    let m_i = |i: usize| -> f64 {
        let p = (i as f64 - 0.375) / (nf + 0.25);
        norm_inv(p)
    };

    let mut m_sum = 0.0;
    let mut m_vec = vec![0.0; n + 1];
    for i in 1..=n {
        let mi = m_i(i);
        m_vec[i] = mi;
        m_sum += mi * mi;
    }
    let u = 1.0 / nf.sqrt();
    const C1: [f64; 6] = [0.0, 0.221157, -0.147981, -2.071190, 4.434685, -2.706056];
    const C2: [f64; 6] = [0.0, 0.042981, -0.293762, -1.752461, 5.682633, -3.582633];

    let m_n1 = m_vec[n];
    let m_n2 = m_vec[n - 1];
    let a_n1 = poly(&C1, u) + m_n1 / m_sum.sqrt();
    let a_n2 = poly(&C2, u) + m_n2 / m_sum.sqrt();
    let eps = (m_sum - 2.0 * m_n1 * m_n1 - 2.0 * m_n2 * m_n2)
        / (1.0 - 2.0 * a_n1 * a_n1 - 2.0 * a_n2 * a_n2);
    let sqrt_eps = eps.sqrt();

    let a_i = |i: usize| -> f64 {
        if (i as f64) < nf / 2.0 {
            let j = n - i + 1;
            let aj = if j == n {
                a_n1
            } else if j == n - 1 {
                a_n2
            } else {
                m_vec[j] / sqrt_eps
            };
            -aj
        } else if i == n {
            a_n1
        } else if i == n - 1 {
            a_n2
        } else {
            m_vec[i] / sqrt_eps
        }
    };

    let mut num = 0.0;
    for i in 1..=n {
        num += a_i(i) * vals[i - 1];
    }
    let w = (num * num / denom).clamp(0.0, 1.0);

    let p = if n == 3 {
        let pi6 = 6.0 / std::f64::consts::PI;
        let stqr = (3.0f64 / 4.0).sqrt().asin();
        (pi6 * (w.sqrt().asin() - stqr)).max(0.0)
    } else {
        let y0 = (1.0 - w).max(1e-300).ln();
        let (y, m, s) = if n <= 11 {
            const G: [f64; 2] = [-2.273, 0.459];
            const C3: [f64; 4] = [0.544, -0.39978, 0.025054, -6.714e-4];
            const C4: [f64; 4] = [1.3822, -0.77857, 0.062767, -0.0020322];
            let gamma = poly(&G, nf);
            let y = -((gamma - y0).max(1e-300)).ln();
            let m = poly(&C3, nf);
            let s = poly(&C4, nf).exp();
            (y, m, s)
        } else {
            const C5: [f64; 4] = [-1.5861, -0.31082, -0.083751, 0.0038915];
            const C6: [f64; 3] = [-0.4803, -0.082676, 0.0030302];
            let xx = nf.ln();
            let m = poly(&C5, xx);
            let s = poly(&C6, xx).exp();
            (y0, m, s)
        };
        norm_sf((y - m) / s)
    };

    Some((w, n, p.clamp(0.0, 1.0)))
}

/// Acklam's rational approximation to standard normal quantile `Phi^-1(p)`.
fn norm_inv(p: f64) -> f64 {
    const A: [f64; 6] = [
        -3.969683028665376e1,
        2.209460984245205e2,
        -2.759285104469687e2,
        1.383_577_518_672_69e2,
        -3.066479806614716e1,
        2.506628277459239,
    ];
    const B: [f64; 5] = [
        -5.447609879822406e1,
        1.615858368580409e2,
        -1.556989798598866e2,
        6.680131188771972e1,
        -1.328068155288572e1,
    ];
    const C: [f64; 6] = [
        -7.784894002430293e-3,
        -3.223964580411365e-1,
        -2.400758277161838,
        -2.549732539343734,
        4.374664141464968,
        2.938163982698783,
    ];
    const D: [f64; 4] = [
        7.784695709041462e-3,
        3.224671290700398e-1,
        2.445134137142996,
        3.754408661907416,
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

/// Standard normal upper tail `1 - Phi(z) = 0.5 * erfc(z / sqrt(2))`.
pub(crate) fn norm_sf(z: f64) -> f64 {
    0.5 * erfc_approx(z / std::f64::consts::SQRT_2)
}

fn erfc_approx(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let r = t
        * (-z * z - 1.26551223
            + t * (1.00002368
                + t * (0.37409196
                    + t * (0.09678418
                        + t * (-0.18628806
                            + t * (0.27886807
                                + t * (-1.13520398
                                    + t * (1.48851587 + t * (-0.82215223 + t * 0.17087277)))))))))
            .exp();
    if x >= 0.0 { r } else { 2.0 - r }
}
