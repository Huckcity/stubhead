//! Planner: resolves variables, measurement levels, categories, totals,
//! subtotals, PCOMPUTE definitions, and expands dimension trees into flat
//! execution leaves.

use std::collections::{BTreeMap, HashMap, HashSet};

use stubhead_core::{
    ColumnValues, Dataset, Error, Measure, MrLabelSource, MrSet, MrSetKind, Result, Value, Variable,
};

use crate::ast::*;
use crate::stats::{case_weight, is_sysmiss};

/// Concrete category key for matching cases.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CatKey {
    /// IEEE 754 total-ordered numeric bits (normalized so `-0.0 == 0.0`).
    Num(u64),
    Str(String),
}

impl CatKey {
    pub fn from_f64(v: f64) -> Self {
        let norm = if v == 0.0 { 0.0f64 } else { v };
        CatKey::Num(norm.to_bits())
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            CatKey::Num(bits) => Some(f64::from_bits(*bits)),
            CatKey::Str(_) => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            CatKey::Str(s) => Some(s.as_str()),
            CatKey::Num(_) => None,
        }
    }
}

/// What a single entry in a categorical variable's resolved category list represents.
#[derive(Clone, Debug)]
pub enum CatEntryKind {
    /// One concrete observed or value-labeled category value.
    Value(CatKey),
    /// Subtotal over a list of concrete category keys.
    Subtotal(Vec<CatKey>),
    /// Total over all concrete categories in this variable's base universe.
    Total(Vec<CatKey>),
    /// Post-computed category defined by `/PCOMPUTE &name`.
    Computed {
        name: String,
        expr: PExpr,
        formats: Vec<(Option<StatKind>, CellFormat)>,
    },
}

#[derive(Clone, Debug)]
pub struct CatEntry {
    pub label: String,
    pub kind: CatEntryKind,
    pub is_missing: bool,
}

/// Categorical segment metadata (boxed inside `DimSegment` to keep enum small).
#[derive(Clone, Debug)]
pub struct CatSegment {
    pub var_idx: usize,
    pub var_label: Option<String>,
    pub entry: CatEntry,
    /// All concrete categories that form the base universe (denominator for
    /// percentages and `Total`) of this categorical variable.
    pub base_universe: Vec<CatKey>,
    pub include_user_missing: bool,
    /// All concrete categories available for PCOMPUTE references (including
    /// missing or hidden source categories).
    pub all_known: Vec<(CatKey, bool)>,
    /// Subtotals defined on this variable in order (for `SUBTOTAL[n]`).
    pub subtotals: Vec<Vec<CatKey>>,
    /// Explicitly named categories (for `OTHERNM`).
    pub explicit_keys: HashSet<CatKey>,
}

/// Resolved kind of a Multiple Response Set for execution.
#[derive(Clone, Debug)]
pub enum MrKindResolved {
    Dichotomy { counted: CatKey },
    Category { base_universe: Vec<CatKey> },
}

/// What a single entry in a multiple response set's resolved category list represents.
#[derive(Clone, Debug)]
pub enum MrEntryKind {
    /// One member variable in a Multiple Dichotomy set.
    DichotomyVar(usize),
    /// One category value in a Multiple Category set.
    CategoryVal(CatKey),
    /// Total over the entire multiple response set (unique respondents for COUNT,
    /// total mentions for RESPONSES).
    Total,
}

#[derive(Clone, Debug)]
pub struct MrEntry {
    pub label: String,
    pub kind: MrEntryKind,
    pub is_missing: bool,
}

/// Multiple response set segment metadata (boxed inside `DimSegment`).
#[derive(Clone, Debug)]
pub struct MrSegment {
    /// Canonical lowercase set name including leading `$` (e.g. `"$brands"`).
    pub set_name: String,
    pub var_label: Option<String>,
    pub entry: MrEntry,
    pub kind: MrKindResolved,
    /// Member variable indices in declaration order.
    pub member_vars: Vec<usize>,
    pub include_user_missing: bool,
}

/// Planned MRSET metadata for listwise missing checks.
#[derive(Clone, Debug)]
pub struct PlannedMrSet {
    pub kind: MrKindResolved,
    pub member_vars: Vec<usize>,
    pub include_user_missing: bool,
}

/// One resolved segment along a dimension path (either a categorical variable +
/// category entry, a multiple response set + category entry, or a scale variable).
#[derive(Clone, Debug)]
pub enum DimSegment {
    Cat(Box<CatSegment>),
    Mr(Box<MrSegment>),
    Scale {
        var_idx: usize,
        var_label: Option<String>,
        include_user_missing: bool,
    },
}

/// One concrete leaf along a row, column, or layer axis.
#[derive(Clone, Debug)]
pub struct AxisLeaf {
    pub segments: Vec<DimSegment>,
    /// Which top-level stacked branch (`+`) this leaf came from (used to keep
    /// stacked variables' percentage denominators and comparison groups separate).
    pub stack_group: usize,
    /// Summary statistics attached directly to this leaf (if any).
    pub stats: Vec<StatSpec>,
}

impl AxisLeaf {
    /// Returns the scale variable index if this leaf ends in a scale variable.
    pub fn scale_var(&self) -> Option<(usize, bool)> {
        self.segments.iter().find_map(|seg| match seg {
            DimSegment::Scale {
                var_idx,
                include_user_missing,
                ..
            } => Some((*var_idx, *include_user_missing)),
            DimSegment::Cat(_) | DimSegment::Mr(_) => None,
        })
    }

    /// True if any segment in this leaf is a `Computed` (`PCOMPUTE`) entry.
    pub fn has_computed(&self) -> bool {
        self.segments.iter().any(|seg| {
            matches!(
                seg,
                DimSegment::Cat(c) if matches!(c.entry.kind, CatEntryKind::Computed { .. })
            )
        })
    }

    /// True if all categorical / MRSET segments in this leaf are concrete
    /// value entries (eligible for column comparison testing).
    pub fn is_concrete_for_compare(&self) -> bool {
        !self.segments.is_empty()
            && self.segments.iter().all(|seg| {
                matches!(
                    seg,
                    DimSegment::Cat(c) if matches!(c.entry.kind, CatEntryKind::Value(_))
                ) || matches!(
                    seg,
                    DimSegment::Mr(m)
                        if matches!(
                            m.entry.kind,
                            MrEntryKind::DichotomyVar(_) | MrEntryKind::CategoryVal(_)
                        )
                )
            })
    }
}

