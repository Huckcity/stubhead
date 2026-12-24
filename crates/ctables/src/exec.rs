//! Table execution, cell evaluation, formatting, and banner significance tests.

use std::collections::{BTreeMap, HashMap, HashSet};

use stubhead_core::{Cell, ColumnValues, Dataset, Format, FormatKind, Result, Session, Table};

use crate::ast::*;
use crate::planner::{
    AxisLeaf, CatEntry, CatEntryKind, CatKey, DimSegment, MrEntryKind, MrKindResolved,
    PlannedTable, case_matches_dichotomy_var, case_mc_var_key, resolve_ptarget_keys,
};
use crate::stats::{
    WeightedStats, adjust_pvalues, case_weight, column_letter, is_sysmiss, is_valid_case,
    spss_round, two_mean_ttest, two_prop_ztest,
};

pub fn execute_table(session: &mut Session, spec: &CtablesSpec, plan: &PlannedTable) -> Result<()> {
    let ds = session.active();
    let n_cases = ds.n_cases();

    // Precompute effective weights and listwise mask.
    let weights = compute_weights(ds, spec, plan, n_cases);

    // Build lookup map for PCOMPUTE expressions.
    let pcompute_map: HashMap<&str, &PComputeSpec> = spec
        .pcomputes
        .iter()
        .map(|p| (p.name.as_str(), p))
        .collect();

    let eval_ctx = EvalCtx {
        ds,
        weights: &weights,
        pcompute_map: &pcompute_map,
        count_duplicates: spec.mrsets_count_duplicates,
    };

    // Ensure at least one synthetic row/layer leaf when omitted.
    let synth_row = vec![AxisLeaf {
        segments: Vec::new(),
        stack_group: 0,
        stats: Vec::new(),
    }];
    let rows: &[AxisLeaf] = if plan.rows.is_empty() {
        &synth_row
    } else {
        &plan.rows
    };

    let synth_layer = vec![AxisLeaf {
        segments: Vec::new(),
        stack_group: 0,
        stats: Vec::new(),
    }];
    let layers: &[AxisLeaf] = if plan.layers.is_empty() {
        &synth_layer
    } else {
        &plan.layers
    };

    let stats = resolve_table_stats(rows, &plan.cols, layers);

    // Optional banner significance test results:
    // map (layer_idx, row_idx, col_idx) -> Vec<String> (beaten column letters).
    let compare_res = spec
        .compare_test
        .as_ref()
        .map(|ct| run_compare_test(&eval_ctx, ct, layers, rows, &plan.cols));

    let mut out_tables: Vec<Table> = Vec::new();

    match spec.slabels.position {
        AxisPosition::Layer => {
            for stat in &stats {
                let title = if spec.slabels.visible {
                    format!("{} — {}", plan.title, stat.display_label())
                } else {
                    plan.title.clone()
                };
                let table = render_table_column_stats(
                    &eval_ctx,
                    spec,
                    plan,
                    &title,
                    layers,
                    rows,
                    &plan.cols,
                    std::slice::from_ref(stat),
                    compare_res.as_ref(),
                    false,
                );
                out_tables.push(table);
            }
        }
        AxisPosition::Row => {
            let table = render_table_row_stats(
                &eval_ctx,
                spec,
                plan,
                &plan.title,
                layers,
                rows,
                &plan.cols,
                &stats,
                compare_res.as_ref(),
            );
            out_tables.push(table);
        }
        AxisPosition::Column => {
            let table = render_table_column_stats(
                &eval_ctx,
                spec,
                plan,
                &plan.title,
                layers,
                rows,
                &plan.cols,
                &stats,
                compare_res.as_ref(),
                spec.slabels.visible,
            );
            out_tables.push(table);
        }
    }

    // Emit dedicated comparison table if /COMPARETEST or /SIGTEST is active and not merge-only.
    if let (Some(ct), Some(cres)) = (&spec.compare_test, &compare_res)
        && !ct.merge
        && !cres.groups.is_empty()
    {
        let comp_table = render_compare_table(plan, ct, layers, rows, &plan.cols, cres);
        out_tables.push(comp_table);
    }

    for table in out_tables {
        session.table(table);
    }

    Ok(())
}

fn compute_weights(
    ds: &Dataset,
    spec: &CtablesSpec,
    plan: &PlannedTable,
    n_cases: usize,
) -> Vec<f64> {
    let mut weights = Vec::with_capacity(n_cases);
    let include_map: HashMap<usize, bool> = collect_include_missing(plan);

    for case in 0..n_cases {
        let mut w = case_weight(ds, plan.weight_override, case);
        if w > 0.0 && spec.smissing == SMissing::Listwise {
            for &var_idx in &plan.all_vars {
                let inc = include_map.get(&var_idx).copied().unwrap_or(false);
                if !is_valid_case(ds, var_idx, case, inc) {
                    w = 0.0;
                    break;
                }
            }
            if w > 0.0 {
                for mr in &plan.all_mrsets {
                    if !case_is_valid_mrset(
                        ds,
                        &mr.kind,
                        &mr.member_vars,
                        mr.include_user_missing,
                        case,
                    ) {
                        w = 0.0;
                        break;
                    }
                }
            }
        }
        weights.push(w);
    }
    weights
}

fn collect_include_missing(plan: &PlannedTable) -> HashMap<usize, bool> {
    let mut map = HashMap::new();
    for leaf in plan
        .rows
        .iter()
        .chain(plan.cols.iter())
        .chain(plan.layers.iter())
    {
        for seg in &leaf.segments {
            match seg {
                DimSegment::Cat(c) => {
                    map.insert(c.var_idx, c.include_user_missing);
                }
                DimSegment::Mr(_) => {}
                DimSegment::Scale {
                    var_idx,
                    include_user_missing,
                    ..
                } => {
                    map.insert(*var_idx, *include_user_missing);
                }
            }
        }
    }
    map
}

fn resolve_table_stats(rows: &[AxisLeaf], cols: &[AxisLeaf], layers: &[AxisLeaf]) -> Vec<StatSpec> {
    let mut stats = Vec::new();
    for leaf in rows.iter().chain(cols.iter()).chain(layers.iter()) {
        for s in &leaf.stats {
            if !stats.contains(s) {
                stats.push(s.clone());
            }
        }
    }
    if !stats.is_empty() {
        return stats;
    }
    let has_scale = rows
        .iter()
        .chain(cols.iter())
        .chain(layers.iter())
        .any(|l| l.scale_var().is_some());
    if has_scale {
        vec![StatSpec::new(StatKind::Mean)]
    } else {
        vec![StatSpec::new(StatKind::Count)]
    }
}

// ---------------------------------------------------------------------------
// Core cell evaluation

struct EvalCtx<'a> {
    ds: &'a Dataset,
    weights: &'a [f64],
    pcompute_map: &'a HashMap<&'a str, &'a PComputeSpec>,
    count_duplicates: bool,
}

