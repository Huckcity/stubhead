//! MEANS: subgroup summary tables (1-way, 2-way, 3-way+, multi-variable,
//! multi-table) with optional one-way ANOVA, linearity test, and Eta / Eta².

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, Error, OutputItem, Result, Session, Table, Token,
    TokenKind,
};

use crate::data::{
    WMoments, case_usable, case_weight, count_cell, expand_var_list, has_word,
    include_user_missing, is_sysmiss, num_cell, num_column, numeric_label, parse_subcommands,
    spss_pct_cell, string_label, var_display, words,
};
use crate::dist;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellStat {
    Mean,
    Count,
    StdDev,
    Min,
    Max,
    Sum,
    Variance,
    Median,
    Harmonic,
    Geometric,
    First,
    Last,
    Range,
    SeMean,
    Skewness,
    SeSkew,
    Kurtosis,
    SeKurt,
}

impl CellStat {
    fn header(self) -> &'static str {
        match self {
            CellStat::Mean => "Mean",
            CellStat::Count => "N",
            CellStat::StdDev => "Std. Deviation",
            CellStat::Min => "Minimum",
            CellStat::Max => "Maximum",
            CellStat::Sum => "Sum",
            CellStat::Variance => "Variance",
            CellStat::Median => "Median",
            CellStat::Harmonic => "Harmonic Mean",
            CellStat::Geometric => "Geometric Mean",
            CellStat::First => "First",
            CellStat::Last => "Last",
            CellStat::Range => "Range",
            CellStat::SeMean => "Std. Error of Mean",
            CellStat::Skewness => "Skewness",
            CellStat::SeSkew => "Std. Error of Skewness",
            CellStat::Kurtosis => "Kurtosis",
            CellStat::SeKurt => "Std. Error of Kurtosis",
        }
    }

    fn from_word(w: &str) -> Option<Self> {
        match w {
            "MEAN" => Some(CellStat::Mean),
            "COUNT" | "N" => Some(CellStat::Count),
            "STDDEV" | "STD" => Some(CellStat::StdDev),
            "MIN" | "MINIMUM" => Some(CellStat::Min),
            "MAX" | "MAXIMUM" => Some(CellStat::Max),
            "SUM" => Some(CellStat::Sum),
            "VARIANCE" | "VAR" => Some(CellStat::Variance),
            "MEDIAN" => Some(CellStat::Median),
            "HARMONIC" => Some(CellStat::Harmonic),
            "GEOMETRIC" => Some(CellStat::Geometric),
            "FIRST" => Some(CellStat::First),
            "LAST" => Some(CellStat::Last),
            "RANGE" => Some(CellStat::Range),
            "SEMEAN" => Some(CellStat::SeMean),
            "SKEW" | "SKEWNESS" => Some(CellStat::Skewness),
            "SESKEW" => Some(CellStat::SeSkew),
            "KURT" | "KURTOSIS" => Some(CellStat::Kurtosis),
            "SEKURT" => Some(CellStat::SeKurt),
            _ => None,
        }
    }

    fn default_list() -> Vec<Self> {
        vec![CellStat::Mean, CellStat::Count, CellStat::StdDev]
    }

    fn all_list() -> Vec<Self> {
        vec![
            CellStat::Mean,
            CellStat::Count,
            CellStat::StdDev,
            CellStat::Min,
            CellStat::Max,
            CellStat::Sum,
            CellStat::Variance,
            CellStat::Median,
            CellStat::Harmonic,
            CellStat::Geometric,
            CellStat::First,
            CellStat::Last,
            CellStat::Range,
            CellStat::SeMean,
            CellStat::Skewness,
            CellStat::SeSkew,
            CellStat::Kurtosis,
            CellStat::SeKurt,
        ]
    }
}

#[derive(Clone, Debug, PartialEq)]
enum CatKey {
    Num(f64),
    Str(String),
}

impl CatKey {
    fn cmp_key(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (CatKey::Num(a), CatKey::Num(b)) => a.total_cmp(b),
            (CatKey::Str(a), CatKey::Str(b)) => a.cmp(b),
            (CatKey::Num(_), CatKey::Str(_)) => std::cmp::Ordering::Less,
            (CatKey::Str(_), CatKey::Num(_)) => std::cmp::Ordering::Greater,
        }
    }
}