/// Fully planned table ready for execution.
pub struct PlannedTable {
    pub title: String,
    pub caption: Option<String>,
    pub corner: Option<String>,
    pub weight_override: Option<usize>,
    pub rows: Vec<AxisLeaf>,
    pub cols: Vec<AxisLeaf>,
    pub layers: Vec<AxisLeaf>,
    pub all_vars: Vec<usize>,
    pub all_mrsets: Vec<PlannedMrSet>,
}

pub fn plan_table(
    ds: &Dataset,
    spec: &CtablesSpec,
    table_expr: &TableExpr,
    session_include_missing: bool,
) -> Result<PlannedTable> {
    let weight_override = match &spec.weight_var {
        Some(name) => Some(ds.var_index(name)?),
        None => None,
    };

    // Build lookup maps for /CATEGORIES, /VLABELS, /PCOMPUTE, /PPROPERTIES.
    let mut cat_specs: HashMap<usize, &CategoriesSpec> = HashMap::new();
    let mut mr_cat_specs: HashMap<String, &CategoriesSpec> = HashMap::new();
    for cs in &spec.categories {
        let (vars, mrsets) = expand_var_or_mrset_names(ds, spec, &cs.variables, "/CATEGORIES")?;
        for idx in vars {
            cat_specs.insert(idx, cs);
        }
        for ms in mrsets {
            mr_cat_specs.insert(ms, cs);
        }
    }

    let mut vlabel_map: HashMap<usize, VLabelDisplay> = HashMap::new();
    let mut mr_vlabel_map: HashMap<String, VLabelDisplay> = HashMap::new();
    for vl in &spec.vlabels {
        let (vars, mrsets) = expand_var_or_mrset_names(ds, spec, &vl.variables, "/VLABELS")?;
        for idx in vars {
            vlabel_map.insert(idx, vl.display);
        }
        for ms in mrsets {
            mr_vlabel_map.insert(ms, vl.display);
        }
    }

    let mut pcompute_map: HashMap<String, &PComputeSpec> = HashMap::new();
    for pc in &spec.pcomputes {
        pcompute_map.insert(pc.name.clone(), pc);
    }

    let mut pprop_map: HashMap<String, &PPropertiesSpec> = HashMap::new();
    for pp in &spec.pproperties {
        for name in &pp.names {
            pprop_map.insert(name.clone(), pp);
        }
    }

    let ctx = PlanCtx {
        ds,
        spec,
        weight_override,
        cat_specs: &cat_specs,
        mr_cat_specs: &mr_cat_specs,
        vlabel_map: &vlabel_map,
        mr_vlabel_map: &mr_vlabel_map,
        pcompute_map: &pcompute_map,
        pprop_map: &pprop_map,
        session_include_missing,
        count_duplicates: spec.mrsets_count_duplicates,
    };

    let mut all_vars = Vec::new();
    let mut all_mrsets = Vec::new();
    let rows = match &table_expr.rows {
        Some(expr) => expand_dim(&ctx, expr, false, &mut all_vars, &mut all_mrsets)?,
        None => Vec::new(),
    };
    let cols = match &table_expr.cols {
        Some(expr) => expand_dim(&ctx, expr, false, &mut all_vars, &mut all_mrsets)?,
        None => Vec::new(),
    };
    let layers = match &table_expr.layers {
        Some(expr) => expand_dim(&ctx, expr, false, &mut all_vars, &mut all_mrsets)?,
        None => Vec::new(),
    };

    let title = spec
        .titles
        .title
        .clone()
        .unwrap_or_else(|| "Custom Tables".to_string());

    Ok(PlannedTable {
        title,
        caption: spec.titles.caption.clone(),
        corner: spec.titles.corner.clone(),
        weight_override,
        rows,
        cols,
        layers,
        all_vars,
        all_mrsets,
    })
}

pub fn resolve_mrset<'a>(ds: &'a Dataset, spec: &'a CtablesSpec, name: &str) -> Option<&'a MrSet> {
    let lower = name.to_ascii_lowercase();
    if let Some(m) = spec
        .inline_mrsets
        .iter()
        .rev()
        .find(|m| m.name.to_ascii_lowercase() == lower)
    {
        return Some(m);
    }
    ds.dict.by_mrset(name)
}

fn all_known_mrset_names(ds: &Dataset, spec: &CtablesSpec) -> Vec<String> {
    let mut out = Vec::new();
    for m in ds.dict.mrsets.iter().chain(spec.inline_mrsets.iter()) {
        let lower = m.name.to_ascii_lowercase();
        if !out.contains(&lower) {
            out.push(lower);
        }
    }
    out
}

fn expand_var_or_mrset_names(
    ds: &Dataset,
    spec: &CtablesSpec,
    names: &[String],
    subcmd: &str,
) -> Result<(Vec<usize>, Vec<String>)> {
    let mut vars = Vec::new();
    let mut mrsets = Vec::new();
    let mut i = 0;
    while i < names.len() {
        let name = &names[i];
        if name.eq_ignore_ascii_case("ALL") {
            vars.extend(0..ds.dict.vars.len());
            mrsets.extend(all_known_mrset_names(ds, spec));
            i += 1;
            continue;
        }
        if name.starts_with('$') {
            if resolve_mrset(ds, spec, name).is_none() {
                return Err(Error::semantic(format!(
                    "CTABLES {subcmd}: multiple response set {name} not found"
                )));
            }
            mrsets.push(name.to_ascii_lowercase());
            i += 1;
            continue;
        }
        let start = ds.dict.by_name(name).ok_or_else(|| {
            Error::semantic(format!("CTABLES {subcmd}: variable {name} not found"))
        })?;
        if i + 2 < names.len() && names[i + 1].eq_ignore_ascii_case("TO") {
            let end = ds.dict.by_name(&names[i + 2]).ok_or_else(|| {
                Error::semantic(format!(
                    "CTABLES {subcmd}: variable {} not found",
                    names[i + 2]
                ))
            })?;
            if start <= end {
                vars.extend(start..=end);
            } else {
                return Err(Error::semantic(format!(
                    "CTABLES {subcmd}: invalid TO range {} TO {}",
                    name,
                    names[i + 2]
                )));
            }
            i += 3;
        } else {
            vars.push(start);
            i += 1;
        }
    }
    Ok((vars, mrsets))
}