/// Returns `(value, base_count_for_hidesmallcounts, pcompute_format_override)`.
fn eval_cell(
    ctx: &EvalCtx<'_>,
    layer: &AxisLeaf,
    row: &AxisLeaf,
    col: Option<&AxisLeaf>,
    stat: StatKind,
    depth: usize,
) -> (f64, f64, Option<CellFormat>) {
    if depth > 16 {
        return (f64::NAN, 0.0, None);
    }

    // Check if any segment in row, col, or layer is a PCOMPUTE Computed entry.
    if let Some((seg_idx, name, expr, formats, all_known, subtotals, explicit_keys)) =
        find_computed_segment(&row.segments)
    {
        let val = eval_pexpr(
            ctx,
            expr,
            all_known,
            subtotals,
            explicit_keys,
            |replacement_entry| {
                let mut r2 = row.clone();
                if let DimSegment::Cat(c) = &mut r2.segments[seg_idx] {
                    c.entry = replacement_entry;
                }
                eval_cell(ctx, layer, &r2, col, stat, depth + 1).0
            },
            |other_name| {
                let Some(pc) = ctx.pcompute_map.get(other_name) else {
                    return f64::NAN;
                };
                let mut r2 = row.clone();
                if let DimSegment::Cat(c) = &mut r2.segments[seg_idx] {
                    c.entry.kind = CatEntryKind::Computed {
                        name: other_name.to_string(),
                        expr: pc.expr.clone(),
                        formats: Vec::new(),
                    };
                }
                eval_cell(ctx, layer, &r2, col, stat, depth + 1).0
            },
        );
        let fmt = lookup_pprop_format(formats, stat);
        let _ = name;
        return (val, f64::NAN, fmt);
    }

    if let Some(c) = col
        && let Some((seg_idx, _name, expr, formats, all_known, subtotals, explicit_keys)) =
            find_computed_segment(&c.segments)
    {
        let val = eval_pexpr(
            ctx,
            expr,
            all_known,
            subtotals,
            explicit_keys,
            |replacement_entry| {
                let mut c2 = c.clone();
                if let DimSegment::Cat(cs) = &mut c2.segments[seg_idx] {
                    cs.entry = replacement_entry;
                }
                eval_cell(ctx, layer, row, Some(&c2), stat, depth + 1).0
            },
            |other_name| {
                let Some(pc) = ctx.pcompute_map.get(other_name) else {
                    return f64::NAN;
                };
                let mut c2 = c.clone();
                if let DimSegment::Cat(cs) = &mut c2.segments[seg_idx] {
                    cs.entry.kind = CatEntryKind::Computed {
                        name: other_name.to_string(),
                        expr: pc.expr.clone(),
                        formats: Vec::new(),
                    };
                }
                eval_cell(ctx, layer, row, Some(&c2), stat, depth + 1).0
            },
        );
        let fmt = lookup_pprop_format(formats, stat);
        return (val, f64::NAN, fmt);
    }

    if let Some((seg_idx, _name, expr, formats, all_known, subtotals, explicit_keys)) =
        find_computed_segment(&layer.segments)
    {
        let val = eval_pexpr(
            ctx,
            expr,
            all_known,
            subtotals,
            explicit_keys,
            |replacement_entry| {
                let mut l2 = layer.clone();
                if let DimSegment::Cat(ls) = &mut l2.segments[seg_idx] {
                    ls.entry = replacement_entry;
                }
                eval_cell(ctx, &l2, row, col, stat, depth + 1).0
            },
            |other_name| {
                let Some(pc) = ctx.pcompute_map.get(other_name) else {
                    return f64::NAN;
                };
                let mut l2 = layer.clone();
                if let DimSegment::Cat(ls) = &mut l2.segments[seg_idx] {
                    ls.entry.kind = CatEntryKind::Computed {
                        name: other_name.to_string(),
                        expr: pc.expr.clone(),
                        formats: Vec::new(),
                    };
                }
                eval_cell(ctx, &l2, row, col, stat, depth + 1).0
            },
        );
        let fmt = lookup_pprop_format(formats, stat);
        return (val, f64::NAN, fmt);
    }

    // Concrete cell evaluation.
    let scale_var = row
        .scale_var()
        .or_else(|| col.and_then(AxisLeaf::scale_var))
        .or_else(|| layer.scale_var());

    if let Some((svar_idx, s_inc_missing)) = scale_var {
        let ws = accumulate_scale(ctx, layer, row, col, svar_idx, s_inc_missing);
        let val = match stat {
            StatKind::Count | StatKind::WeightedCount | StatKind::Responses | StatKind::ValidN => {
                ws.valid_n()
            }
            StatKind::UnweightedCount => ws.unweighted_valid_n(),
            StatKind::EffectiveBase => ws.effective_base(),
            StatKind::TotalN => ws.total_n(),
            StatKind::Mean => ws.mean(),
            StatKind::StdDev => ws.stddev(),
            StatKind::SeMean => ws.se_mean(),
            StatKind::Variance => ws.variance(),
            StatKind::Median => ws.median(),
            StatKind::Minimum => ws.min(),
            StatKind::Maximum => ws.max(),
            StatKind::Range => ws.range(),
            StatKind::Sum => ws.sum(),
            StatKind::Mode => ws.mode(),
            StatKind::Ptile(p) => ws.aempirical_ptile(p),
            StatKind::ColPct | StatKind::ColPctResponses => {
                let num = ws.valid_n();
                let den = weighted_count_universe(ctx, layer, row, col, true, false);
                if den > 0.0 {
                    100.0 * num / den
                } else {
                    f64::NAN
                }
            }
            StatKind::RowPct | StatKind::RowPctResponses => {
                let num = ws.valid_n();
                let den = weighted_count_universe(ctx, layer, row, col, false, true);
                if den > 0.0 {
                    100.0 * num / den
                } else {
                    f64::NAN
                }
            }
            StatKind::TablePct | StatKind::TablePctResponses => {
                let num = ws.valid_n();
                let den = weighted_count_universe(ctx, layer, row, col, true, true);
                if den > 0.0 {
                    100.0 * num / den
                } else {
                    f64::NAN
                }
            }
        };
        return (val, ws.valid_n(), None);
    }

    // Pure categorical / multiple response cell.
    let count = weighted_count_exact(ctx, layer, row, col);
    let val = match stat {
        StatKind::Count | StatKind::WeightedCount => count,
        StatKind::UnweightedCount => unweighted_count_exact(ctx, layer, row, col),
        StatKind::EffectiveBase => effective_base_exact(ctx, layer, row, col),
        StatKind::Responses => weighted_responses_exact(ctx, layer, row, col),
        StatKind::ValidN | StatKind::TotalN => weighted_cases_unique(ctx, layer, row, col),
        StatKind::ColPct => {
            let den = weighted_count_universe(ctx, layer, row, col, true, false);
            if den > 0.0 {
                100.0 * count / den
            } else {
                f64::NAN
            }
        }
        StatKind::RowPct => {
            let den = weighted_count_universe(ctx, layer, row, col, false, true);
            if den > 0.0 {
                100.0 * count / den
            } else {
                f64::NAN
            }
        }
        StatKind::TablePct => {
            let den = weighted_count_universe(ctx, layer, row, col, true, true);
            if den > 0.0 {
                100.0 * count / den
            } else {
                f64::NAN
            }
        }
        StatKind::ColPctResponses => {
            let num = weighted_responses_exact(ctx, layer, row, col);
            let den = weighted_responses_universe(ctx, layer, row, col, true, false);
            if den > 0.0 {
                100.0 * num / den
            } else {
                f64::NAN
            }
        }
        StatKind::RowPctResponses => {
            let num = weighted_responses_exact(ctx, layer, row, col);
            let den = weighted_responses_universe(ctx, layer, row, col, false, true);
            if den > 0.0 {
                100.0 * num / den
            } else {
                f64::NAN
            }
        }
        StatKind::TablePctResponses => {
            let num = weighted_responses_exact(ctx, layer, row, col);
            let den = weighted_responses_universe(ctx, layer, row, col, true, true);
            if den > 0.0 {
                100.0 * num / den
            } else {
                f64::NAN
            }
        }
        _ => f64::NAN,
    };

    (val, count, None)
}