struct TableSpec {
    deps: Vec<usize>,
    /// Each entry is a list of factor variables for that BY layer.
    layers: Vec<Vec<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MissingMode {
    Table,
    Dependent,
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let tables = {
        let ds = session.active();
        build(ds, command, include_missing)?
    };
    for table in tables {
        session.emit(OutputItem::Table(table));
    }
    Ok(())
}

fn parse_cell_stats(tokens: &[Token]) -> Vec<CellStat> {
    let mut out = Vec::new();
    for w in words(tokens) {
        match w.as_str() {
            "DEFAULT" => {
                for s in CellStat::default_list() {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
            "ALL" => {
                for s in CellStat::all_list() {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
            "NONE" => {
                out.clear();
            }
            other => {
                if let Some(s) = CellStat::from_word(other)
                    && !out.contains(&s)
                {
                    out.push(s);
                }
            }
        }
    }
    out
}

/// Split a table-spec token stream into dependent variables and BY layers.
/// Stops if an inline `CELLS` / `STATISTICS` / `MISSING` keyword appears
/// without a leading slash (PSPP supports `MEANS x BY a CELLS=MIN COUNT.`).
fn parse_table_spec(ds: &Dataset, tokens: &[Token]) -> Result<(TableSpec, Option<Vec<Token>>)> {
    // Strip optional leading `TABLES=` or `TABLE=`.
    let mut slice = tokens;
    if let Some(first) = slice.first()
        && (first.is_word("TABLES") || first.is_word("TABLE"))
    {
        slice = &slice[1..];
        if slice
            .first()
            .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
        {
            slice = &slice[1..];
        }
    }

    // Check for inline `CELLS` keyword without leading `/`.
    let mut inline_cells: Option<Vec<Token>> = None;
    let mut spec_end = slice.len();
    for (i, tok) in slice.iter().enumerate() {
        if tok.is_word("CELLS") {
            spec_end = i;
            inline_cells = Some(slice[i + 1..].to_vec());
            break;
        }
    }
    let slice = &slice[..spec_end];

    // Split by `BY`.
    let mut segments: Vec<&[Token]> = Vec::new();
    let mut start = 0;
    for (i, tok) in slice.iter().enumerate() {
        if tok.is_word("BY") {
            segments.push(&slice[start..i]);
            start = i + 1;
        }
    }
    segments.push(&slice[start..]);

    if segments.is_empty() || segments[0].is_empty() {
        return Err(Error::semantic("MEANS: missing dependent variable"));
    }

    // Validate all non-punct words resolve to variables.
    let deps = resolve_vars_strict(ds, segments[0])?;
    if deps.is_empty() {
        return Err(Error::semantic("MEANS: no dependent variables named"));
    }
    let mut layers = Vec::new();
    for seg in &segments[1..] {
        let vars = resolve_vars_strict(ds, seg)?;
        if vars.is_empty() {
            return Err(Error::semantic("MEANS: expected factor variable after BY"));
        }
        layers.push(vars);
    }

    Ok((TableSpec { deps, layers }, inline_cells))
}

fn resolve_vars_strict(ds: &Dataset, tokens: &[Token]) -> Result<Vec<usize>> {
    // Verify no unknown identifier tokens are silently dropped (matches PSPP error tests).
    for tok in tokens {
        if let TokenKind::Word(w) = &tok.kind {
            if w.eq_ignore_ascii_case("TO") || w.eq_ignore_ascii_case("ALL") {
                continue;
            }
            if ds.dict.by_name(w).is_none() {
                return Err(Error::semantic(format!("MEANS: unknown variable '{w}'")));
            }
        }
    }
    Ok(expand_var_list(ds, tokens))
}

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<Table>> {
    let subs = parse_subcommands(&command.tokens);

    let mut specs: Vec<TableSpec> = Vec::new();
    let mut cell_tokens: Option<Vec<Token>> = None;

    if !subs.body.is_empty() {
        let (spec, inline_c) = parse_table_spec(ds, &subs.body)?;
        specs.push(spec);
        if inline_c.is_some() {
            cell_tokens = inline_c;
        }
    }

    let known_subs = [
        "CELLS",
        "STATISTICS",
        "MISSING",
        "FORMAT",
        "TABLES",
        "TABLE",
    ];
    for (key, toks) in &subs.subs {
        if key.eq_ignore_ascii_case("TABLES") || key.eq_ignore_ascii_case("TABLE") {
            let (spec, inline_c) = parse_table_spec(ds, toks)?;
            specs.push(spec);
            if inline_c.is_some() {
                cell_tokens = inline_c;
            }
        } else if !known_subs.iter().any(|k| key.eq_ignore_ascii_case(k)) {
            // Bare `/x BY b` table list (the first token was eaten as the subcommand key).
            let mut full = Vec::with_capacity(toks.len() + 1);
            full.push(Token {
                kind: TokenKind::Word(key.clone()),
                line: command.line,
            });
            full.extend_from_slice(toks);
            let (spec, inline_c) = parse_table_spec(ds, &full)?;
            specs.push(spec);
            if inline_c.is_some() {
                cell_tokens = inline_c;
            }
        }
    }

    if specs.is_empty() {
        return Err(Error::semantic("MEANS: no TABLES specification"));
    }

    let stats_list = if let Some(toks) = subs.get("CELLS") {
        parse_cell_stats(toks)
    } else if let Some(toks) = cell_tokens.as_deref() {
        parse_cell_stats(toks)
    } else {
        CellStat::default_list()
    };

    let mut want_anova = false;
    let mut want_linearity = false;
    if let Some(toks) = subs.get("STATISTICS") {
        for w in words(toks) {
            match w.as_str() {
                "ANOVA" => want_anova = true,
                "LINEARITY" => {
                    want_anova = true;
                    want_linearity = true;
                }
                "ALL" => {
                    want_anova = true;
                    want_linearity = true;
                }
                _ => {}
            }
        }
    }

    let missing_mode = if subs
        .get("MISSING")
        .is_some_and(|t| has_word(t, "DEPENDENT"))
    {
        MissingMode::Dependent
    } else {
        MissingMode::Table
    };

    let mut out = Vec::new();
    for spec in &specs {
        // Validate dependent variables are numeric.
        for &dep in &spec.deps {
            if num_column(ds, dep).is_none() {
                return Err(Error::semantic(format!(
                    "MEANS: dependent variable '{}' must be numeric",
                    ds.dict.vars[dep].name
                )));
            }
        }
        // Expand Cartesian product of factor choices across layers.
        let factor_combos = cartesian_layers(&spec.layers);
        emit_spec_tables(
            &mut out,
            ds,
            &spec.deps,
            &factor_combos,
            &stats_list,
            include_missing,
            missing_mode,
            want_anova,
            want_linearity,
        );
    }
    Ok(out)
}

fn cartesian_layers(layers: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let mut acc: Vec<Vec<usize>> = vec![Vec::new()];
    for layer in layers {
        let mut next = Vec::new();
        for prefix in &acc {
            for &var in layer {
                let mut row = prefix.clone();
                row.push(var);
                next.push(row);
            }
        }
        acc = next;
    }
    acc
}

fn case_key(ds: &Dataset, var: usize, case: usize, include_missing: bool) -> Option<CatKey> {
    if !case_usable(ds, var, case, include_missing) {
        return None;
    }
    match &ds.columns[var].values {
        ColumnValues::Num(v) => {
            let x = v[case];
            if is_sysmiss(x) {
                None
            } else {
                Some(CatKey::Num(x))
            }
        }
        ColumnValues::Str(v) => v[case].as_deref().map(|s| CatKey::Str(s.to_string())),
    }
}

fn key_label(ds: &Dataset, var: usize, key: &CatKey) -> String {
    match key {
        CatKey::Num(x) => numeric_label(ds, var, *x),
        CatKey::Str(s) => string_label(ds, var, s),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_spec_tables(
    out: &mut Vec<Table>,
    ds: &Dataset,
    deps: &[usize],
    factor_combos: &[Vec<usize>],
    stats_list: &[CellStat],
    include_missing: bool,
    missing_mode: MissingMode,
    want_anova: bool,
    want_linearity: bool,
) {
    let total_w: f64 = (0..ds.n_cases()).map(|c| case_weight(ds, c)).sum();

    // Combined Case Processing Summary for all factor combinations in this TABLES spec.
    let mut cps = Table::new(
        "Case Processing Summary",
        vec![
            "".into(),
            "Cases".into(),
            "".into(),
            "".into(),
            "".into(),
            "".into(),
            "".into(),
        ],
    );
    cps.push_row(vec![
        Cell::Empty,
        Cell::Text("Included".into()),
        Cell::Empty,
        Cell::Text("Excluded".into()),
        Cell::Empty,
        Cell::Text("Total".into()),
        Cell::Empty,
    ]);
    cps.push_row(vec![
        Cell::Empty,
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
        Cell::Text("N".into()),
        Cell::Text("Percent".into()),
    ]);

    let mut all_per_dep_cases: Vec<Vec<Vec<usize>>> = Vec::with_capacity(factor_combos.len());
    for factors in factor_combos {
        let mut per_dep_cases: Vec<Vec<usize>> = Vec::with_capacity(deps.len());
        for &dep in deps {
            let valid: Vec<usize> = (0..ds.n_cases())
                .filter(|&c| {
                    if case_weight(ds, c) <= 0.0 || !case_usable(ds, dep, c, include_missing) {
                        return false;
                    }
                    match missing_mode {
                        MissingMode::Table => factors
                            .iter()
                            .all(|&f| case_usable(ds, f, c, include_missing)),
                        MissingMode::Dependent => true,
                    }
                })
                .collect();
            let inc_w: f64 = valid.iter().map(|&c| case_weight(ds, c)).sum();
            let exc_w = (total_w - inc_w).max(0.0);
            let inc_pct = if total_w > 0.0 {
                100.0 * inc_w / total_w
            } else {
                0.0
            };
            let exc_pct = if total_w > 0.0 {
                100.0 * exc_w / total_w
            } else {
                0.0
            };
            let mut label_parts = vec![var_display(ds, dep)];
            for &f in factors {
                label_parts.push(var_display(ds, f));
            }
            cps.push_row(vec![
                Cell::Text(label_parts.join(" * ")),
                count_cell(inc_w),
                spss_pct_cell(inc_pct),
                count_cell(exc_w),
                spss_pct_cell(exc_pct),
                count_cell(total_w),
                spss_pct_cell(if total_w > 0.0 { 100.0 } else { 0.0 }),
            ]);
            per_dep_cases.push(valid);
        }
        all_per_dep_cases.push(per_dep_cases);
    }
    out.push(cps);

    for (factors, per_dep_cases) in factor_combos.iter().zip(all_per_dep_cases.iter()) {
        emit_one_report(
            out,
            ds,
            deps,
            factors,
            per_dep_cases,
            stats_list,
            include_missing,
            missing_mode,
            want_anova,
            want_linearity,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_one_report(
    out: &mut Vec<Table>,
    ds: &Dataset,
    deps: &[usize],
    factors: &[usize],
    per_dep_cases: &[Vec<usize>],
    stats_list: &[CellStat],
    include_missing: bool,
    missing_mode: MissingMode,
    want_anova: bool,
    want_linearity: bool,
) {
    // If all valid case sets are empty, skip Report (matches PSPP control-all-missing).
    if per_dep_cases.iter().all(|v| v.is_empty()) || stats_list.is_empty() {
        return;
    }

    let factor_include_missing = include_missing || missing_mode == MissingMode::Dependent;

    if deps.len() == 1 {
        let dep = deps[0];
        let valid_cases = &per_dep_cases[0];
        let mut col_titles: Vec<String> = factors.iter().map(|&f| var_display(ds, f)).collect();
        for s in stats_list {
            col_titles.push(s.header().into());
        }
        let mut report = Table::new("Report", col_titles);
        let mut rows: Vec<(Vec<String>, Vec<Cell>)> = Vec::new();
        collect_single_dep_rows(
            ds,
            dep,
            factors,
            0,
            valid_cases,
            &[],
            stats_list,
            factor_include_missing,
            &mut rows,
        );
        emit_suppressed_rows(&mut report, factors.len(), rows);
        out.push(report);
    } else {
        // Multi-variable layout: title is dep1 * dep2 * f1 * f2, columns are [f1, ..., "", dep1, dep2, ...]
        let mut title_parts: Vec<String> = deps.iter().map(|&d| var_display(ds, d)).collect();
        for &f in factors {
            title_parts.push(var_display(ds, f));
        }
        let mut col_titles: Vec<String> = factors.iter().map(|&f| var_display(ds, f)).collect();
        col_titles.push(String::new());
        for &d in deps {
            col_titles.push(var_display(ds, d));
        }
        let mut report = Table::new(title_parts.join(" * "), col_titles);
        // Union of valid cases across deps for factor level discovery.
        let mut all_valid: Vec<usize> = Vec::new();
        for c in 0..ds.n_cases() {
            if case_weight(ds, c) > 0.0
                && factors
                    .iter()
                    .all(|&f| case_usable(ds, f, c, factor_include_missing))
                && deps.iter().any(|&d| case_usable(ds, d, c, include_missing))
            {
                all_valid.push(c);
            }
        }
        let mut rows: Vec<(Vec<String>, Vec<Cell>)> = Vec::new();
        collect_multi_dep_rows(
            ds,
            deps,
            factors,
            0,
            &all_valid,
            &[],
            stats_list,
            include_missing,
            factor_include_missing,
            &mut rows,
        );
        emit_suppressed_rows(&mut report, factors.len(), rows);
        out.push(report);
    }

    // Optional ANOVA & Measures of Association (for 1-way or first factor layer).
    if want_anova && !factors.is_empty() {
        let factor = factors[0];
        for (i, &dep) in deps.iter().enumerate() {
            emit_anova_and_eta(
                out,
                ds,
                dep,
                factor,
                &per_dep_cases[i],
                factor_include_missing,
                want_linearity,
            );
        }
    }
}

fn emit_suppressed_rows(table: &mut Table, n_factors: usize, rows: Vec<(Vec<String>, Vec<Cell>)>) {
    let mut prev: Vec<Option<String>> = vec![None; n_factors];
    for (labels, data_cells) in rows {
        let mut row = Vec::with_capacity(n_factors + data_cells.len());
        let mut diverged = false;
        for col in 0..n_factors {
            let lbl = &labels[col];
            if !diverged && prev[col].as_deref() == Some(lbl.as_str()) {
                row.push(Cell::Empty);
            } else {
                diverged = true;
                prev[col] = Some(lbl.clone());
                row.push(Cell::Text(lbl.clone()));
            }
        }
        row.extend(data_cells);
        table.push_row(row);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_single_dep_rows(
    ds: &Dataset,
    dep: usize,
    factors: &[usize],
    depth: usize,
    cases: &[usize],
    prefix: &[String],
    stats_list: &[CellStat],
    include_missing: bool,
    out: &mut Vec<(Vec<String>, Vec<Cell>)>,
) {
    if depth == factors.len() {
        let cells = compute_cells(ds, dep, cases, stats_list);
        out.push((prefix.to_vec(), cells));
        return;
    }
    let fvar = factors[depth];
    let levels = distinct_levels(ds, fvar, cases, include_missing);
    for (key, lbl) in &levels {
        let sub: Vec<usize> = cases
            .iter()
            .copied()
            .filter(|&c| case_key(ds, fvar, c, include_missing).as_ref() == Some(key))
            .collect();
        if sub.is_empty() {
            continue;
        }
        let mut next_prefix = prefix.to_vec();
        next_prefix.push(lbl.clone());
        collect_single_dep_rows(
            ds,
            dep,
            factors,
            depth + 1,
            &sub,
            &next_prefix,
            stats_list,
            include_missing,
            out,
        );
    }
    // Total slice at this level.
    let mut total_prefix = prefix.to_vec();
    total_prefix.push("Total".into());
    collect_single_dep_rows(
        ds,
        dep,
        factors,
        depth + 1,
        cases,
        &total_prefix,
        stats_list,
        include_missing,
        out,
    );
}

#[allow(clippy::too_many_arguments)]
fn collect_multi_dep_rows(
    ds: &Dataset,
    deps: &[usize],
    factors: &[usize],
    depth: usize,
    cases: &[usize],
    prefix: &[String],
    stats_list: &[CellStat],
    include_missing: bool,
    factor_include_missing: bool,
    out: &mut Vec<(Vec<String>, Vec<Cell>)>,
) {
    if depth == factors.len() {
        for &stat in stats_list {
            let mut row_cells = Vec::with_capacity(deps.len() + 1);
            row_cells.push(Cell::Text(stat.header().into()));
            for &dep in deps {
                let dep_cases: Vec<usize> = cases
                    .iter()
                    .copied()
                    .filter(|&c| case_usable(ds, dep, c, include_missing))
                    .collect();
                row_cells.push(compute_one_stat(ds, dep, &dep_cases, stat));
            }
            out.push((prefix.to_vec(), row_cells));
        }
        return;
    }
    let fvar = factors[depth];
    let levels = distinct_levels(ds, fvar, cases, factor_include_missing);
    for (key, lbl) in &levels {
        let sub: Vec<usize> = cases
            .iter()
            .copied()
            .filter(|&c| case_key(ds, fvar, c, factor_include_missing).as_ref() == Some(key))
            .collect();
        if sub.is_empty() {
            continue;
        }
        let mut next_prefix = prefix.to_vec();
        next_prefix.push(lbl.clone());
        collect_multi_dep_rows(
            ds,
            deps,
            factors,
            depth + 1,
            &sub,
            &next_prefix,
            stats_list,
            include_missing,
            factor_include_missing,
            out,
        );
    }
    let mut total_prefix = prefix.to_vec();
    total_prefix.push("Total".into());
    collect_multi_dep_rows(
        ds,
        deps,
        factors,
        depth + 1,
        cases,
        &total_prefix,
        stats_list,
        include_missing,
        factor_include_missing,
        out,
    );
}

fn distinct_levels(
    ds: &Dataset,
    var: usize,
    cases: &[usize],
    include_missing: bool,
) -> Vec<(CatKey, String)> {
    let mut keys: Vec<CatKey> = Vec::new();
    for &c in cases {
        if let Some(k) = case_key(ds, var, c, include_missing)
            && !keys.contains(&k)
        {
            keys.push(k);
        }
    }
    keys.sort_by(|a, b| a.cmp_key(b));
    keys.into_iter()
        .map(|k| {
            let lbl = key_label(ds, var, &k);
            (k, lbl)
        })
        .collect()
}

fn compute_cells(ds: &Dataset, dep: usize, cases: &[usize], stats_list: &[CellStat]) -> Vec<Cell> {
    let col = num_column(ds, dep).unwrap_or(&[]);
    let mut m = WMoments::new();
    let mut first = f64::NAN;
    let mut last = f64::NAN;
    for &c in cases {
        let w = case_weight(ds, c);
        let x = col[c];
        if w > 0.0 && !is_sysmiss(x) {
            if first.is_nan() {
                first = x;
            }
            last = x;
            m.add(x, w);
        }
    }
    stats_list
        .iter()
        .map(|&stat| stat_cell_from_moments(ds, dep, &m, first, last, stat))
        .collect()
}

fn compute_one_stat(ds: &Dataset, dep: usize, cases: &[usize], stat: CellStat) -> Cell {
    let col = num_column(ds, dep).unwrap_or(&[]);
    let mut m = WMoments::new();
    let mut first = f64::NAN;
    let mut last = f64::NAN;
    for &c in cases {
        let w = case_weight(ds, c);
        let x = col[c];
        if w > 0.0 && !is_sysmiss(x) {
            if first.is_nan() {
                first = x;
            }
            last = x;
            m.add(x, w);
        }
    }
    stat_cell_from_moments(ds, dep, &m, first, last, stat)
}

fn format_dep_stat(ds: &Dataset, dep: usize, value: f64) -> Cell {
    if !value.is_finite() {
        return Cell::Text(".".into());
    }
    let fmt = ds.dict.vars[dep].print_format;
    match fmt.kind {
        stubhead_core::FormatKind::Time => {
            let neg = value < 0.0;
            let abs = value.abs();
            let sign = if neg { "-" } else { "" };
            if fmt.decimals == 0 {
                let total = (abs + 0.5).floor() as u64;
                let h = total / 3600;
                let m = (total % 3600) / 60;
                let s = total % 60;
                Cell::Text(format!("{sign}{h:02}:{m:02}:{s:02}"))
            } else {
                let scale = 10f64.powi(fmt.decimals as i32);
                let total_scaled = (abs * scale + 0.5).floor() as u64;
                let scale_u = scale as u64;
                let total = total_scaled / scale_u;
                let frac = total_scaled % scale_u;
                let h = total / 3600;
                let m = (total % 3600) / 60;
                let s = total % 60;
                let d = fmt.decimals as usize;
                Cell::Text(format!("{sign}{h:02}:{m:02}:{s:02}.{frac:0d$}"))
            }
        }
        stubhead_core::FormatKind::Dollar => {
            if let Ok(text) = fmt.format_num(value) {
                let trimmed = text.trim();
                if !trimmed.contains('*') {
                    return Cell::Text(trimmed.to_string());
                }
            }
            let d = fmt.decimals as usize;
            if value < 0.0 {
                Cell::Text(format!("-${:.*}", d, value.abs()))
            } else {
                Cell::Text(format!("${:.*}", d, value))
            }
        }
        _ => num_cell(value, fmt.decimals),
    }
}

fn stat_cell_from_moments(
    ds: &Dataset,
    dep: usize,
    m: &WMoments,
    first: f64,
    last: f64,
    stat: CellStat,
) -> Cell {
    match stat {
        CellStat::Count => count_cell(m.n()),
        CellStat::Mean => format_dep_stat(ds, dep, m.mean()),
        CellStat::StdDev => format_dep_stat(ds, dep, m.stddev()),
        CellStat::Min => format_dep_stat(ds, dep, if m.n() > 0.0 { m.min } else { f64::NAN }),
        CellStat::Max => format_dep_stat(ds, dep, if m.n() > 0.0 { m.max } else { f64::NAN }),
        CellStat::Sum => format_dep_stat(ds, dep, if m.n() > 0.0 { m.sum() } else { f64::NAN }),
        CellStat::Variance => format_dep_stat(ds, dep, m.variance()),
        CellStat::Median => format_dep_stat(ds, dep, weighted_median(m.values())),
        CellStat::Harmonic => format_dep_stat(ds, dep, harmonic_mean(m.values())),
        CellStat::Geometric => format_dep_stat(ds, dep, geometric_mean(m.values())),
        CellStat::First => format_dep_stat(ds, dep, first),
        CellStat::Last => format_dep_stat(ds, dep, last),
        CellStat::Range => format_dep_stat(ds, dep, if m.n() > 0.0 { m.range() } else { f64::NAN }),
        CellStat::SeMean => format_dep_stat(ds, dep, m.se_mean()),
        CellStat::Skewness => num_cell(m.skewness_unbiased(), 3),
        CellStat::SeSkew => num_cell(m.se_skewness(), 3),
        CellStat::Kurtosis => num_cell(m.kurtosis_unbiased(), 3),
        CellStat::SeKurt => num_cell(m.se_kurtosis(), 3),
    }
}

fn weighted_median(pairs: &[(f64, f64)]) -> f64 {
    let mut vals: Vec<(f64, f64)> = pairs
        .iter()
        .copied()
        .filter(|(v, w)| *w > 0.0 && !is_sysmiss(*v))
        .collect();
    if vals.is_empty() {
        return f64::NAN;
    }
    vals.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total: f64 = vals.iter().map(|(_, w)| *w).sum();
    let half = total / 2.0;
    let mut cum = 0.0;
    for (i, &(v, w)) in vals.iter().enumerate() {
        cum += w;
        if (cum - half).abs() < 1e-12 {
            if let Some(&(next, _)) = vals.get(i + 1) {
                return 0.5 * (v + next);
            }
            return v;
        }
        if cum > half {
            return v;
        }
    }
    vals.last().map(|(v, _)| *v).unwrap_or(f64::NAN)
}

fn harmonic_mean(pairs: &[(f64, f64)]) -> f64 {
    let mut sw = 0.0;
    let mut sum_inv = 0.0;
    for &(v, w) in pairs {
        if w <= 0.0 || is_sysmiss(v) {
            continue;
        }
        if v <= 0.0 {
            return f64::NAN;
        }
        sw += w;
        sum_inv += w / v;
    }
    if sw > 0.0 && sum_inv > 0.0 {
        sw / sum_inv
    } else {
        f64::NAN
    }
}

fn geometric_mean(pairs: &[(f64, f64)]) -> f64 {
    let mut sw = 0.0;
    let mut sum_ln = 0.0;
    for &(v, w) in pairs {
        if w <= 0.0 || is_sysmiss(v) {
            continue;
        }
        if v <= 0.0 {
            return f64::NAN;
        }
        sw += w;
        sum_ln += w * v.ln();
    }
    if sw > 0.0 {
        (sum_ln / sw).exp()
    } else {
        f64::NAN
    }
}

fn emit_anova_and_eta(
    out: &mut Vec<Table>,
    ds: &Dataset,
    dep: usize,
    factor: usize,
    cases: &[usize],
    include_missing: bool,
    want_linearity: bool,
) {
    let dep_col = match num_column(ds, dep) {
        Some(c) => c,
        None => return,
    };
    let levels = distinct_levels(ds, factor, cases, include_missing);
    let k = levels.len();
    if k < 2 {
        return;
    }

    let mut grand = WMoments::new();
    let mut group_stats: Vec<(CatKey, WMoments)> = Vec::with_capacity(k);
    for (key, _) in &levels {
        let mut gm = WMoments::new();
        for &c in cases {
            if case_key(ds, factor, c, include_missing).as_ref() == Some(key) {
                let w = case_weight(ds, c);
                let y = dep_col[c];
                gm.add(y, w);
                grand.add(y, w);
            }
        }
        if gm.n() > 0.0 {
            group_stats.push((key.clone(), gm));
        }
    }
    let k = group_stats.len();
    let n = grand.n();
    if k < 2 || n <= k as f64 {
        return;
    }

    let y_bar = grand.mean();
    let ss_between: f64 = group_stats
        .iter()
        .map(|(_, gm)| gm.n() * (gm.mean() - y_bar).powi(2))
        .sum();
    let ss_within: f64 = group_stats
        .iter()
        .map(|(_, gm)| {
            let m = gm.mean();
            gm.values()
                .iter()
                .map(|&(y, w)| w * (y - m).powi(2))
                .sum::<f64>()
        })
        .sum();
    let ss_total = ss_between + ss_within;

    let df_between = (k - 1) as f64;
    let df_within = n - k as f64;
    let df_total = n - 1.0;
    let ms_between = ss_between / df_between;
    let ms_within = ss_within / df_within;
    let f_combined = if ms_within > 0.0 {
        ms_between / ms_within
    } else {
        f64::NAN
    };
    let sig_combined = if f_combined.is_finite() {
        dist::f_sf(f_combined, df_between, df_within)
    } else {
        f64::NAN
    };

    // Linearity (only if factor is numeric).
    let numeric_factor = num_column(ds, factor).is_some();
    let mut lin_stats: Option<(f64, f64, f64)> = None; // (ss_lin, r, r2)
    if want_linearity && numeric_factor {
        let x_bar: f64 = group_stats
            .iter()
            .filter_map(|(k, gm)| match k {
                CatKey::Num(x) => Some(gm.n() * x),
                _ => None,
            })
            .sum::<f64>()
            / n;
        let mut sxx = 0.0;
        let mut sxy = 0.0;
        for (key, gm) in &group_stats {
            if let CatKey::Num(x) = key {
                sxx += gm.n() * (x - x_bar).powi(2);
                sxy += gm.n() * (x - x_bar) * (gm.mean() - y_bar);
            }
        }
        if sxx > 0.0 && ss_total > 0.0 {
            let ss_lin = (sxy * sxy) / sxx;
            let r = sxy / (sxx * ss_total).sqrt();
            lin_stats = Some((ss_lin, r, r * r));
        }
    }

    let pair_label = format!("{} * {}", var_display(ds, dep), var_display(ds, factor));
    let mut anova = Table::new(
        "ANOVA Table",
        vec![
            "".into(),
            "".into(),
            "".into(),
            "Sum of Squares".into(),
            "df".into(),
            "Mean Square".into(),
            "F".into(),
            "Sig.".into(),
        ],
    );
    anova.push_row(vec![
        Cell::Text(pair_label.clone()),
        Cell::Text("Between Groups".into()),
        Cell::Text("(Combined)".into()),
        num_cell(ss_between, 3),
        count_cell(df_between),
        num_cell(ms_between, 3),
        num_cell(f_combined, 3),
        num_cell(sig_combined, 3),
    ]);
    if let Some((ss_lin, _, _)) = lin_stats {
        let f_lin = if ms_within > 0.0 {
            ss_lin / ms_within
        } else {
            f64::NAN
        };
        anova.push_row(vec![
            Cell::Empty,
            Cell::Empty,
            Cell::Text("Linearity".into()),
            num_cell(ss_lin, 3),
            count_cell(1.0),
            num_cell(ss_lin, 3),
            num_cell(f_lin, 3),
            num_cell(dist::f_sf(f_lin, 1.0, df_within), 3),
        ]);
        if k > 2 {
            let ss_dev = (ss_between - ss_lin).max(0.0);
            let df_dev = (k - 2) as f64;
            let ms_dev = ss_dev / df_dev;
            let f_dev = if ms_within > 0.0 {
                ms_dev / ms_within
            } else {
                f64::NAN
            };
            anova.push_row(vec![
                Cell::Empty,
                Cell::Empty,
                Cell::Text("Deviation from Linearity".into()),
                num_cell(ss_dev, 3),
                count_cell(df_dev),
                num_cell(ms_dev, 3),
                num_cell(f_dev, 3),
                num_cell(dist::f_sf(f_dev, df_dev, df_within), 3),
            ]);
        }
    }
    anova.push_row(vec![
        Cell::Empty,
        Cell::Text("Within Groups".into()),
        Cell::Empty,
        num_cell(ss_within, 3),
        count_cell(df_within),
        num_cell(ms_within, 3),
        Cell::Empty,
        Cell::Empty,
    ]);
    anova.push_row(vec![
        Cell::Empty,
        Cell::Text("Total".into()),
        Cell::Empty,
        num_cell(ss_total, 3),
        count_cell(df_total),
        Cell::Empty,
        Cell::Empty,
        Cell::Empty,
    ]);
    out.push(anova);

    let eta_sq = if ss_total > 0.0 {
        (ss_between / ss_total).clamp(0.0, 1.0)
    } else {
        f64::NAN
    };
    let eta = eta_sq.sqrt();
    if let Some((_, r, r2)) = lin_stats {
        let mut meas = Table::new(
            "Measures of Association",
            vec![
                "".into(),
                "R".into(),
                "R Squared".into(),
                "Eta".into(),
                "Eta Squared".into(),
            ],
        );
        meas.push_row(vec![
            Cell::Text(pair_label),
            num_cell(r, 3),
            num_cell(r2, 3),
            num_cell(eta, 3),
            num_cell(eta_sq, 3),
        ]);
        out.push(meas);
    } else {
        let mut meas = Table::new(
            "Measures of Association",
            vec!["".into(), "Eta".into(), "Eta Squared".into()],
        );
        meas.push_row(vec![
            Cell::Text(pair_label),
            num_cell(eta, 3),
            num_cell(eta_sq, 3),
        ]);
        out.push(meas);
    }
}