fn expand_var_names(ds: &Dataset, names: &[String], subcmd: &str) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < names.len() {
        let name = &names[i];
        if name.eq_ignore_ascii_case("ALL") {
            out.extend(0..ds.dict.vars.len());
            i += 1;
            continue;
        }
        let start = ds.dict.by_name(name).ok_or_else(|| {
            Error::semantic(format!("CTABLES {subcmd}: variable {name} not found"))
        })?;
        if i + 2 < names.len() && names[i + 1].eq_ignore_ascii_case("TO") {
            let end = ds.dict.by_name(&names[i + 2]).ok_or_else(|| {
                Error::semantic(format!(
                    "CTABLES {subcmd}: variable {} not found",
                    names[i + 2]
                ))
            })?;
            if start <= end {
                out.extend(start..=end);
            } else {
                return Err(Error::semantic(format!(
                    "CTABLES {subcmd}: invalid TO range {} TO {}",
                    name,
                    names[i + 2]
                )));
            }
            i += 3;
        } else {
            out.push(start);
            i += 1;
        }
    }
    Ok(out)
}

struct PlanCtx<'a> {
    ds: &'a Dataset,
    spec: &'a CtablesSpec,
    weight_override: Option<usize>,
    cat_specs: &'a HashMap<usize, &'a CategoriesSpec>,
    mr_cat_specs: &'a HashMap<String, &'a CategoriesSpec>,
    vlabel_map: &'a HashMap<usize, VLabelDisplay>,
    mr_vlabel_map: &'a HashMap<String, VLabelDisplay>,
    pcompute_map: &'a HashMap<String, &'a PComputeSpec>,
    pprop_map: &'a HashMap<String, &'a PPropertiesSpec>,
    session_include_missing: bool,
    count_duplicates: bool,
}

fn expand_dim(
    ctx: &PlanCtx<'_>,
    expr: &DimExpr,
    is_outer_of_nest: bool,
    all_vars: &mut Vec<usize>,
    all_mrsets: &mut Vec<PlannedMrSet>,
) -> Result<Vec<AxisLeaf>> {
    match expr {
        DimExpr::Stack(branches) => {
            let mut out = Vec::new();
            for (g_idx, branch) in branches.iter().enumerate() {
                let mut leaves = expand_dim(ctx, branch, is_outer_of_nest, all_vars, all_mrsets)?;
                for leaf in &mut leaves {
                    leaf.stack_group = g_idx;
                }
                out.extend(leaves);
            }
            Ok(out)
        }
        DimExpr::Nest(outer, inner) => {
            let outer_leaves = expand_dim(ctx, outer, true, all_vars, all_mrsets)?;
            let inner_leaves = expand_dim(ctx, inner, is_outer_of_nest, all_vars, all_mrsets)?;
            let mut out = Vec::with_capacity(outer_leaves.len() * inner_leaves.len());
            for ol in &outer_leaves {
                for il in &inner_leaves {
                    let mut segments = ol.segments.clone();
                    segments.extend(il.segments.clone());
                    let stats = if !il.stats.is_empty() {
                        il.stats.clone()
                    } else {
                        ol.stats.clone()
                    };
                    out.push(AxisLeaf {
                        segments,
                        stack_group: ol.stack_group,
                        stats,
                    });
                }
            }
            Ok(out)
        }
        DimExpr::Var(vs) => {
            if vs.name.starts_with('$') {
                return expand_mrset(ctx, vs, all_mrsets);
            }
            let var_idx = ctx.ds.var_index(&vs.name)?;
            if !all_vars.contains(&var_idx) {
                all_vars.push(var_idx);
            }
            let var = &ctx.ds.dict.vars[var_idx];
            let is_scale = determine_is_scale(ctx, var_idx, var, vs, is_outer_of_nest)?;
            let var_label = resolve_var_label(ctx, var_idx, var);

            if is_scale {
                let include_user_missing = ctx
                    .cat_specs
                    .get(&var_idx)
                    .map(|c| c.missing == MissingPolicy::Include)
                    .unwrap_or(ctx.session_include_missing);
                return Ok(vec![AxisLeaf {
                    segments: vec![DimSegment::Scale {
                        var_idx,
                        var_label,
                        include_user_missing,
                    }],
                    stack_group: 0,
                    stats: vs.stats.clone(),
                }]);
            }

            let resolved = resolve_categories(ctx, var_idx, var)?;
            let mut leaves = Vec::with_capacity(resolved.entries.len());
            for entry in resolved.entries {
                leaves.push(AxisLeaf {
                    segments: vec![DimSegment::Cat(Box::new(CatSegment {
                        var_idx,
                        var_label: var_label.clone(),
                        entry,
                        base_universe: resolved.base_universe.clone(),
                        include_user_missing: resolved.include_user_missing,
                        all_known: resolved.all_known.clone(),
                        subtotals: resolved.subtotals.clone(),
                        explicit_keys: resolved.explicit_keys.clone(),
                    }))],
                    stack_group: 0,
                    stats: vs.stats.clone(),
                });
            }
            Ok(leaves)
        }
    }
}

fn resolve_mr_label(ctx: &PlanCtx<'_>, mrset: &MrSet) -> Option<String> {
    let lower = mrset.name.to_ascii_lowercase();
    let display = ctx
        .mr_vlabel_map
        .get(&lower)
        .copied()
        .unwrap_or(VLabelDisplay::Default);
    match display {
        VLabelDisplay::None => None,
        VLabelDisplay::Name => Some(mrset.name.clone()),
        VLabelDisplay::Label | VLabelDisplay::Default => {
            if mrset.label.is_empty() {
                Some(mrset.name.clone())
            } else {
                Some(mrset.label.clone())
            }
        }
        VLabelDisplay::Both => {
            if mrset.label.is_empty() {
                Some(mrset.name.clone())
            } else {
                Some(format!("{} ({})", mrset.name, mrset.label))
            }
        }
    }
}