#[allow(clippy::type_complexity)]
fn find_computed_segment(
    segments: &[DimSegment],
) -> Option<(
    usize,
    &str,
    &PExpr,
    &[(Option<StatKind>, CellFormat)],
    &[(CatKey, bool)],
    &[Vec<CatKey>],
    &std::collections::HashSet<CatKey>,
)> {
    for (idx, seg) in segments.iter().enumerate() {
        if let DimSegment::Cat(c) = seg
            && let CatEntryKind::Computed {
                name,
                expr,
                formats,
            } = &c.entry.kind
        {
            return Some((
                idx,
                name.as_str(),
                expr,
                formats.as_slice(),
                c.all_known.as_slice(),
                c.subtotals.as_slice(),
                &c.explicit_keys,
            ));
        }
    }
    None
}

fn lookup_pprop_format(
    formats: &[(Option<StatKind>, CellFormat)],
    stat: StatKind,
) -> Option<CellFormat> {
    if let Some((_, fmt)) = formats.iter().find(|(sk, _)| *sk == Some(stat)) {
        return Some(*fmt);
    }
    if let Some((_, fmt)) = formats.iter().find(|(sk, _)| sk.is_none()) {
        return Some(*fmt);
    }
    None
}

fn eval_pexpr<FEntry, FComp>(
    ctx: &EvalCtx<'_>,
    expr: &PExpr,
    all_known: &[(CatKey, bool)],
    subtotals: &[Vec<CatKey>],
    explicit_keys: &std::collections::HashSet<CatKey>,
    eval_entry: FEntry,
    eval_comp: FComp,
) -> f64
where
    FEntry: Fn(CatEntry) -> f64 + Copy,
    FComp: Fn(&str) -> f64 + Copy,
{
    let _ = ctx;
    match expr {
        PExpr::Number(n) => *n,
        PExpr::UnaryNeg(inner) => -eval_pexpr(
            ctx,
            inner,
            all_known,
            subtotals,
            explicit_keys,
            eval_entry,
            eval_comp,
        ),
        PExpr::Binary { op, left, right } => {
            let l = eval_pexpr(
                ctx,
                left,
                all_known,
                subtotals,
                explicit_keys,
                eval_entry,
                eval_comp,
            );
            let r = eval_pexpr(
                ctx,
                right,
                all_known,
                subtotals,
                explicit_keys,
                eval_entry,
                eval_comp,
            );
            match op {
                BinOp::Add => l + r,
                BinOp::Sub => l - r,
                BinOp::Mul => l * r,
                BinOp::Div => {
                    if r == 0.0 {
                        f64::NAN
                    } else {
                        l / r
                    }
                }
            }
        }
        PExpr::CatRef(target) => {
            let keys = resolve_ptarget_keys(target, all_known, explicit_keys);
            let mut sum = 0.0;
            for k in keys {
                let v = eval_entry(CatEntry {
                    label: String::new(),
                    kind: CatEntryKind::Value(k),
                    is_missing: false,
                });
                if v.is_finite() {
                    sum += v;
                }
            }
            sum
        }
        PExpr::SubtotalRef(idx_1based) => {
            if let Some(members) = subtotals.get(idx_1based.saturating_sub(1)) {
                eval_entry(CatEntry {
                    label: String::new(),
                    kind: CatEntryKind::Subtotal(members.clone()),
                    is_missing: false,
                })
            } else {
                f64::NAN
            }
        }
        PExpr::ComputedRef(other) => eval_comp(other.as_str()),
    }
}

fn case_is_valid_mrset(
    ds: &Dataset,
    kind: &MrKindResolved,
    member_vars: &[usize],
    include_user_missing: bool,
    case: usize,
) -> bool {
    match kind {
        MrKindResolved::Dichotomy { counted } => member_vars
            .iter()
            .any(|&v| case_matches_dichotomy_var(ds, v, counted, include_user_missing, case)),
        MrKindResolved::Category { base_universe } => member_vars.iter().any(|&v| {
            case_mc_var_key(ds, v, include_user_missing, case)
                .is_some_and(|(k, _)| base_universe.contains(&k))
        }),
    }
}

fn case_matches_segment(ds: &Dataset, seg: &DimSegment, case: usize, use_universe: bool) -> bool {
    match seg {
        DimSegment::Scale { .. } => true,
        DimSegment::Cat(c) => {
            let Some(ck) = case_cat_key(ds, c.var_idx, case) else {
                return false;
            };
            if use_universe {
                return c.base_universe.contains(&ck);
            }
            match &c.entry.kind {
                CatEntryKind::Value(k) => *k == ck,
                CatEntryKind::Subtotal(keys) | CatEntryKind::Total(keys) => keys.contains(&ck),
                CatEntryKind::Computed { .. } => false,
            }
        }
        DimSegment::Mr(m) => {
            if use_universe {
                return case_is_valid_mrset(
                    ds,
                    &m.kind,
                    &m.member_vars,
                    m.include_user_missing,
                    case,
                );
            }
            match &m.entry.kind {
                MrEntryKind::DichotomyVar(v_idx) => match &m.kind {
                    MrKindResolved::Dichotomy { counted } => case_matches_dichotomy_var(
                        ds,
                        *v_idx,
                        counted,
                        m.include_user_missing,
                        case,
                    ),
                    MrKindResolved::Category { .. } => false,
                },
                MrEntryKind::CategoryVal(key) => m.member_vars.iter().any(|&v| {
                    case_mc_var_key(ds, v, m.include_user_missing, case)
                        .is_some_and(|(k, _)| k == *key)
                }),
                MrEntryKind::Total => {
                    case_is_valid_mrset(ds, &m.kind, &m.member_vars, m.include_user_missing, case)
                }
            }
        }
    }
}

fn segment_count_mult(
    ds: &Dataset,
    seg: &DimSegment,
    case: usize,
    use_universe: bool,
    count_duplicates: bool,
) -> usize {
    if !use_universe
        && count_duplicates
        && let DimSegment::Mr(m) = seg
        && let MrEntryKind::CategoryVal(key) = &m.entry.kind
    {
        return m
            .member_vars
            .iter()
            .filter(|&&v| {
                case_mc_var_key(ds, v, m.include_user_missing, case).is_some_and(|(k, _)| k == *key)
            })
            .count();
    }
    usize::from(case_matches_segment(ds, seg, case, use_universe))
}

fn segment_resp_mult(
    ds: &Dataset,
    seg: &DimSegment,
    case: usize,
    use_universe: bool,
    count_duplicates: bool,
) -> usize {
    match seg {
        DimSegment::Scale { .. } => 1,
        DimSegment::Cat(_) => usize::from(case_matches_segment(ds, seg, case, use_universe)),
        DimSegment::Mr(m) => {
            if use_universe || matches!(m.entry.kind, MrEntryKind::Total) {
                match &m.kind {
                    MrKindResolved::Dichotomy { counted } => m
                        .member_vars
                        .iter()
                        .filter(|&&v| {
                            case_matches_dichotomy_var(ds, v, counted, m.include_user_missing, case)
                        })
                        .count(),
                    MrKindResolved::Category { base_universe } => {
                        if count_duplicates {
                            m.member_vars
                                .iter()
                                .filter(|&&v| {
                                    case_mc_var_key(ds, v, m.include_user_missing, case)
                                        .is_some_and(|(k, _)| base_universe.contains(&k))
                                })
                                .count()
                        } else {
                            let mut seen: Vec<CatKey> = Vec::new();
                            for &v in &m.member_vars {
                                if let Some((k, _)) =
                                    case_mc_var_key(ds, v, m.include_user_missing, case)
                                    && base_universe.contains(&k)
                                    && !seen.contains(&k)
                                {
                                    seen.push(k);
                                }
                            }
                            seen.len()
                        }
                    }
                }
            } else {
                match &m.entry.kind {
                    MrEntryKind::DichotomyVar(_) => {
                        usize::from(case_matches_segment(ds, seg, case, false))
                    }
                    MrEntryKind::CategoryVal(key) => {
                        if count_duplicates {
                            m.member_vars
                                .iter()
                                .filter(|&&v| {
                                    case_mc_var_key(ds, v, m.include_user_missing, case)
                                        .is_some_and(|(k, _)| k == *key)
                                })
                                .count()
                        } else {
                            usize::from(case_matches_segment(ds, seg, case, false))
                        }
                    }
                    MrEntryKind::Total => unreachable!(),
                }
            }
        }
    }
}

