//! KM: Kaplan-Meier product-limit survival analysis — Case Processing Summary,
//! Survival Table (cumulative survival estimate & Greenwood SE), Means and
//! Medians for Survival Time (with 95% CIs), Percentiles, Overall Comparisons
//! (Log Rank Mantel-Cox, Breslow Generalized Wilcoxon, Tarone-Ware, with
//! optional stratification), and step-function survival curve charts.

use std::collections::BTreeMap;

use stubhead_core::{
    Cell, Chart, ChartKind, ChartSeries, ColumnValues, Command, Dataset, Error, OutputItem, Result,
    Session, Table, Token, TokenKind,
};

use crate::data::{
    case_usable, case_weight, count_cell, include_user_missing, is_sysmiss, num_cell, num_column,
    numeric_label, parse_subcommands, signed_numbers, spss_pct_cell, string_label, var_display,
    words,
};
use crate::dist;
use crate::linalg::solve_linear;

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

#[derive(Clone, Debug)]
enum EventMatcher {
    Nums(Vec<f64>),
    Range(f64, f64),
    Strs(Vec<String>),
}

impl EventMatcher {
    fn matches(&self, ds: &Dataset, var: usize, case: usize) -> bool {
        match (&self, &ds.columns[var].values) {
            (EventMatcher::Nums(vals), ColumnValues::Num(col)) => {
                let x = col[case];
                vals.iter().any(|&v| (x - v).abs() < 1e-9)
            }
            (EventMatcher::Range(lo, hi), ColumnValues::Num(col)) => {
                let x = col[case];
                x >= *lo - 1e-9 && x <= *hi + 1e-9
            }
            (EventMatcher::Strs(vals), ColumnValues::Str(col)) => col[case]
                .as_deref()
                .is_some_and(|s| vals.iter().any(|v| v == s)),
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
struct SurvObs {
    time: f64,
    event: bool,
    weight: f64,
    group_idx: usize,
    stratum_idx: usize,
}

#[derive(Clone, Debug)]
struct KmStep {
    time: f64,
    is_event: bool,
    survival: f64,
    se: f64,
    cum_events: f64,
    remaining: f64,
}

#[derive(Clone, Debug)]
struct KmSummary {
    total_w: f64,
    events_w: f64,
    censored_w: f64,
    steps: Vec<KmStep>,
    /// Distinct event-only curve points `(time, survival, se, n_at_risk, d_events)`
    event_curve: Vec<(f64, f64, f64, f64, f64)>,
    max_time: f64,
    mean: f64,
    mean_se: f64,
    mean_lo: f64,
    mean_hi: f64,
    median: f64,
    median_se: f64,
    median_lo: f64,
    median_hi: f64,
    q25: f64,
    q25_se: f64,
    q75: f64,
    q75_se: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RankWeight {
    LogRank,
    Breslow,
    TaroneWare,
}

impl RankWeight {
    fn label(self) -> &'static str {
        match self {
            RankWeight::LogRank => "Log Rank (Mantel-Cox)",
            RankWeight::Breslow => "Breslow (Generalized Wilcoxon)",
            RankWeight::TaroneWare => "Tarone-Ware",
        }
    }
}

pub fn run(session: &mut Session, command: &Command) -> Result<()> {
    let include_missing = include_user_missing(session, command);
    let items = {
        let ds = session.active();
        build(ds, command, include_missing)?
    };
    for item in items {
        session.emit(item);
    }
    Ok(())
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

fn parse_status(ds: &Dataset, tokens: &[Token]) -> Result<(usize, EventMatcher)> {
    // Expect `[=] varname ( val [val2 | THRU hi] )` or `[=] varname EVENT ( val )`.
    let mut var_idx = None;
    let mut after_var = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        if matches!(tok.kind, TokenKind::Punct('=')) {
            continue;
        }
        if let TokenKind::Word(w) = &tok.kind
            && let Some(idx) = ds.dict.by_name(w)
        {
            var_idx = Some(idx);
            after_var = i + 1;
            break;
        }
    }
    let status_var =
        var_idx.ok_or_else(|| Error::semantic("KM /STATUS: status variable not found"))?;
    let rest = &tokens[after_var..];

    // Collect tokens inside `(...)` if present, otherwise after `EVENT`.
    let inner: &[Token] = if let Some(lp) = rest
        .iter()
        .position(|t| matches!(t.kind, TokenKind::Punct('(')))
    {
        let rp = rest[lp + 1..]
            .iter()
            .position(|t| matches!(t.kind, TokenKind::Punct(')')))
            .map(|p| lp + 1 + p)
            .unwrap_or(rest.len());
        &rest[lp + 1..rp]
    } else {
        rest
    };

    match &ds.columns[status_var].values {
        ColumnValues::Num(_) => {
            let nums = signed_numbers(inner);
            if nums.is_empty() {
                return Err(Error::semantic(
                    "KM /STATUS: expected event value(s) in parentheses",
                ));
            }
            if inner.iter().any(|t| t.is_word("THRU")) && nums.len() >= 2 {
                Ok((status_var, EventMatcher::Range(nums[0], nums[1])))
            } else {
                Ok((status_var, EventMatcher::Nums(nums)))
            }
        }
        ColumnValues::Str(_) => {
            let strs: Vec<String> = inner
                .iter()
                .filter_map(|t| match &t.kind {
                    TokenKind::Str(s) => Some(s.clone()),
                    TokenKind::Word(w) if !w.eq_ignore_ascii_case("EVENT") => Some(w.clone()),
                    _ => None,
                })
                .collect();
            if strs.is_empty() {
                return Err(Error::semantic(
                    "KM /STATUS: expected string event value in parentheses",
                ));
            }
            Ok((status_var, EventMatcher::Strs(strs)))
        }
    }
}

fn first_var(ds: &Dataset, tokens: &[Token]) -> Option<usize> {
    for tok in tokens {
        if let TokenKind::Word(w) = &tok.kind
            && let Some(idx) = ds.dict.by_name(w)
        {
            return Some(idx);
        }
    }
    None
}

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<OutputItem>> {
    let subs = parse_subcommands(&command.tokens);

    // Body: `time [BY factor]`
    let (time_var, factor_var) =
        if let Some(by_pos) = subs.body.iter().position(|t| t.is_word("BY")) {
            let tv = first_var(ds, &subs.body[..by_pos])
                .ok_or_else(|| Error::semantic("KM: missing time variable"))?;
            let fv = first_var(ds, &subs.body[by_pos + 1..])
                .ok_or_else(|| Error::semantic("KM: missing factor variable after BY"))?;
            (tv, Some(fv))
        } else {
            let tv = first_var(ds, &subs.body)
                .ok_or_else(|| Error::semantic("KM: missing time variable"))?;
            (tv, None)
        };

    let time_col = num_column(ds, time_var).ok_or_else(|| {
        Error::semantic(format!(
            "KM: time variable '{}' must be numeric",
            ds.dict.vars[time_var].name
        ))
    })?;

    let status_tokens = subs
        .get("STATUS")
        .ok_or_else(|| Error::semantic("KM: /STATUS subcommand is required"))?;
    let (status_var, event_matcher) = parse_status(ds, status_tokens)?;

    let strata_var = subs.get("STRATA").and_then(|t| first_var(ds, t));

    // Parse /PRINT options (default: TABLE and MEAN).
    let mut print_table = true;
    let mut print_mean = true;
    if let Some(toks) = subs.get("PRINT") {
        let ws = words(toks);
        if ws.iter().any(|w| w == "NONE") {
            print_table = false;
            print_mean = false;
        } else if !ws.is_empty() {
            print_table = ws.iter().any(|w| w == "TABLE");
            print_mean = ws.iter().any(|w| w == "MEAN");
        }
    }
    let want_percentiles = subs.has("PERCENTILES");
    let want_plot = subs
        .get("PLOT")
        .is_some_and(|t| words(t).iter().any(|w| w == "SURVIVAL" || w == "ALL"));

    // Parse /COMPARE options.
    let mut compare_tests: Vec<RankWeight> = Vec::new();
    let mut compare_pooled = false;
    if let Some(toks) = subs.get("COMPARE") {
        let ws = words(toks);
        for w in &ws {
            match w.as_str() {
                "LOGRANK" => {
                    if !compare_tests.contains(&RankWeight::LogRank) {
                        compare_tests.push(RankWeight::LogRank);
                    }
                }
                "BRESLOW" => {
                    if !compare_tests.contains(&RankWeight::Breslow) {
                        compare_tests.push(RankWeight::Breslow);
                    }
                }
                "TARONE" => {
                    if !compare_tests.contains(&RankWeight::TaroneWare) {
                        compare_tests.push(RankWeight::TaroneWare);
                    }
                }
                "POOLED" => compare_pooled = true,
                _ => {}
            }
        }
        if compare_tests.is_empty() {
            compare_tests.push(RankWeight::LogRank);
        }
    }

    // Collect distinct factor keys and strata keys.
    let mut group_keys: Vec<CatKey> = Vec::new();
    let mut strata_keys: Vec<CatKey> = Vec::new();
    for (c, &t) in time_col.iter().enumerate().take(ds.n_cases()) {
        if case_weight(ds, c) <= 0.0
            || !case_usable(ds, time_var, c, include_missing)
            || !case_usable(ds, status_var, c, include_missing)
        {
            continue;
        }
        if is_sysmiss(t) || t < 0.0 {
            continue;
        }
        if let Some(fv) = factor_var {
            let Some(k) = case_key(ds, fv, c, include_missing) else {
                continue;
            };
            if !group_keys.contains(&k) {
                group_keys.push(k);
            }
        }
        if let Some(sv) = strata_var {
            let Some(k) = case_key(ds, sv, c, include_missing) else {
                continue;
            };
            if !strata_keys.contains(&k) {
                strata_keys.push(k);
            }
        }
    }
    group_keys.sort_by(|a, b| a.cmp_key(b));
    strata_keys.sort_by(|a, b| a.cmp_key(b));

    let group_labels: Vec<String> = match factor_var {
        Some(fv) => group_keys.iter().map(|k| key_label(ds, fv, k)).collect(),
        None => vec!["Overall".into()],
    };
    let strata_labels: Vec<String> = match strata_var {
        Some(sv) => strata_keys.iter().map(|k| key_label(ds, sv, k)).collect(),
        None => vec!["".into()],
    };

    // Build observations.
    let mut obs: Vec<SurvObs> = Vec::new();
    for (c, &t) in time_col.iter().enumerate().take(ds.n_cases()) {
        let w = case_weight(ds, c);
        if w <= 0.0
            || !case_usable(ds, time_var, c, include_missing)
            || !case_usable(ds, status_var, c, include_missing)
        {
            continue;
        }
        if is_sysmiss(t) || t < 0.0 {
            continue;
        }
        let g_idx = match factor_var {
            Some(fv) => {
                let Some(k) = case_key(ds, fv, c, include_missing) else {
                    continue;
                };
                group_keys.iter().position(|gk| gk == &k).unwrap()
            }
            None => 0,
        };
        let s_idx = match strata_var {
            Some(sv) => {
                let Some(k) = case_key(ds, sv, c, include_missing) else {
                    continue;
                };
                strata_keys.iter().position(|sk| sk == &k).unwrap()
            }
            None => 0,
        };
        let is_ev = event_matcher.matches(ds, status_var, c);
        obs.push(SurvObs {
            time: t,
            event: is_ev,
            weight: w,
            group_idx: g_idx,
            stratum_idx: s_idx,
        });
    }

    if obs.is_empty() {
        return Err(Error::semantic("KM: no valid cases"));
    }

    let n_groups = group_labels.len();
    let n_strata = strata_labels.len();
    let has_factor = factor_var.is_some();
    let has_strata = strata_var.is_some();
    let factor_lbl = factor_var.map(|v| var_display(ds, v)).unwrap_or_default();
    let strata_lbl = strata_var.map(|v| var_display(ds, v)).unwrap_or_default();
    let time_lbl = var_display(ds, time_var);

    // Compute KM curves per (stratum, group) and overall.
    let mut summaries: Vec<Vec<KmSummary>> = Vec::with_capacity(n_strata);
    for s in 0..n_strata {
        let mut row = Vec::with_capacity(n_groups);
        for g in 0..n_groups {
            let slice: Vec<&SurvObs> = obs
                .iter()
                .filter(|o| o.stratum_idx == s && o.group_idx == g)
                .collect();
            row.push(compute_km(&slice));
        }
        summaries.push(row);
    }
    let all_refs: Vec<&SurvObs> = obs.iter().collect();
    let overall_km = compute_km(&all_refs);

    let mut out = Vec::new();

    // 1. Case Processing Summary
    let mut cps_cols = Vec::new();
    if has_strata {
        cps_cols.push(strata_lbl.clone());
    }
    if has_factor {
        cps_cols.push(factor_lbl.clone());
    } else if !has_strata {
        cps_cols.push("".into());
    }
    cps_cols.extend([
        "Total N".into(),
        "N of Events".into(),
        "Censored N".into(),
        "Censored Percent".into(),
    ]);
    let mut cps = Table::new("Case Processing Summary", cps_cols);
    for s in 0..n_strata {
        for g in 0..n_groups {
            let km = &summaries[s][g];
            let mut r = Vec::new();
            if has_strata {
                r.push(if g == 0 {
                    Cell::Text(strata_labels[s].clone())
                } else {
                    Cell::Empty
                });
            }
            if has_factor {
                r.push(Cell::Text(group_labels[g].clone()));
            } else if !has_strata {
                r.push(Cell::Text("Overall".into()));
            }
            let cens_pct = if km.total_w > 0.0 {
                100.0 * km.censored_w / km.total_w
            } else {
                0.0
            };
            r.push(count_cell(km.total_w));
            r.push(count_cell(km.events_w));
            r.push(count_cell(km.censored_w));
            r.push(spss_pct_cell(cens_pct));
            cps.push_row(r);
        }
    }
    if has_factor || has_strata {
        let mut r = Vec::new();
        if has_strata {
            r.push(Cell::Text("Overall".into()));
        }
        if has_factor {
            r.push(if has_strata {
                Cell::Empty
            } else {
                Cell::Text("Overall".into())
            });
        }
        let cens_pct = if overall_km.total_w > 0.0 {
            100.0 * overall_km.censored_w / overall_km.total_w
        } else {
            0.0
        };
        r.push(count_cell(overall_km.total_w));
        r.push(count_cell(overall_km.events_w));
        r.push(count_cell(overall_km.censored_w));
        r.push(spss_pct_cell(cens_pct));
        cps.push_row(r);
    }
    out.push(OutputItem::Table(cps));

    // 2. Survival Table
    if print_table {
        let mut st_cols = Vec::new();
        if has_strata {
            st_cols.push(strata_lbl.clone());
        }
        if has_factor {
            st_cols.push(factor_lbl.clone());
        }
        st_cols.extend([
            "Time".into(),
            "Status".into(),
            "Cumulative Proportion Surviving Estimate".into(),
            "Std. Error".into(),
            "N of Cumulative Events".into(),
            "N of Remaining Cases".into(),
        ]);
        let mut st = Table::new("Survival Table", st_cols);
        let time_dec = ds.dict.vars[time_var].print_format.decimals.max(3);
        for s in 0..n_strata {
            for g in 0..n_groups {
                let km = &summaries[s][g];
                for (idx, step) in km.steps.iter().enumerate() {
                    let mut r = Vec::new();
                    if has_strata {
                        r.push(if idx == 0 && g == 0 {
                            Cell::Text(strata_labels[s].clone())
                        } else {
                            Cell::Empty
                        });
                    }
                    if has_factor {
                        r.push(if idx == 0 {
                            Cell::Text(group_labels[g].clone())
                        } else {
                            Cell::Empty
                        });
                    }
                    r.push(num_cell(step.time, time_dec));
                    r.push(Cell::Text(if step.is_event {
                        "Event".into()
                    } else {
                        "Censored".into()
                    }));
                    r.push(if step.is_event {
                        num_cell(step.survival, 3)
                    } else {
                        Cell::Empty
                    });
                    r.push(if step.is_event {
                        num_cell(step.se, 3)
                    } else {
                        Cell::Empty
                    });
                    r.push(count_cell(step.cum_events));
                    r.push(count_cell(step.remaining));
                    st.push_row(r);
                }
            }
        }
        out.push(OutputItem::Table(st));
    }

    // 3. Means and Medians for Survival Time
    if print_mean {
        let mut mm_cols = Vec::new();
        if has_strata {
            mm_cols.push(strata_lbl.clone());
        }
        if has_factor {
            mm_cols.push(factor_lbl.clone());
        } else if !has_strata {
            mm_cols.push("".into());
        }
        mm_cols.extend([
            "Mean Estimate".into(),
            "Mean Std. Error".into(),
            "Mean 95% CI Lower Bound".into(),
            "Mean 95% CI Upper Bound".into(),
            "Median Estimate".into(),
            "Median Std. Error".into(),
            "Median 95% CI Lower Bound".into(),
            "Median 95% CI Upper Bound".into(),
        ]);
        let mut mm = Table::new("Means and Medians for Survival Time", mm_cols);
        let push_mm =
            |mm: &mut Table, s_lbl: Option<String>, g_lbl: Option<String>, km: &KmSummary| {
                let mut r = Vec::new();
                if let Some(s) = s_lbl {
                    r.push(if s.is_empty() {
                        Cell::Empty
                    } else {
                        Cell::Text(s)
                    });
                }
                if let Some(g) = g_lbl {
                    r.push(if g.is_empty() {
                        Cell::Empty
                    } else {
                        Cell::Text(g)
                    });
                }
                r.push(num_cell(km.mean, 3));
                r.push(num_cell(km.mean_se, 3));
                r.push(num_cell(km.mean_lo, 3));
                r.push(num_cell(km.mean_hi, 3));
                r.push(num_cell(km.median, 3));
                r.push(num_cell(km.median_se, 3));
                r.push(num_cell(km.median_lo, 3));
                r.push(num_cell(km.median_hi, 3));
                mm.push_row(r);
            };
        for s in 0..n_strata {
            for g in 0..n_groups {
                let sl = if has_strata {
                    Some(if g == 0 {
                        strata_labels[s].clone()
                    } else {
                        String::new()
                    })
                } else {
                    None
                };
                let gl = if has_factor {
                    Some(group_labels[g].clone())
                } else if !has_strata {
                    Some("Overall".into())
                } else {
                    None
                };
                push_mm(&mut mm, sl, gl, &summaries[s][g]);
            }
        }
        if has_factor || has_strata {
            let sl = if has_strata {
                Some("Overall".into())
            } else {
                None
            };
            let gl = if has_factor {
                Some(if has_strata {
                    String::new()
                } else {
                    "Overall".into()
                })
            } else {
                None
            };
            push_mm(&mut mm, sl, gl, &overall_km);
        }
        out.push(OutputItem::Table(mm));
    }

    // 4. Percentiles (optional)
    if want_percentiles {
        let mut p_cols = Vec::new();
        if has_strata {
            p_cols.push(strata_lbl.clone());
        }
        if has_factor {
            p_cols.push(factor_lbl.clone());
        } else if !has_strata {
            p_cols.push("".into());
        }
        p_cols.extend([
            "25.0% Estimate".into(),
            "25.0% Std. Error".into(),
            "50.0% Estimate".into(),
            "50.0% Std. Error".into(),
            "75.0% Estimate".into(),
            "75.0% Std. Error".into(),
        ]);
        let mut pt = Table::new("Percentiles", p_cols);
        for s in 0..n_strata {
            for g in 0..n_groups {
                let km = &summaries[s][g];
                let mut r = Vec::new();
                if has_strata {
                    r.push(if g == 0 {
                        Cell::Text(strata_labels[s].clone())
                    } else {
                        Cell::Empty
                    });
                }
                if has_factor {
                    r.push(Cell::Text(group_labels[g].clone()));
                } else if !has_strata {
                    r.push(Cell::Text("Overall".into()));
                }
                r.push(num_cell(km.q25, 3));
                r.push(num_cell(km.q25_se, 3));
                r.push(num_cell(km.median, 3));
                r.push(num_cell(km.median_se, 3));
                r.push(num_cell(km.q75, 3));
                r.push(num_cell(km.q75_se, 3));
                pt.push_row(r);
            }
        }
        out.push(OutputItem::Table(pt));
    }

    // 5. Overall Comparisons (Log Rank, Breslow, Tarone-Ware)
    if has_factor && n_groups >= 2 && !compare_tests.is_empty() {
        let mut oc = Table::new(
            "Overall Comparisons",
            vec!["".into(), "Chi-Square".into(), "df".into(), "Sig.".into()],
        );
        let strata_slices: Vec<Vec<&SurvObs>> = if has_strata && compare_pooled {
            (0..n_strata)
                .map(|s| obs.iter().filter(|o| o.stratum_idx == s).collect())
                .collect()
        } else {
            vec![obs.iter().collect()]
        };
        for test in &compare_tests {
            let (chi2, df, sig) = weighted_rank_test(&strata_slices, n_groups, *test);
            oc.push_row(vec![
                Cell::Text(test.label().into()),
                num_cell(chi2, 3),
                count_cell(df as f64),
                num_cell(sig, 3),
            ]);
        }
        out.push(OutputItem::Table(oc));
    }

    // 6. Survival curve chart (`/PLOT=SURVIVAL`)
    if want_plot {
        let title = if has_factor {
            format!("Survival Functions by {factor_lbl}")
        } else {
            format!("Survival Function: {time_lbl}")
        };
        let mut chart = Chart::new(ChartKind::Line, title, time_lbl, "Cum Survival");
        for s in 0..n_strata {
            for g in 0..n_groups {
                let km = &summaries[s][g];
                let mut xs = vec![0.0];
                let mut ys = vec![1.0];
                let mut prev_s = 1.0;
                for &(t, surv, _, _, _) in &km.event_curve {
                    xs.push(t);
                    ys.push(prev_s);
                    xs.push(t);
                    ys.push(surv);
                    prev_s = surv;
                }
                if km.max_time > *xs.last().unwrap_or(&0.0) {
                    xs.push(km.max_time);
                    ys.push(prev_s);
                }
                let series_name = match (has_strata, has_factor) {
                    (true, true) => format!("{} / {}", strata_labels[s], group_labels[g]),
                    (true, false) => strata_labels[s].clone(),
                    (false, true) => group_labels[g].clone(),
                    (false, false) => "Survival".into(),
                };
                chart = chart.with_series(ChartSeries {
                    name: series_name,
                    categories: Vec::new(),
                    x: xs,
                    y: ys,
                });
            }
        }
        out.push(OutputItem::Chart(chart));
    }

    Ok(out)
}

fn compute_km(obs: &[&SurvObs]) -> KmSummary {
    let total_w: f64 = obs.iter().map(|o| o.weight).sum();
    let events_w: f64 = obs.iter().filter(|o| o.event).map(|o| o.weight).sum();
    let censored_w = (total_w - events_w).max(0.0);
    if obs.is_empty() || total_w <= 0.0 {
        return KmSummary {
            total_w,
            events_w,
            censored_w,
            steps: Vec::new(),
            event_curve: Vec::new(),
            max_time: 0.0,
            mean: f64::NAN,
            mean_se: f64::NAN,
            mean_lo: f64::NAN,
            mean_hi: f64::NAN,
            median: f64::NAN,
            median_se: f64::NAN,
            median_lo: f64::NAN,
            median_hi: f64::NAN,
            q25: f64::NAN,
            q25_se: f64::NAN,
            q75: f64::NAN,
            q75_se: f64::NAN,
        };
    }

    // Group observations by exact time (events precede censorings at the same time).
    let mut by_time: BTreeMap<u64, (f64, f64, f64)> = BTreeMap::new();
    for o in obs {
        let key = o.time.to_bits();
        let entry = by_time.entry(key).or_insert((o.time, 0.0, 0.0));
        if o.event {
            entry.1 += o.weight;
        } else {
            entry.2 += o.weight;
        }
    }
    let mut time_entries: Vec<(f64, f64, f64)> = by_time.into_values().collect();
    time_entries.sort_by(|a, b| a.0.total_cmp(&b.0));

    let max_time = time_entries.last().map(|e| e.0).unwrap_or(0.0);

    let mut at_risk = total_w;
    let mut cum_events = 0.0;
    let mut surv = 1.0;
    let mut greenwood_sum = 0.0;
    let mut steps = Vec::new();
    let mut event_curve = Vec::new();

    for &(t, d, c) in &time_entries {
        if d > 0.0 {
            let n_risk = at_risk;
            surv *= 1.0 - d / n_risk;
            if n_risk > d {
                greenwood_sum += d / (n_risk * (n_risk - d));
            }
            let se = if surv > 0.0 && n_risk > d {
                surv * greenwood_sum.sqrt()
            } else if surv == 0.0 {
                0.0
            } else {
                f64::NAN
            };
            cum_events += d;
            at_risk = (at_risk - d).max(0.0);
            steps.push(KmStep {
                time: t,
                is_event: true,
                survival: surv,
                se,
                cum_events,
                remaining: at_risk,
            });
            event_curve.push((t, surv, se, n_risk, d));
        }
        if c > 0.0 {
            at_risk = (at_risk - c).max(0.0);
            steps.push(KmStep {
                time: t,
                is_event: false,
                survival: surv,
                se: f64::NAN,
                cum_events,
                remaining: at_risk,
            });
        }
    }

    // Restricted Mean Survival Time (area under KM curve from 0 to max_time) & Irwin-Greenwood SE.
    let mut mean = 0.0;
    let mut prev_t = 0.0;
    let mut prev_s = 1.0;
    for &(t, s, _, _, _) in &event_curve {
        mean += prev_s * (t - prev_t);
        prev_t = t;
        prev_s = s;
    }
    mean += prev_s * (max_time - prev_t);

    // Remaining area A_i = integral from t_i to max_time of S(u) du.
    let m = event_curve.len();
    let mut area_after = vec![0.0; m];
    if m > 0 {
        let mut rem = event_curve[m - 1].1 * (max_time - event_curve[m - 1].0);
        area_after[m - 1] = rem;
        for i in (0..m - 1).rev() {
            rem += event_curve[i].1 * (event_curve[i + 1].0 - event_curve[i].0);
            area_after[i] = rem;
        }
    }
    let mut mean_var = 0.0;
    for (i, &(_, _, _, n_risk, d)) in event_curve.iter().enumerate() {
        if n_risk > d {
            mean_var += (d / (n_risk * (n_risk - d))) * area_after[i] * area_after[i];
        }
    }
    let mean_se = if events_w > 0.0 {
        mean_var.sqrt()
    } else {
        f64::NAN
    };
    let z = dist::norm_quantile_two_tail(0.05);
    let mean_lo = mean - z * mean_se;
    let mean_hi = mean + z * mean_se;

    // Percentiles (25% failure = S<=0.75, 50% median = S<=0.50, 75% failure = S<=0.25).
    let (q25, q25_se) = km_percentile(&event_curve, max_time, 0.25);
    let (median, median_se) = km_percentile(&event_curve, max_time, 0.50);
    let (q75, q75_se) = km_percentile(&event_curve, max_time, 0.75);
    let median_lo = median - z * median_se;
    let median_hi = median + z * median_se;

    KmSummary {
        total_w,
        events_w,
        censored_w,
        steps,
        event_curve,
        max_time,
        mean,
        mean_se,
        mean_lo,
        mean_hi,
        median,
        median_se,
        median_lo,
        median_hi,
        q25,
        q25_se,
        q75,
        q75_se,
    }
}

/// SPSS KM percentile at failure proportion `p` (survival target `1 - p`) and its SE.
fn km_percentile(event_curve: &[(f64, f64, f64, f64, f64)], max_time: f64, p: f64) -> (f64, f64) {
    let target = 1.0 - p;
    let Some(idx) = event_curve
        .iter()
        .position(|&(_, s, _, _, _)| s <= target + 1e-12)
    else {
        return (f64::NAN, f64::NAN);
    };
    let (t_p, _, se_s, _, _) = event_curve[idx];

    // Linear density estimate f(t_p) = (S(t_u) - S(t_l)) / (t_l - t_u) per SPSS Algorithms.
    let (t_u, s_u) = event_curve
        .iter()
        .rev()
        .find(|&&(_, s, _, _, _)| s >= target + 0.05 - 1e-12)
        .map(|&(t, s, _, _, _)| (t, s))
        .unwrap_or((0.0, 1.0));
    let (t_l, s_l) = event_curve
        .iter()
        .find(|&&(_, s, _, _, _)| s <= target - 0.05 + 1e-12)
        .map(|&(t, s, _, _, _)| (t, s))
        .unwrap_or_else(|| {
            event_curve
                .last()
                .map(|&(_, s, _, _, _)| (max_time, s))
                .unwrap_or((max_time, 0.0))
        });

    let se = if (t_l - t_u).abs() > 1e-12 && (s_u - s_l) > 1e-12 && se_s.is_finite() {
        let f_hat = (s_u - s_l) / (t_l - t_u);
        se_s / f_hat
    } else {
        f64::NAN
    };
    (t_p, se)
}

/// Multi-group (and optionally stratified pooled) weighted log-rank / Breslow / Tarone-Ware test.
fn weighted_rank_test(
    strata_slices: &[Vec<&SurvObs>],
    n_groups: usize,
    weight_kind: RankWeight,
) -> (f64, usize, f64) {
    let df = n_groups - 1;
    let mut u_total = vec![0.0; n_groups];
    let mut v_total = vec![vec![0.0; n_groups]; n_groups];

    for stratum_obs in strata_slices {
        if stratum_obs.is_empty() {
            continue;
        }
        // Gather distinct times with per-group events & censorings.
        let mut by_time: BTreeMap<u64, (f64, Vec<f64>, Vec<f64>)> = BTreeMap::new();
        let mut at_risk = vec![0.0; n_groups];
        for o in stratum_obs {
            at_risk[o.group_idx] += o.weight;
            let entry = by_time
                .entry(o.time.to_bits())
                .or_insert_with(|| (o.time, vec![0.0; n_groups], vec![0.0; n_groups]));
            if o.event {
                entry.1[o.group_idx] += o.weight;
            } else {
                entry.2[o.group_idx] += o.weight;
            }
        }
        let mut entries: Vec<(f64, Vec<f64>, Vec<f64>)> = by_time.into_values().collect();
        entries.sort_by(|a, b| a.0.total_cmp(&b.0));

        for (_, d_vec, c_vec) in entries {
            let n_j: f64 = at_risk.iter().sum();
            let d_j: f64 = d_vec.iter().sum();
            if d_j > 0.0 && n_j > 0.0 {
                let w_j = match weight_kind {
                    RankWeight::LogRank => 1.0,
                    RankWeight::Breslow => n_j,
                    RankWeight::TaroneWare => n_j.sqrt(),
                };
                for g in 0..n_groups {
                    let e_gj = d_j * (at_risk[g] / n_j);
                    u_total[g] += w_j * (d_vec[g] - e_gj);
                }
                if n_j > 1.0 {
                    let factor = w_j * w_j * (d_j * (n_j - d_j)) / (n_j - 1.0);
                    for g in 0..n_groups {
                        let pg = at_risk[g] / n_j;
                        for h in 0..n_groups {
                            let ph = at_risk[h] / n_j;
                            let delta = if g == h { 1.0 } else { 0.0 };
                            v_total[g][h] += factor * pg * (delta - ph);
                        }
                    }
                }
            }
            for g in 0..n_groups {
                at_risk[g] = (at_risk[g] - d_vec[g] - c_vec[g]).max(0.0);
            }
        }
    }

    // Solve chi2 = u_sub^T V_sub^{-1} u_sub using first (G - 1) groups.
    let u_sub: Vec<f64> = u_total[..df].to_vec();
    let v_sub: Vec<Vec<f64>> = (0..df).map(|i| v_total[i][..df].to_vec()).collect();
    let Some(sol) = solve_linear(&v_sub, &u_sub) else {
        return (f64::NAN, df, f64::NAN);
    };
    let chi2: f64 = u_sub
        .iter()
        .zip(&sol)
        .map(|(a, b)| a * b)
        .sum::<f64>()
        .max(0.0);
    let sig = dist::chi2_sf(chi2, df as f64);
    (chi2, df, sig)
}