fn expand_mrset(
    ctx: &PlanCtx<'_>,
    vs: &VarSpec,
    all_mrsets: &mut Vec<PlannedMrSet>,
) -> Result<Vec<AxisLeaf>> {
    let mrset = resolve_mrset(ctx.ds, ctx.spec, &vs.name).ok_or_else(|| {
        Error::semantic(format!(
            "CTABLES: multiple response set {} not found",
            vs.name
        ))
    })?;
    let member_vars = expand_var_names(ctx.ds, &mrset.variables, "MRSETS")?;
    if member_vars.is_empty() {
        return Err(Error::semantic(format!(
            "CTABLES: multiple response set {} has no member variables",
            mrset.name
        )));
    }
    let set_name_lower = mrset.name.to_ascii_lowercase();
    let default_cs = CategoriesSpec::default();
    let cs = ctx
        .mr_cat_specs
        .get(&set_name_lower)
        .copied()
        .unwrap_or(&default_cs);
    let include_user_missing = cs.missing == MissingPolicy::Include || ctx.session_include_missing;
    let var_label = resolve_mr_label(ctx, mrset);

    let (entries, kind_resolved) = match &mrset.kind {
        MrSetKind::Dichotomy {
            counted,
            label_source,
        } => {
            let counted_key = match counted {
                Value::Num(n) if is_sysmiss(*n) => {
                    return Err(Error::semantic(format!(
                        "CTABLES: MDGROUP {} counted value cannot be SYSMIS",
                        mrset.name
                    )));
                }
                Value::Num(n) => CatKey::from_f64(*n),
                Value::Str(s) => CatKey::Str(s.trim_end().to_string()),
            };
            let n_cases = ctx.ds.n_cases();
            let mut items: Vec<(usize, usize, String, f64)> = Vec::with_capacity(member_vars.len());
            for (decl_idx, &v_idx) in member_vars.iter().enumerate() {
                let var = &ctx.ds.dict.vars[v_idx];
                let lbl = format_md_var_label(var, counted, *label_source);
                let mut cnt = 0.0;
                for case in 0..n_cases {
                    let w = case_weight(ctx.ds, ctx.weight_override, case);
                    if w <= 0.0 {
                        continue;
                    }
                    if case_matches_dichotomy_var(
                        ctx.ds,
                        v_idx,
                        &counted_key,
                        include_user_missing,
                        case,
                    ) {
                        cnt += w;
                    }
                }
                items.push((decl_idx, v_idx, lbl, cnt));
            }
            items.sort_by(|a, b| {
                let ord = match cs.key {
                    SortKey::Value => a.0.cmp(&b.0),
                    SortKey::Label => a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)),
                    SortKey::Count => a.3.total_cmp(&b.3),
                };
                match cs.order {
                    SortOrder::Ascending => ord.then_with(|| a.0.cmp(&b.0)),
                    SortOrder::Descending => ord.reverse().then_with(|| a.0.cmp(&b.0)),
                }
            });
            let mut entries: Vec<MrEntry> = items
                .into_iter()
                .map(|(_, v_idx, lbl, _)| MrEntry {
                    label: lbl,
                    kind: MrEntryKind::DichotomyVar(v_idx),
                    is_missing: false,
                })
                .collect();
            if cs.total {
                let total_entry = MrEntry {
                    label: cs
                        .total_label
                        .clone()
                        .unwrap_or_else(|| "Total".to_string()),
                    kind: MrEntryKind::Total,
                    is_missing: false,
                };
                match cs.position {
                    TotalPosition::After => entries.push(total_entry),
                    TotalPosition::Before => entries.insert(0, total_entry),
                }
            }
            (
                entries,
                MrKindResolved::Dichotomy {
                    counted: counted_key,
                },
            )
        }
        MrSetKind::Category => {
            let n_cases = ctx.ds.n_cases();
            // key -> (weighted_count, is_user_missing)
            let mut counts: BTreeMap<CatKey, (f64, bool)> = BTreeMap::new();
            for case in 0..n_cases {
                let w = case_weight(ctx.ds, ctx.weight_override, case);
                if w <= 0.0 {
                    continue;
                }
                if !ctx.count_duplicates {
                    let mut seen: Vec<CatKey> = Vec::new();
                    for &v_idx in &member_vars {
                        let Some((key, is_um)) = case_mc_var_key(ctx.ds, v_idx, true, case) else {
                            continue;
                        };
                        if is_um && !include_user_missing {
                            continue;
                        }
                        if !seen.contains(&key) {
                            seen.push(key.clone());
                            let e = counts.entry(key).or_insert((0.0, is_um));
                            e.0 += w;
                            if !is_um {
                                e.1 = false;
                            }
                        }
                    }
                } else {
                    for &v_idx in &member_vars {
                        let Some((key, is_um)) = case_mc_var_key(ctx.ds, v_idx, true, case) else {
                            continue;
                        };
                        if is_um && !include_user_missing {
                            continue;
                        }
                        let e = counts.entry(key).or_insert((0.0, is_um));
                        e.0 += w;
                        if !is_um {
                            e.1 = false;
                        }
                    }
                }
            }
            if cs.empty == EmptyPolicy::Include {
                for &v_idx in &member_vars {
                    let var = &ctx.ds.dict.vars[v_idx];
                    if let Some(vl) = &var.value_labels {
                        for (val, _) in &vl.labels {
                            match val {
                                Value::Num(n) if !is_sysmiss(*n) => {
                                    let is_um = var.missing.is_missing_num(*n);
                                    counts.entry(CatKey::from_f64(*n)).or_insert((0.0, is_um));
                                }
                                Value::Str(s) => {
                                    let trimmed = s.trim_end();
                                    let is_um = var.missing.is_missing_str(s)
                                        || var.missing.is_missing_str(trimmed);
                                    counts
                                        .entry(CatKey::Str(trimmed.to_string()))
                                        .or_insert((0.0, is_um));
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }

            let mut valid_pairs: Vec<(CatKey, f64)> = Vec::new();
            let mut missing_pairs: Vec<(CatKey, f64)> = Vec::new();
            for (k, &(c, is_um)) in &counts {
                if c == 0.0 && cs.empty == EmptyPolicy::Exclude {
                    continue;
                }
                if is_um {
                    if include_user_missing {
                        missing_pairs.push((k.clone(), c));
                    }
                } else {
                    valid_pairs.push((k.clone(), c));
                }
            }

            let sort_mc = |pairs: &mut Vec<(CatKey, f64)>| {
                pairs.sort_by(|a, b| {
                    let ord = match cs.key {
                        SortKey::Value => cmp_cat_key(&a.0, &b.0),
                        SortKey::Label => format_mc_cat_label(ctx.ds, &member_vars, &a.0)
                            .cmp(&format_mc_cat_label(ctx.ds, &member_vars, &b.0)),
                        SortKey::Count => a.1.total_cmp(&b.1).then_with(|| cmp_cat_key(&a.0, &b.0)),
                    };
                    match cs.order {
                        SortOrder::Ascending => ord,
                        SortOrder::Descending => ord.reverse(),
                    }
                });
            };
            sort_mc(&mut valid_pairs);
            sort_mc(&mut missing_pairs);

            let mut base_universe = Vec::new();
            let mut entries = Vec::new();
            for (k, _) in valid_pairs {
                let lbl = format_mc_cat_label(ctx.ds, &member_vars, &k);
                base_universe.push(k.clone());
                entries.push(MrEntry {
                    label: lbl,
                    kind: MrEntryKind::CategoryVal(k),
                    is_missing: false,
                });
            }
            for (k, _) in missing_pairs {
                let lbl = format_mc_cat_label(ctx.ds, &member_vars, &k);
                base_universe.push(k.clone());
                entries.push(MrEntry {
                    label: lbl,
                    kind: MrEntryKind::CategoryVal(k),
                    is_missing: true,
                });
            }
            if cs.total {
                let total_entry = MrEntry {
                    label: cs
                        .total_label
                        .clone()
                        .unwrap_or_else(|| "Total".to_string()),
                    kind: MrEntryKind::Total,
                    is_missing: false,
                };
                match cs.position {
                    TotalPosition::After => entries.push(total_entry),
                    TotalPosition::Before => entries.insert(0, total_entry),
                }
            }
            (entries, MrKindResolved::Category { base_universe })
        }
    };

    all_mrsets.push(PlannedMrSet {
        kind: kind_resolved.clone(),
        member_vars: member_vars.clone(),
        include_user_missing,
    });

    let mut leaves = Vec::with_capacity(entries.len());
    for entry in entries {
        leaves.push(AxisLeaf {
            segments: vec![DimSegment::Mr(Box::new(MrSegment {
                set_name: set_name_lower.clone(),
                var_label: var_label.clone(),
                entry,
                kind: kind_resolved.clone(),
                member_vars: member_vars.clone(),
                include_user_missing,
            }))],
            stack_group: 0,
            stats: vs.stats.clone(),
        });
    }
    Ok(leaves)
}

fn format_md_var_label(var: &Variable, counted: &Value, source: MrLabelSource) -> String {
    if source == MrLabelSource::CountedValueLabel
        && let Some(vl) = &var.value_labels
    {
        let found = match counted {
            Value::Num(n) => vl.get_num(*n),
            Value::Str(s) => vl.get_str(s).or_else(|| vl.get_str(s.trim_end())),
        };
        if let Some(lbl) = found {
            return lbl.to_string();
        }
    }
    if var.label.is_empty() {
        var.name.clone()
    } else {
        var.label.clone()
    }
}

fn format_mc_cat_label(ds: &Dataset, member_vars: &[usize], key: &CatKey) -> String {
    for &v_idx in member_vars {
        let var = &ds.dict.vars[v_idx];
        if let Some(vl) = &var.value_labels {
            let found = match key {
                CatKey::Num(_) => key.as_f64().and_then(|v| vl.get_num(v)),
                CatKey::Str(s) => vl.get_str(s),
            };
            if let Some(lbl) = found {
                return lbl.to_string();
            }
        }
    }
    format_cat_label(&ds.dict.vars[member_vars[0]], key)
}

/// Returns true if `case` has a valid (non-missing) value on `var_idx` equal to `counted`.
pub fn case_matches_dichotomy_var(
    ds: &Dataset,
    var_idx: usize,
    counted: &CatKey,
    include_user_missing: bool,
    case: usize,
) -> bool {
    let var = &ds.dict.vars[var_idx];
    match (&ds.columns[var_idx].values, counted) {
        (ColumnValues::Num(col), CatKey::Num(_)) => {
            let v = col[case];
            if is_sysmiss(v) {
                return false;
            }
            if !include_user_missing && var.missing.is_missing_num(v) {
                return false;
            }
            CatKey::from_f64(v) == *counted
        }
        (ColumnValues::Str(col), CatKey::Str(target)) => {
            let Some(s) = col[case].as_deref() else {
                return false;
            };
            let trimmed = s.trim_end();
            if !include_user_missing
                && (var.missing.is_missing_str(s) || var.missing.is_missing_str(trimmed))
            {
                return false;
            }
            trimmed == target.as_str()
        }
        _ => false,
    }
}

/// Extract `(CatKey, is_user_missing)` for one member variable of an MCGROUP.
pub fn case_mc_var_key(
    ds: &Dataset,
    var_idx: usize,
    include_user_missing: bool,
    case: usize,
) -> Option<(CatKey, bool)> {
    let var = &ds.dict.vars[var_idx];
    match &ds.columns[var_idx].values {
        ColumnValues::Num(col) => {
            let v = col[case];
            if is_sysmiss(v) {
                return None;
            }
            let is_um = var.missing.is_missing_num(v);
            if is_um && !include_user_missing {
                return None;
            }
            Some((CatKey::from_f64(v), is_um))
        }
        ColumnValues::Str(col) => {
            let s = col[case].as_deref()?;
            let trimmed = s.trim_end();
            if trimmed.is_empty() && s.trim().is_empty() {
                let labeled = var
                    .value_labels
                    .as_ref()
                    .and_then(|vl| vl.get_str(s).or_else(|| vl.get_str(trimmed)))
                    .is_some();
                if !labeled {
                    return None;
                }
            }
            let is_um = var.missing.is_missing_str(s) || var.missing.is_missing_str(trimmed);
            if is_um && !include_user_missing {
                return None;
            }
            Some((CatKey::Str(trimmed.to_string()), is_um))
        }
    }
}

fn determine_is_scale(
    ctx: &PlanCtx<'_>,
    var_idx: usize,
    var: &Variable,
    vs: &VarSpec,
    is_outer_of_nest: bool,
) -> Result<bool> {
    if let Some(ov) = vs.measure_override {
        return match ov {
            MeasureOverride::Categorical => Ok(false),
            MeasureOverride::Scale => {
                if !var.is_numeric() {
                    return Err(Error::semantic(format!(
                        "CTABLES: string variable {} cannot be treated as scale",
                        var.name
                    )));
                }
                Ok(true)
            }
        };
    }

    if !var.is_numeric() {
        return Ok(false);
    }

    if vs.stats.iter().any(|s| s.kind.is_scale_only()) {
        return Ok(true);
    }

    if is_outer_of_nest || ctx.cat_specs.contains_key(&var_idx) {
        return Ok(false);
    }

    if vs.stats.iter().any(|s| s.kind.is_pct()) {
        return Ok(false);
    }

    match var.measure {
        Measure::Nominal | Measure::Ordinal => Ok(false),
        Measure::Scale => Ok(true),
        Measure::Unknown => Ok(false),
    }
}

fn resolve_var_label(ctx: &PlanCtx<'_>, var_idx: usize, var: &Variable) -> Option<String> {
    let display = ctx
        .vlabel_map
        .get(&var_idx)
        .copied()
        .unwrap_or(VLabelDisplay::Default);
    match display {
        VLabelDisplay::None => None,
        VLabelDisplay::Name => Some(var.name.clone()),
        VLabelDisplay::Label | VLabelDisplay::Default => {
            if var.label.is_empty() {
                Some(var.name.clone())
            } else {
                Some(var.label.clone())
            }
        }
        VLabelDisplay::Both => {
            if var.label.is_empty() {
                Some(var.name.clone())
            } else {
                Some(format!("{} ({})", var.name, var.label))
            }
        }
    }
}

struct ResolvedCategories {
    entries: Vec<CatEntry>,
    base_universe: Vec<CatKey>,
    include_user_missing: bool,
    all_known: Vec<(CatKey, bool)>,
    subtotals: Vec<Vec<CatKey>>,
    explicit_keys: HashSet<CatKey>,
}

fn resolve_categories(
    ctx: &PlanCtx<'_>,
    var_idx: usize,
    var: &Variable,
) -> Result<ResolvedCategories> {
    let default_cs = CategoriesSpec::default();
    let cs = ctx.cat_specs.get(&var_idx).copied().unwrap_or(&default_cs);
    let has_missing_in_explicit = cs
        .explicit_items
        .as_ref()
        .is_some_and(|items| items.iter().any(|it| matches!(it, CategoryItem::Missing)));
    let include_user_missing = cs.missing == MissingPolicy::Include
        || has_missing_in_explicit
        || ctx.session_include_missing;

    // Collect observed categories and their weighted counts.
    let mut counts: BTreeMap<CatKey, (f64, bool)> = BTreeMap::new();
    let n_cases = ctx.ds.n_cases();
    match &ctx.ds.columns[var_idx].values {
        ColumnValues::Num(col) => {
            for (case, &val) in col.iter().enumerate().take(n_cases) {
                if is_sysmiss(val) {
                    continue;
                }
                let w = case_weight(ctx.ds, ctx.weight_override, case);
                if w <= 0.0 {
                    continue;
                }
                let is_um = var.missing.is_missing_num(val);
                let key = CatKey::from_f64(val);
                let entry = counts.entry(key).or_insert((0.0, is_um));
                entry.0 += w;
            }
        }
        ColumnValues::Str(col) => {
            for (case, opt) in col.iter().enumerate().take(n_cases) {
                let Some(s) = opt.as_deref() else {
                    continue;
                };
                let w = case_weight(ctx.ds, ctx.weight_override, case);
                if w <= 0.0 {
                    continue;
                }
                let trimmed = s.trim_end();
                if trimmed.is_empty() && s.trim().is_empty() {
                    // Blank string is treated as valid empty string only if labeled,
                    // otherwise SPSS treats all-blank strings as empty/missing in many datasets;
                    // preserve non-empty strings or explicitly labeled strings.
                    if var
                        .value_labels
                        .as_ref()
                        .and_then(|vl| vl.get_str(s).or_else(|| vl.get_str(trimmed)))
                        .is_none()
                    {
                        continue;
                    }
                }
                let is_um = var.missing.is_missing_str(s) || var.missing.is_missing_str(trimmed);
                let key = CatKey::Str(trimmed.to_string());
                let entry = counts.entry(key).or_insert((0.0, is_um));
                entry.0 += w;
            }
        }
    }

    // If EMPTY=INCLUDE (or explicit items name a value), also register defined value labels.
    if (cs.empty == EmptyPolicy::Include || cs.explicit_items.is_some())
        && let Some(vl) = &var.value_labels
    {
        for (val, _) in &vl.labels {
            match val {
                stubhead_core::Value::Num(n) if !is_sysmiss(*n) => {
                    let is_um = var.missing.is_missing_num(*n);
                    counts.entry(CatKey::from_f64(*n)).or_insert((0.0, is_um));
                }
                stubhead_core::Value::Str(s) => {
                    let trimmed = s.trim_end();
                    let is_um =
                        var.missing.is_missing_str(s) || var.missing.is_missing_str(trimmed);
                    counts
                        .entry(CatKey::Str(trimmed.to_string()))
                        .or_insert((0.0, is_um));
                }
                _ => {}
            }
        }
    }

    let all_known: Vec<(CatKey, bool)> =
        counts.iter().map(|(k, &(_, um))| (k.clone(), um)).collect();

    let mut entries: Vec<CatEntry> = Vec::new();
    let mut base_universe: Vec<CatKey> = Vec::new();
    let mut subtotals: Vec<Vec<CatKey>> = Vec::new();
    let mut explicit_keys: HashSet<CatKey> = HashSet::new();
    let mut hidden_source_keys: HashSet<CatKey> = HashSet::new();

    if let Some(items) = &cs.explicit_items {
        // First collect all explicitly referenced concrete values so OTHERNM knows what to skip.
        for item in items {
            match item {
                CategoryItem::Value(lit) => {
                    explicit_keys.insert(lit_to_key(lit));
                }
                CategoryItem::Range { lo, hi } => {
                    for (k, is_um) in &all_known {
                        if !*is_um && key_in_range(k, *lo, *hi) {
                            explicit_keys.insert(k.clone());
                        }
                    }
                }
                _ => {}
            }
        }

        let mut since_last_subtotal: Vec<CatKey> = Vec::new();

        for item in items {
            match item {
                CategoryItem::Value(lit) => {
                    let key = lit_to_key(lit);
                    let is_um = key_is_user_missing(var, &key);
                    let count = counts.get(&key).map(|(c, _)| *c).unwrap_or(0.0);
                    if count == 0.0
                        && cs.empty == EmptyPolicy::Exclude
                        && !counts.contains_key(&key)
                    {
                        // Still include explicitly requested values (SPSS shows explicit items).
                    }
                    let label = format_cat_label(var, &key);
                    entries.push(CatEntry {
                        label,
                        kind: CatEntryKind::Value(key.clone()),
                        is_missing: is_um,
                    });
                    if !base_universe.contains(&key) {
                        base_universe.push(key.clone());
                    }
                    since_last_subtotal.push(key);
                }
                CategoryItem::Range { lo, hi } => {
                    let mut matched: Vec<(CatKey, f64)> = counts
                        .iter()
                        .filter_map(|(k, &(c, is_um))| {
                            if !is_um
                                && key_in_range(k, *lo, *hi)
                                && (c > 0.0 || cs.empty == EmptyPolicy::Include)
                            {
                                Some((k.clone(), c))
                            } else {
                                None
                            }
                        })
                        .collect();
                    sort_cat_pairs(var, &mut matched, cs.order, cs.key);
                    for (key, _) in matched {
                        let label = format_cat_label(var, &key);
                        entries.push(CatEntry {
                            label,
                            kind: CatEntryKind::Value(key.clone()),
                            is_missing: false,
                        });
                        if !base_universe.contains(&key) {
                            base_universe.push(key.clone());
                        }
                        since_last_subtotal.push(key);
                    }
                }
                CategoryItem::Missing => {
                    let mut matched: Vec<(CatKey, f64)> = counts
                        .iter()
                        .filter_map(|(k, &(c, is_um))| {
                            if is_um && (c > 0.0 || cs.empty == EmptyPolicy::Include) {
                                Some((k.clone(), c))
                            } else {
                                None
                            }
                        })
                        .collect();
                    sort_cat_pairs(var, &mut matched, cs.order, cs.key);
                    for (key, _) in matched {
                        let label = format_cat_label(var, &key);
                        entries.push(CatEntry {
                            label,
                            kind: CatEntryKind::Value(key.clone()),
                            is_missing: true,
                        });
                        if !base_universe.contains(&key) {
                            base_universe.push(key.clone());
                        }
                        since_last_subtotal.push(key);
                    }
                }
                CategoryItem::OtherNm => {
                    let mut matched: Vec<(CatKey, f64)> = counts
                        .iter()
                        .filter_map(|(k, &(c, is_um))| {
                            if !is_um
                                && !explicit_keys.contains(k)
                                && (c > 0.0 || cs.empty == EmptyPolicy::Include)
                            {
                                Some((k.clone(), c))
                            } else {
                                None
                            }
                        })
                        .collect();
                    sort_cat_pairs(var, &mut matched, cs.order, cs.key);
                    for (key, _) in matched {
                        let label = format_cat_label(var, &key);
                        entries.push(CatEntry {
                            label,
                            kind: CatEntryKind::Value(key.clone()),
                            is_missing: false,
                        });
                        if !base_universe.contains(&key) {
                            base_universe.push(key.clone());
                        }
                        since_last_subtotal.push(key);
                    }
                }
                CategoryItem::Subtotal {
                    label,
                    hide_details,
                } => {
                    let members = std::mem::take(&mut since_last_subtotal);
                    if *hide_details {
                        for k in &members {
                            hidden_source_keys.insert(k.clone());
                        }
                    }
                    subtotals.push(members.clone());
                    entries.push(CatEntry {
                        label: label.clone().unwrap_or_else(|| "Subtotal".to_string()),
                        kind: CatEntryKind::Subtotal(members),
                        is_missing: false,
                    });
                }
                CategoryItem::Computed(name) => {
                    let pc = ctx.pcompute_map.get(name).ok_or_else(|| {
                        Error::semantic(format!(
                            "CTABLES: /PCOMPUTE &{name} referenced in /CATEGORIES not defined"
                        ))
                    })?;
                    let pp = ctx.pprop_map.get(name).copied();
                    let label = pp
                        .and_then(|p| p.label.clone())
                        .unwrap_or_else(|| format!("&{name}"));
                    let formats = pp.map(|p| p.formats.clone()).unwrap_or_default();
                    if pp.is_some_and(|p| p.hide_source) {
                        collect_pexpr_source_keys(
                            &pc.expr,
                            &all_known,
                            &explicit_keys,
                            &mut hidden_source_keys,
                        );
                    }
                    entries.push(CatEntry {
                        label,
                        kind: CatEntryKind::Computed {
                            name: name.clone(),
                            expr: pc.expr.clone(),
                            formats,
                        },
                        is_missing: false,
                    });
                }
            }
        }

        // Remove source categories hidden by HSUBTOTAL or HIDESOURCECATS=YES
        // (keep base_universe intact so denominators and Total stay exact).
        if !hidden_source_keys.is_empty() {
            entries.retain(|e| match &e.kind {
                CatEntryKind::Value(k) => !hidden_source_keys.contains(k),
                _ => true,
            });
        }
    } else {
        // Default category discovery: valid categories (+ user-missing if MISSING=INCLUDE).
        let mut valid_pairs: Vec<(CatKey, f64)> = Vec::new();
        let mut missing_pairs: Vec<(CatKey, f64)> = Vec::new();

        for (k, &(c, is_um)) in &counts {
            if c == 0.0 && cs.empty == EmptyPolicy::Exclude {
                continue;
            }
            if is_um {
                if include_user_missing {
                    missing_pairs.push((k.clone(), c));
                }
            } else {
                valid_pairs.push((k.clone(), c));
            }
        }

        sort_cat_pairs(var, &mut valid_pairs, cs.order, cs.key);
        sort_cat_pairs(var, &mut missing_pairs, cs.order, cs.key);

        for (k, _) in valid_pairs {
            let label = format_cat_label(var, &k);
            base_universe.push(k.clone());
            entries.push(CatEntry {
                label,
                kind: CatEntryKind::Value(k),
                is_missing: false,
            });
        }
        for (k, _) in missing_pairs {
            let label = format_cat_label(var, &k);
            base_universe.push(k.clone());
            entries.push(CatEntry {
                label,
                kind: CatEntryKind::Value(k),
                is_missing: true,
            });
        }
    }

    if cs.total {
        let total_entry = CatEntry {
            label: cs
                .total_label
                .clone()
                .unwrap_or_else(|| "Total".to_string()),
            kind: CatEntryKind::Total(base_universe.clone()),
            is_missing: false,
        };
        match cs.position {
            TotalPosition::After => entries.push(total_entry),
            TotalPosition::Before => entries.insert(0, total_entry),
        }
    }

    Ok(ResolvedCategories {
        entries,
        base_universe,
        include_user_missing,
        all_known,
        subtotals,
        explicit_keys,
    })
}

fn lit_to_key(lit: &CatLiteral) -> CatKey {
    match lit {
        CatLiteral::Num(n) => CatKey::from_f64(*n),
        CatLiteral::Str(s) => CatKey::Str(s.trim_end().to_string()),
    }
}

pub fn key_in_range(key: &CatKey, lo: Option<f64>, hi: Option<f64>) -> bool {
    let Some(v) = key.as_f64() else {
        return false;
    };
    if let Some(l) = lo
        && v < l
    {
        return false;
    }
    if let Some(h) = hi
        && v > h
    {
        return false;
    }
    true
}

fn key_is_user_missing(var: &Variable, key: &CatKey) -> bool {
    match key {
        CatKey::Num(_) => key.as_f64().is_some_and(|v| var.missing.is_missing_num(v)),
        CatKey::Str(s) => var.missing.is_missing_str(s),
    }
}

fn collect_pexpr_source_keys(
    expr: &PExpr,
    all_known: &[(CatKey, bool)],
    explicit_keys: &HashSet<CatKey>,
    out: &mut HashSet<CatKey>,
) {
    match expr {
        PExpr::Number(_) | PExpr::ComputedRef(_) | PExpr::SubtotalRef(_) => {}
        PExpr::UnaryNeg(inner) => collect_pexpr_source_keys(inner, all_known, explicit_keys, out),
        PExpr::Binary { left, right, .. } => {
            collect_pexpr_source_keys(left, all_known, explicit_keys, out);
            collect_pexpr_source_keys(right, all_known, explicit_keys, out);
        }
        PExpr::CatRef(target) => {
            for k in resolve_ptarget_keys(target, all_known, explicit_keys) {
                out.insert(k);
            }
        }
    }
}

pub fn resolve_ptarget_keys(
    target: &PTarget,
    all_known: &[(CatKey, bool)],
    explicit_keys: &HashSet<CatKey>,
) -> Vec<CatKey> {
    match target {
        PTarget::Value(lit) => vec![lit_to_key(lit)],
        PTarget::Range { lo, hi } => all_known
            .iter()
            .filter_map(|(k, is_um)| {
                if !*is_um && key_in_range(k, *lo, *hi) {
                    Some(k.clone())
                } else {
                    None
                }
            })
            .collect(),
        PTarget::Missing => all_known
            .iter()
            .filter_map(|(k, is_um)| if *is_um { Some(k.clone()) } else { None })
            .collect(),
        PTarget::OtherNm => all_known
            .iter()
            .filter_map(|(k, is_um)| {
                if !*is_um && !explicit_keys.contains(k) {
                    Some(k.clone())
                } else {
                    None
                }
            })
            .collect(),
    }
}

fn sort_cat_pairs(var: &Variable, pairs: &mut [(CatKey, f64)], order: SortOrder, key: SortKey) {
    pairs.sort_by(|a, b| {
        let ord = match key {
            SortKey::Value => cmp_cat_key(&a.0, &b.0),
            SortKey::Label => format_cat_label(var, &a.0).cmp(&format_cat_label(var, &b.0)),
            SortKey::Count => a.1.total_cmp(&b.1).then_with(|| cmp_cat_key(&a.0, &b.0)),
        };
        match order {
            SortOrder::Ascending => ord,
            SortOrder::Descending => ord.reverse(),
        }
    });
}

fn cmp_cat_key(a: &CatKey, b: &CatKey) -> std::cmp::Ordering {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        _ => a.cmp(b),
    }
}

pub fn format_cat_label(var: &Variable, key: &CatKey) -> String {
    match key {
        CatKey::Num(_) => {
            let v = key.as_f64().unwrap_or(f64::NAN);
            if let Some(vl) = &var.value_labels
                && let Some(lbl) = vl.get_num(v)
            {
                return lbl.to_string();
            }
            let text = var
                .print_format
                .format_num(v)
                .ok()
                .filter(|s| !s.contains('*'))
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| format!("{v}"));
            if let Some(rest) = text.strip_prefix("0.") {
                format!(".{rest}")
            } else if let Some(rest) = text.strip_prefix("-0.") {
                format!("-.{rest}")
            } else {
                text
            }
        }
        CatKey::Str(s) => {
            if let Some(vl) = &var.value_labels
                && let Some(lbl) = vl.get_str(s)
            {
                return lbl.to_string();
            }
            s.clone()
        }
    }
}