fn case_cat_key(ds: &Dataset, var_idx: usize, case: usize) -> Option<CatKey> {
    match &ds.columns[var_idx].values {
        ColumnValues::Num(col) => {
            let v = col[case];
            if is_sysmiss(v) {
                None
            } else {
                Some(CatKey::from_f64(v))
            }
        }
        ColumnValues::Str(col) => col[case]
            .as_deref()
            .map(|s| CatKey::Str(s.trim_end().to_string())),
    }
}

fn case_matches_leaf(ds: &Dataset, leaf: &AxisLeaf, case: usize, use_universe: bool) -> bool {
    leaf.segments
        .iter()
        .all(|seg| case_matches_segment(ds, seg, case, use_universe))
}

fn leaf_count_mult(
    ds: &Dataset,
    leaf: &AxisLeaf,
    case: usize,
    use_universe: bool,
    count_duplicates: bool,
) -> usize {
    let mut prod = 1usize;
    for seg in &leaf.segments {
        let m = segment_count_mult(ds, seg, case, use_universe, count_duplicates);
        if m == 0 {
            return 0;
        }
        prod *= m;
    }
    prod
}

fn leaf_resp_mult(
    ds: &Dataset,
    leaf: &AxisLeaf,
    case: usize,
    use_universe: bool,
    count_duplicates: bool,
) -> usize {
    let mut prod = 1usize;
    for seg in &leaf.segments {
        let m = segment_resp_mult(ds, seg, case, use_universe, count_duplicates);
        if m == 0 {
            return 0;
        }
        prod *= m;
    }
    prod
}

fn unweighted_count_exact(
    ctx: &EvalCtx<'_>,
    layer: &AxisLeaf,
    row: &AxisLeaf,
    col: Option<&AxisLeaf>,
) -> f64 {
    let mut sum = 0.0;
    for (case, &w) in ctx.weights.iter().enumerate() {
        if w <= 0.0 {
            continue;
        }
        let ml = leaf_count_mult(ctx.ds, layer, case, false, ctx.count_duplicates);
        if ml == 0 {
            continue;
        }
        let mr = leaf_count_mult(ctx.ds, row, case, false, ctx.count_duplicates);
        if mr == 0 {
            continue;
        }
        let mc = match col {
            Some(c) => leaf_count_mult(ctx.ds, c, case, false, ctx.count_duplicates),
            None => 1,
        };
        if mc == 0 {
            continue;
        }
        sum += (ml * mr * mc) as f64;
    }
    sum
}

fn effective_base_exact(
    ctx: &EvalCtx<'_>,
    layer: &AxisLeaf,
    row: &AxisLeaf,
    col: Option<&AxisLeaf>,
) -> f64 {
    let mut sw = 0.0;
    let mut sw2 = 0.0;
    for (case, &w) in ctx.weights.iter().enumerate() {
        if w <= 0.0 {
            continue;
        }
        let ml = leaf_count_mult(ctx.ds, layer, case, false, ctx.count_duplicates);
        if ml == 0 {
            continue;
        }
        let mr = leaf_count_mult(ctx.ds, row, case, false, ctx.count_duplicates);
        if mr == 0 {
            continue;
        }
        let mc = match col {
            Some(c) => leaf_count_mult(ctx.ds, c, case, false, ctx.count_duplicates),
            None => 1,
        };
        if mc == 0 {
            continue;
        }
        let mult = (ml * mr * mc) as f64;
        sw += w * mult;
        sw2 += w * w * mult;
    }
    if sw2 > 0.0 { (sw * sw) / sw2 } else { 0.0 }
}

fn weighted_count_exact(
    ctx: &EvalCtx<'_>,
    layer: &AxisLeaf,
    row: &AxisLeaf,
    col: Option<&AxisLeaf>,
) -> f64 {
    let mut sum = 0.0;
    for (case, &w) in ctx.weights.iter().enumerate() {
        if w <= 0.0 {
            continue;
        }
        let ml = leaf_count_mult(ctx.ds, layer, case, false, ctx.count_duplicates);
        if ml == 0 {
            continue;
        }
        let mr = leaf_count_mult(ctx.ds, row, case, false, ctx.count_duplicates);
        if mr == 0 {
            continue;
        }
        let mc = match col {
            Some(c) => leaf_count_mult(ctx.ds, c, case, false, ctx.count_duplicates),
            None => 1,
        };
        if mc == 0 {
            continue;
        }
        sum += w * ((ml * mr * mc) as f64);
    }
    sum
}

fn weighted_responses_exact(
    ctx: &EvalCtx<'_>,
    layer: &AxisLeaf,
    row: &AxisLeaf,
    col: Option<&AxisLeaf>,
) -> f64 {
    let mut sum = 0.0;
    for (case, &w) in ctx.weights.iter().enumerate() {
        if w <= 0.0 {
            continue;
        }
        let ml = leaf_resp_mult(ctx.ds, layer, case, false, ctx.count_duplicates);
        if ml == 0 {
            continue;
        }
        let mr = leaf_resp_mult(ctx.ds, row, case, false, ctx.count_duplicates);
        if mr == 0 {
            continue;
        }
        let mc = match col {
            Some(c) => leaf_resp_mult(ctx.ds, c, case, false, ctx.count_duplicates),
            None => 1,
        };
        if mc == 0 {
            continue;
        }
        sum += w * ((ml * mr * mc) as f64);
    }
    sum
}

fn weighted_cases_unique(
    ctx: &EvalCtx<'_>,
    layer: &AxisLeaf,
    row: &AxisLeaf,
    col: Option<&AxisLeaf>,
) -> f64 {
    let mut sum = 0.0;
    for (case, &w) in ctx.weights.iter().enumerate() {
        if w <= 0.0 {
            continue;
        }
        if !case_matches_leaf(ctx.ds, layer, case, false) {
            continue;
        }
        if !case_matches_leaf(ctx.ds, row, case, false) {
            continue;
        }
        if let Some(c) = col
            && !case_matches_leaf(ctx.ds, c, case, false)
        {
            continue;
        }
        sum += w;
    }
    sum
}

fn weighted_count_universe(
    ctx: &EvalCtx<'_>,
    layer: &AxisLeaf,
    row: &AxisLeaf,
    col: Option<&AxisLeaf>,
    relax_row: bool,
    relax_col: bool,
) -> f64 {
    let mut sum = 0.0;
    for (case, &w) in ctx.weights.iter().enumerate() {
        if w <= 0.0 {
            continue;
        }
        let ml = leaf_count_mult(ctx.ds, layer, case, false, ctx.count_duplicates);
        if ml == 0 {
            continue;
        }
        let mr = if relax_row {
            usize::from(case_matches_leaf(ctx.ds, row, case, true))
        } else {
            leaf_count_mult(ctx.ds, row, case, false, ctx.count_duplicates)
        };
        if mr == 0 {
            continue;
        }
        let mc = match col {
            Some(c) => {
                if relax_col {
                    usize::from(case_matches_leaf(ctx.ds, c, case, true))
                } else {
                    leaf_count_mult(ctx.ds, c, case, false, ctx.count_duplicates)
                }
            }
            None => 1,
        };
        if mc == 0 {
            continue;
        }
        sum += w * ((ml * mr * mc) as f64);
    }
    sum
}

fn weighted_responses_universe(
    ctx: &EvalCtx<'_>,
    layer: &AxisLeaf,
    row: &AxisLeaf,
    col: Option<&AxisLeaf>,
    relax_row: bool,
    relax_col: bool,
) -> f64 {
    let mut sum = 0.0;
    for (case, &w) in ctx.weights.iter().enumerate() {
        if w <= 0.0 {
            continue;
        }
        let ml = leaf_resp_mult(ctx.ds, layer, case, false, ctx.count_duplicates);
        if ml == 0 {
            continue;
        }
        let mr = leaf_resp_mult(ctx.ds, row, case, relax_row, ctx.count_duplicates);
        if mr == 0 {
            continue;
        }
        let mc = match col {
            Some(c) => leaf_resp_mult(ctx.ds, c, case, relax_col, ctx.count_duplicates),
            None => 1,
        };
        if mc == 0 {
            continue;
        }
        sum += w * ((ml * mr * mc) as f64);
    }
    sum
}

fn accumulate_scale(
    ctx: &EvalCtx<'_>,
    layer: &AxisLeaf,
    row: &AxisLeaf,
    col: Option<&AxisLeaf>,
    scale_var_idx: usize,
    include_user_missing: bool,
) -> WeightedStats {
    let mut ws = WeightedStats::new();
    let var = &ctx.ds.dict.vars[scale_var_idx];
    let ColumnValues::Num(col_vals) = &ctx.ds.columns[scale_var_idx].values else {
        return ws;
    };
    for (case, &w) in ctx.weights.iter().enumerate() {
        if w <= 0.0 {
            continue;
        }
        if !case_matches_leaf(ctx.ds, layer, case, false) {
            continue;
        }
        if !case_matches_leaf(ctx.ds, row, case, false) {
            continue;
        }
        if let Some(c) = col
            && !case_matches_leaf(ctx.ds, c, case, false)
        {
            continue;
        }
        let x = col_vals[case];
        if is_sysmiss(x) || (!include_user_missing && var.missing.is_missing_num(x)) {
            ws.add_missing(w);
        } else {
            ws.add(x, w);
        }
    }
    ws
}

// ---------------------------------------------------------------------------
// Formatting cells

fn format_value_cell(
    val: f64,
    base_count: f64,
    stat: &StatSpec,
    pprop_fmt: Option<CellFormat>,
    spec: &CtablesSpec,
    sig_letters: Option<&str>,
) -> Cell {
    let fmt = pprop_fmt
        .or(stat.format)
        .unwrap_or_else(|| stat.kind.default_format());

    if !val.is_finite() {
        return Cell::Text(spec.format.missing.clone());
    }

    // /HIDESMALLCOUNTS hides non-zero counts strictly less than threshold.
    if let Some(threshold) = spec.hide_small_counts
        && matches!(stat.kind, StatKind::Count | StatKind::Responses)
        && base_count.is_finite()
        && base_count > 0.0
        && base_count < threshold
    {
        return Cell::Text(format!("<{}", threshold as i64));
    }

    // /FORMAT EMPTY handling for zero counts.
    if matches!(stat.kind, StatKind::Count | StatKind::Responses) && val == 0.0 {
        return match &spec.format.empty {
            EmptyCell::Zero => Cell::Num(0.0, fmt.decimals),
            EmptyCell::Blank => Cell::Empty,
            EmptyCell::Custom(s) => Cell::Text(s.clone()),
        };
    }

    let suffix = sig_letters.filter(|s| !s.is_empty());

    if fmt.is_pct() {
        let rounded = spss_round(val, fmt.decimals);
        let d = fmt.decimals as usize;
        let text = match suffix {
            Some(lets) => format!("{rounded:.d$}% {lets}"),
            None => format!("{rounded:.d$}%"),
        };
        return Cell::Text(text);
    }

    if matches!(fmt.kind, FormatKind::F) {
        let rounded = spss_round(val, fmt.decimals);
        return match suffix {
            Some(lets) => {
                let d = fmt.decimals as usize;
                Cell::Text(format!("{rounded:.d$} {lets}"))
            }
            None => Cell::Num(rounded, fmt.decimals),
        };
    }

    // Comma, Dollar, Dot, etc.
    let core_fmt = Format::new(fmt.kind, fmt.width.max(12), fmt.decimals);
    let formatted = core_fmt
        .format_num(val)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| format!("{val:.*}", fmt.decimals as usize));
    match suffix {
        Some(lets) => Cell::Text(format!("{formatted} {lets}")),
        None => Cell::Text(formatted),
    }
}

// ---------------------------------------------------------------------------
// Stub labels & Table rendering

fn stub_slots_for_segments(segments: &[DimSegment]) -> Vec<String> {
    let mut out = Vec::new();
    for seg in segments {
        match seg {
            DimSegment::Cat(c) => {
                if let Some(vl) = &c.var_label {
                    out.push(vl.clone());
                }
                out.push(c.entry.label.clone());
            }
            DimSegment::Mr(m) => {
                if let Some(vl) = &m.var_label {
                    out.push(vl.clone());
                }
                out.push(m.entry.label.clone());
            }
            DimSegment::Scale { var_label, .. } => {
                if let Some(vl) = var_label {
                    out.push(vl.clone());
                }
            }
        }
    }
    out
}

fn col_path_label(col: &AxisLeaf) -> String {
    let mut parts = Vec::new();
    for seg in &col.segments {
        match seg {
            DimSegment::Cat(c) => match &c.var_label {
                Some(vl) => parts.push(format!("{vl}: {}", c.entry.label)),
                None => parts.push(c.entry.label.clone()),
            },
            DimSegment::Mr(m) => match &m.var_label {
                Some(vl) => parts.push(format!("{vl}: {}", m.entry.label)),
                None => parts.push(m.entry.label.clone()),
            },
            DimSegment::Scale { var_label, .. } => {
                if let Some(vl) = var_label {
                    parts.push(vl.clone());
                }
            }
        }
    }
    parts.join(" > ")
}

/// Suppress repeated outer stub labels so hierarchical tables match SPSS / PSPP.
fn suppress_repeated_stubs(prev: Option<&[String]>, curr: &[String]) -> Vec<Cell> {
    let n = curr.len();
    let mut out = Vec::with_capacity(n);
    let mut prefix_same = prev.is_some_and(|p| p.len() == n);

    for k in 0..n {
        if prefix_same && k + 1 < n && prev.is_some_and(|p| p[k] == curr[k]) {
            out.push(Cell::Empty);
        } else {
            prefix_same = false;
            if curr[k].is_empty() {
                out.push(Cell::Empty);
            } else {
                out.push(Cell::Text(curr[k].clone()));
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_table_column_stats(
    ctx: &EvalCtx<'_>,
    spec: &CtablesSpec,
    plan: &PlannedTable,
    title: &str,
    layers: &[AxisLeaf],
    rows: &[AxisLeaf],
    cols: &[AxisLeaf],
    stats: &[StatSpec],
    compare_res: Option<&CompareResult>,
    show_slabels: bool,
) -> Table {
    // Determine max stub column width across all (layer, row) combinations.
    let mut raw_stubs: Vec<(usize, usize, Vec<String>)> = Vec::new();
    let mut stub_width = 0usize;
    for (li, layer) in layers.iter().enumerate() {
        let mut l_slots = stub_slots_for_segments(&layer.segments);
        for (ri, row) in rows.iter().enumerate() {
            let mut slots = l_slots.clone();
            slots.extend(stub_slots_for_segments(&row.segments));
            if slots.is_empty() {
                slots.push(String::new());
            }
            stub_width = stub_width.max(slots.len());
            raw_stubs.push((li, ri, slots));
        }
        l_slots.clear();
    }
    for (_, _, slots) in &mut raw_stubs {
        while slots.len() < stub_width {
            slots.push(String::new());
        }
    }

    // Build column headers.
    let mut col_titles: Vec<String> = vec![String::new(); stub_width];
    if let Some(corner) = &plan.corner
        && !col_titles.is_empty()
    {
        col_titles[0] = corner.clone();
    }

    let merge_sig = spec.compare_test.as_ref().is_some_and(|ct| ct.merge);

    if cols.is_empty() {
        for stat in stats {
            col_titles.push(if show_slabels {
                stat.display_label()
            } else {
                String::new()
            });
        }
    } else {
        for (ci, col) in cols.iter().enumerate() {
            let base = col_path_label(col);
            let with_letter = if merge_sig
                && let Some(cr) = compare_res
                && let Some(letter) = cr.col_letters.get(&ci)
            {
                format!("{base} ({letter})")
            } else {
                base
            };
            for stat in stats {
                if show_slabels {
                    col_titles.push(format!("{with_letter} | {}", stat.display_label()));
                } else {
                    col_titles.push(with_letter.clone());
                }
            }
        }
    }

    let mut table = Table::new(title, col_titles);

    let sig_stat_idx = spec
        .compare_test
        .as_ref()
        .map(|ct| compare_sig_stat_index(stats, ct))
        .unwrap_or(0);

    let mut prev_stub: Option<Vec<String>> = None;
    for (li, ri, slots) in raw_stubs {
        let layer = &layers[li];
        let row = &rows[ri];
        let mut cells = suppress_repeated_stubs(prev_stub.as_deref(), &slots);
        prev_stub = Some(slots);

        if cols.is_empty() {
            for stat in stats {
                let (val, base_c, pfmt) = eval_cell(ctx, layer, row, None, stat.kind, 0);
                cells.push(format_value_cell(val, base_c, stat, pfmt, spec, None));
            }
        } else {
            for (ci, col) in cols.iter().enumerate() {
                for (si, stat) in stats.iter().enumerate() {
                    let (val, base_c, pfmt) = eval_cell(ctx, layer, row, Some(col), stat.kind, 0);
                    let sig = if merge_sig && si == sig_stat_idx {
                        compare_res
                            .and_then(|cr| cr.beaten.get(&(li, ri, ci)))
                            .map(String::as_str)
                    } else {
                        None
                    };
                    cells.push(format_value_cell(val, base_c, stat, pfmt, spec, sig));
                }
            }
        }
        table.push_row(cells);
    }

    if let Some(cap) = &plan.caption {
        table.footnotes.push(cap.clone());
    }
    if merge_sig && let (Some(ct), Some(cr)) = (&spec.compare_test, compare_res) {
        add_compare_footnotes(&mut table, ct, cols, cr);
    }

    table
}

#[allow(clippy::too_many_arguments)]
fn render_table_row_stats(
    ctx: &EvalCtx<'_>,
    spec: &CtablesSpec,
    plan: &PlannedTable,
    title: &str,
    layers: &[AxisLeaf],
    rows: &[AxisLeaf],
    cols: &[AxisLeaf],
    stats: &[StatSpec],
    compare_res: Option<&CompareResult>,
) -> Table {
    let mut raw_stubs: Vec<(usize, usize, usize, Vec<String>)> = Vec::new();
    let mut stub_width = 0usize;

    for (li, layer) in layers.iter().enumerate() {
        let l_slots = stub_slots_for_segments(&layer.segments);
        for (ri, row) in rows.iter().enumerate() {
            let mut r_slots = l_slots.clone();
            r_slots.extend(stub_slots_for_segments(&row.segments));
            for (si, stat) in stats.iter().enumerate() {
                let mut slots = r_slots.clone();
                if spec.slabels.visible {
                    slots.push(stat.display_label());
                }
                if slots.is_empty() {
                    slots.push(String::new());
                }
                stub_width = stub_width.max(slots.len());
                raw_stubs.push((li, ri, si, slots));
            }
        }
    }
    for (_, _, _, slots) in &mut raw_stubs {
        while slots.len() < stub_width {
            slots.push(String::new());
        }
    }

    let mut col_titles: Vec<String> = vec![String::new(); stub_width];
    if let Some(corner) = &plan.corner
        && !col_titles.is_empty()
    {
        col_titles[0] = corner.clone();
    }
    let merge_sig = spec.compare_test.as_ref().is_some_and(|ct| ct.merge);

    if cols.is_empty() {
        col_titles.push("Value".to_string());
    } else {
        for (ci, col) in cols.iter().enumerate() {
            let base = col_path_label(col);
            if merge_sig
                && let Some(cr) = compare_res
                && let Some(letter) = cr.col_letters.get(&ci)
            {
                col_titles.push(format!("{base} ({letter})"));
            } else {
                col_titles.push(base);
            }
        }
    }

    let mut table = Table::new(title, col_titles);
    let sig_stat_idx = spec
        .compare_test
        .as_ref()
        .map(|ct| compare_sig_stat_index(stats, ct))
        .unwrap_or(0);
    let mut prev_stub: Option<Vec<String>> = None;

    for (li, ri, si, slots) in raw_stubs {
        let layer = &layers[li];
        let row = &rows[ri];
        let stat = &stats[si];
        let mut cells = suppress_repeated_stubs(prev_stub.as_deref(), &slots);
        prev_stub = Some(slots);

        if cols.is_empty() {
            let (val, base_c, pfmt) = eval_cell(ctx, layer, row, None, stat.kind, 0);
            cells.push(format_value_cell(val, base_c, stat, pfmt, spec, None));
        } else {
            for (ci, col) in cols.iter().enumerate() {
                let (val, base_c, pfmt) = eval_cell(ctx, layer, row, Some(col), stat.kind, 0);
                let sig = if merge_sig && si == sig_stat_idx {
                    compare_res
                        .and_then(|cr| cr.beaten.get(&(li, ri, ci)))
                        .map(String::as_str)
                } else {
                    None
                };
                cells.push(format_value_cell(val, base_c, stat, pfmt, spec, sig));
            }
        }
        table.push_row(cells);
    }

    if let Some(cap) = &plan.caption {
        table.footnotes.push(cap.clone());
    }
    if merge_sig && let (Some(ct), Some(cr)) = (&spec.compare_test, compare_res) {
        add_compare_footnotes(&mut table, ct, cols, cr);
    }

    table
}

// ---------------------------------------------------------------------------
// Banner column-proportion / column-mean significance testing

fn compare_sig_stat_index(stats: &[StatSpec], ct: &CompareTestSpec) -> usize {
    match ct.kind {
        CompareTestType::Prop => stats
            .iter()
            .position(|s| matches!(s.kind, StatKind::ColPct | StatKind::ColPctResponses))
            .unwrap_or(0),
        CompareTestType::Mean => stats
            .iter()
            .position(|s| matches!(s.kind, StatKind::Mean))
            .unwrap_or(0),
    }
}

struct CompareResult {
    /// Column indices grouped into pairwise comparison sets.
    groups: Vec<Vec<usize>>,
    /// Assigned column letter for each tested column index.
    col_letters: HashMap<usize, String>,
    /// `(layer_idx, row_idx, col_idx) -> "A C"` (space-separated beaten letters).
    beaten: HashMap<(usize, usize, usize), String>,
    /// Proportions left out of every comparison: exactly 0 or 1.
    degenerate: HashSet<(usize, usize, usize)>,
    /// Categories left out of every comparison: base under 2.
    small_base: HashSet<(usize, usize, usize)>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CompareGroupKey {
    Var(usize),
    Mr(String),
}

fn leaf_has_total(leaf: &AxisLeaf) -> bool {
    leaf.segments.iter().any(|s| {
        matches!(
            s,
            DimSegment::Cat(c) if matches!(c.entry.kind, CatEntryKind::Total(_))
        ) || matches!(
            s,
            DimSegment::Mr(m) if matches!(m.entry.kind, MrEntryKind::Total)
        )
    })
}

fn run_compare_test(
    ctx: &EvalCtx<'_>,
    ct: &CompareTestSpec,
    layers: &[AxisLeaf],
    rows: &[AxisLeaf],
    cols: &[AxisLeaf],
) -> CompareResult {
    // Group concrete column leaves by (stack_group, outer_prefix_labels, innermost_key).
    let mut group_map: BTreeMap<(usize, Vec<String>, CompareGroupKey), Vec<usize>> =
        BTreeMap::new();
    for (ci, col) in cols.iter().enumerate() {
        if !col.is_concrete_for_compare() {
            continue;
        }
        let inner_key = match col.segments.last() {
            Some(DimSegment::Cat(c)) => CompareGroupKey::Var(c.var_idx),
            Some(DimSegment::Mr(m)) => CompareGroupKey::Mr(m.set_name.clone()),
            _ => continue,
        };
        let prefix: Vec<String> = if col.segments.len() > 1 {
            stub_slots_for_segments(&col.segments[..col.segments.len() - 1])
        } else {
            Vec::new()
        };
        group_map
            .entry((col.stack_group, prefix, inner_key))
            .or_default()
            .push(ci);
    }

    let groups: Vec<Vec<usize>> = group_map.into_values().filter(|g| g.len() >= 2).collect();

    let mut col_letters = HashMap::new();
    for grp in &groups {
        for (pos, &ci) in grp.iter().enumerate() {
            col_letters.insert(ci, column_letter(pos));
        }
    }

    let mut res = CompareResult {
        groups,
        col_letters,
        beaten: HashMap::new(),
        degenerate: HashSet::new(),
        small_base: HashSet::new(),
    };
    let is_mr = |leaf: &AxisLeaf| leaf.segments.iter().any(|s| matches!(s, DimSegment::Mr(_)));

    for (li, layer) in layers.iter().enumerate() {
        for (ri, row) in rows.iter().enumerate() {
            if row.has_computed()
                || leaf_has_total(row)
                || (!ct.include_mrsets && is_mr(row))
                || (ct.kind == CompareTestType::Prop) == row.scale_var().is_some()
            {
                continue;
            }
            for grp in res.groups.clone() {
                let mr_cols = grp.iter().any(|&ci| is_mr(&cols[ci]));
                if !ct.include_mrsets && mr_cols {
                    continue;
                }
                let (larger, pvals) = match ct.kind {
                    CompareTestType::Prop => compare_props(
                        ctx,
                        ct,
                        (li, layer),
                        (ri, row),
                        cols,
                        &grp,
                        mr_cols,
                        &mut res,
                    ),
                    CompareTestType::Mean => compare_means(
                        ctx,
                        ct,
                        (li, layer),
                        (ri, row),
                        cols,
                        &grp,
                        mr_cols,
                        &mut res,
                    ),
                };
                let adjusted = adjust_pvalues(&pvals, ct.adjust);
                let mut letters: BTreeMap<usize, Vec<(usize, String)>> = BTreeMap::new();
                for (&(big, small), &p) in larger.iter().zip(&adjusted) {
                    let key = &res.col_letters[&grp[small]];
                    let mut mark = if p < ct.alpha {
                        key.clone()
                    } else if ct.alpha_lower_case.is_some_and(|a| p < a) {
                        key.to_ascii_lowercase()
                    } else {
                        continue;
                    };
                    if ct.show_sig {
                        mark.push_str(format!(" ({p:.3})").replace("(0.", "(.").as_str());
                    }
                    letters.entry(big).or_default().push((small, mark));
                }
                for (big, mut marks) in letters {
                    marks.sort_by_key(|m| m.0);
                    let marks: Vec<String> = marks.into_iter().map(|m| m.1).collect();
                    res.beaten.insert((li, ri, grp[big]), marks.join(" "));
                }
            }
        }
    }
    res
}

/// `(category with the larger value, the other one)` for each comparison made,
/// with its unadjusted p-value.
type Comparisons = (Vec<(usize, usize)>, Vec<f64>);

/// Column proportions z-tests for one table row, after "Column Proportions
/// Tests (No Effective Base Weighting)" in *IBM SPSS Statistics Algorithms*,
/// CTABLES. A proportion of exactly 0 or 1, or a base under 2, takes no part,
/// and does not count towards the number of comparisons.
#[allow(clippy::too_many_arguments)]
fn compare_props(
    ctx: &EvalCtx<'_>,
    ct: &CompareTestSpec,
    (li, layer): (usize, &AxisLeaf),
    (ri, row): (usize, &AxisLeaf),
    cols: &[AxisLeaf],
    grp: &[usize],
    mr_cols: bool,
    res: &mut CompareResult,
) -> Comparisons {
    let mut kept: Vec<(usize, f64, f64)> = Vec::new();
    for (pos, &ci) in grp.iter().enumerate() {
        let base = weighted_count_universe(ctx, layer, row, Some(&cols[ci]), true, false);
        if base < 2.0 {
            res.small_base.insert((li, ri, ci));
            continue;
        }
        let count = weighted_count_exact(ctx, layer, row, Some(&cols[ci]));
        let prop = count / base;
        if prop <= 1e-12 || prop >= 1.0 - 1e-12 {
            res.degenerate.insert((li, ri, ci));
        } else if base >= ct.min_base {
            // Proportions come from the unrounded counts, bases are rounded.
            kept.push((pos, prop, base.round()));
        }
    }
    let mut out: Comparisons = Default::default();
    for (a, &(i, p1, n1)) in kept.iter().enumerate() {
        for &(j, p2, n2) in &kept[a + 1..] {
            let overlap = if mr_cols {
                weighted_overlap(ctx, layer, row, &cols[grp[i]], &cols[grp[j]], None).round()
            } else {
                0.0
            };
            if let Some((z, p)) = two_prop_ztest(p1 * n1, n1, p2 * n2, n2, overlap) {
                out.0.push(if z >= 0.0 { (i, j) } else { (j, i) });
                out.1.push(p);
            }
        }
    }
    out
}

/// Column means t-tests for one table row, after "Column Means Tests (No
/// Effective Base Weighting)" in the same chapter. The variance is pooled over
/// all categories unless MEANSVARIANCE=TESTEDCATS or the columns are a
/// multiple response set.
#[allow(clippy::too_many_arguments)]
fn compare_means(
    ctx: &EvalCtx<'_>,
    ct: &CompareTestSpec,
    (li, layer): (usize, &AxisLeaf),
    (ri, row): (usize, &AxisLeaf),
    cols: &[AxisLeaf],
    grp: &[usize],
    mr_cols: bool,
    res: &mut CompareResult,
) -> Comparisons {
    let mut out: Comparisons = Default::default();
    let Some((svar_idx, s_inc)) = row.scale_var() else {
        return out;
    };
    let mut kept: Vec<(usize, WeightedStats)> = Vec::new();
    for (pos, &ci) in grp.iter().enumerate() {
        let s = accumulate_scale(ctx, layer, row, Some(&cols[ci]), svar_idx, s_inc);
        if s.unweighted_valid_n() < 1.0 {
            res.small_base.insert((li, ri, ci));
        } else if s.valid_n() >= ct.min_base {
            kept.push((pos, s));
        }
    }
    let ss_df = |s: &WeightedStats| {
        if s.unweighted_valid_n() < 2.0 || s.valid_n() <= 1.0 {
            (0.0, s.valid_n() - 1.0)
        } else {
            ((s.valid_n() - 1.0) * s.variance(), s.valid_n() - 1.0)
        }
    };
    let pooled_all = kept.iter().fold((0.0, 0.0), |acc, (_, s)| {
        let (ss, df) = ss_df(s);
        (acc.0 + ss, acc.1 + df)
    });
    for (a, (i, s1)) in kept.iter().enumerate() {
        for (j, s2) in &kept[a + 1..] {
            // at least one of the two needs two valid cases
            if s1.unweighted_valid_n() < 2.0 && s2.unweighted_valid_n() < 2.0 {
                continue;
            }
            let overlap = if mr_cols {
                let (c1, c2) = (&cols[grp[*i]], &cols[grp[*j]]);
                weighted_overlap(ctx, layer, row, c1, c2, Some((svar_idx, s_inc)))
            } else {
                0.0
            };
            let (ss, df) = if ct.tested_cats_variance || mr_cols {
                let ((ss1, df1), (ss2, df2)) = (ss_df(s1), ss_df(s2));
                (ss1 + ss2, df1 + df2)
            } else {
                pooled_all
            };
            let (n1, n2) = (s1.valid_n(), s2.valid_n());
            if let Some((t, p)) =
                two_mean_ttest(s1.mean(), n1, s2.mean(), n2, ss / df, df - overlap, overlap)
            {
                out.0.push(if t >= 0.0 { (*i, *j) } else { (*j, *i) });
                out.1.push(p);
            }
        }
    }
    out
}

/// Sum of weights of the cases that belong to both columns: multiple response
/// columns share respondents, so their samples are not independent.
fn weighted_overlap(
    ctx: &EvalCtx<'_>,
    layer: &AxisLeaf,
    row: &AxisLeaf,
    c1: &AxisLeaf,
    c2: &AxisLeaf,
    scale: Option<(usize, bool)>,
) -> f64 {
    let valid = |case: usize| {
        let Some((idx, include_missing)) = scale else {
            return true;
        };
        match &ctx.ds.columns[idx].values {
            ColumnValues::Num(v) => {
                !is_sysmiss(v[case])
                    && (include_missing || !ctx.ds.dict.vars[idx].missing.is_missing_num(v[case]))
            }
            _ => false,
        }
    };
    ctx.weights
        .iter()
        .enumerate()
        .filter(|&(case, &w)| {
            w > 0.0
                && case_matches_leaf(ctx.ds, layer, case, false)
                && case_matches_leaf(ctx.ds, row, case, scale.is_none())
                && case_matches_leaf(ctx.ds, c1, case, false)
                && case_matches_leaf(ctx.ds, c2, case, false)
                && valid(case)
        })
        .map(|(_, &w)| w)
        .sum()
}

fn render_compare_table(
    plan: &PlannedTable,
    ct: &CompareTestSpec,
    layers: &[AxisLeaf],
    rows: &[AxisLeaf],
    cols: &[AxisLeaf],
    cres: &CompareResult,
) -> Table {
    let title = match ct.kind {
        CompareTestType::Prop => "Comparisons of Column Proportions",
        CompareTestType::Mean => "Comparisons of Column Means",
    };

    let tested_cols: Vec<usize> = cres.groups.iter().flatten().copied().collect();

    let mut raw_stubs: Vec<(usize, usize, Vec<String>)> = Vec::new();
    let mut stub_width = 0usize;
    for (li, layer) in layers.iter().enumerate() {
        let l_slots = stub_slots_for_segments(&layer.segments);
        for (ri, row) in rows.iter().enumerate() {
            if row.has_computed() || leaf_has_total(row) {
                continue;
            }
            let mut slots = l_slots.clone();
            slots.extend(stub_slots_for_segments(&row.segments));
            if slots.is_empty() {
                slots.push(String::new());
            }
            stub_width = stub_width.max(slots.len());
            raw_stubs.push((li, ri, slots));
        }
    }
    for (_, _, slots) in &mut raw_stubs {
        while slots.len() < stub_width {
            slots.push(String::new());
        }
    }

    let mut col_titles: Vec<String> = vec![String::new(); stub_width];
    if let Some(corner) = &plan.corner
        && !col_titles.is_empty()
    {
        col_titles[0] = corner.clone();
    }
    for &ci in &tested_cols {
        let base = col_path_label(&cols[ci]);
        let letter = &cres.col_letters[&ci];
        col_titles.push(format!("{base} ({letter})"));
    }

    let mut table = Table::new(title, col_titles);
    let mut prev_stub: Option<Vec<String>> = None;

    for (li, ri, slots) in raw_stubs {
        let mut cells = suppress_repeated_stubs(prev_stub.as_deref(), &slots);
        prev_stub = Some(slots);
        for &ci in &tested_cols {
            match cres.beaten.get(&(li, ri, ci)) {
                Some(s) => cells.push(Cell::Text(s.clone())),
                None if cres.degenerate.contains(&(li, ri, ci))
                    || cres.small_base.contains(&(li, ri, ci)) =>
                {
                    cells.push(Cell::Text(".".into()));
                }
                None => cells.push(Cell::Empty),
            }
        }
        table.push_row(cells);
    }

    add_compare_footnotes(&mut table, ct, cols, cres);
    table
}

fn add_compare_footnotes(
    table: &mut Table,
    ct: &CompareTestSpec,
    cols: &[AxisLeaf],
    cres: &CompareResult,
) {
    let metric = match ct.kind {
        CompareTestType::Prop => "column proportion",
        CompareTestType::Mean => "column mean",
    };
    let pct = |a: f64| format!("{a:.3}").trim_end_matches('0').to_string();
    let level = match ct.alpha_lower_case {
        Some(b) => format!(
            "levels {} (capital letters) and {} (lower-case letters)",
            pct(ct.alpha),
            pct(b)
        ),
        None if (ct.alpha * 100.0).fract().abs() < 1e-9 => format!("level {:.2}", ct.alpha),
        None => format!("level {}", pct(ct.alpha)),
    };
    table.footnotes.push(format!(
        "Results are based on two-sided tests with significance {level}. For each significant pair, the key of the smaller category appears under the category with larger {metric}."
    ));
    let method = match ct.adjust {
        CompareAdjust::Bonferroni => Some("Bonferroni correction"),
        CompareAdjust::Bh => Some("Benjamini-Hochberg false discovery rate method"),
        CompareAdjust::None => None,
    };
    if let Some(method) = method {
        table.footnotes.push(format!(
            "Tests are adjusted for all pairwise comparisons within a row of each innermost subtable using the {method}."
        ));
    }
    if !cres.degenerate.is_empty() {
        table.footnotes.push(
            "A category whose column proportion is equal to zero or one is not used in comparisons."
                .to_string(),
        );
    }
    if !cres.small_base.is_empty() {
        table
            .footnotes
            .push("A category with too few valid cases is not used in comparisons.".to_string());
    }
    if cres.groups.len() > 1 {
        let mut group_descs = Vec::with_capacity(cres.groups.len());
        for (gi, grp) in cres.groups.iter().enumerate() {
            let keys: Vec<String> = grp
                .iter()
                .map(|&ci| {
                    let lbl = col_path_label(&cols[ci]);
                    let letter = &cres.col_letters[&ci];
                    format!("{lbl} ({letter})")
                })
                .collect();
            group_descs.push(format!("Group {}: {}", gi + 1, keys.join(", ")));
        }
        table
            .footnotes
            .push(format!("Comparison groups: {}.", group_descs.join("; ")));
    }
}
