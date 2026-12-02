//! ONEWAY: one-way ANOVA, group descriptives, Levene homogeneity test,
//! Welch robust F, linear contrasts (equal & unequal variances), and
//! multiple comparisons (LSD, Bonferroni, Sidak, Scheffe, Tukey HSD, Games-Howell).

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, Error, OutputItem, Result, Session, Table, Token,
    TokenKind,
};

use crate::data::{
    WMoments, case_usable, case_weight, count_cell, expand_var_list, has_word,
    include_user_missing, is_sysmiss, num_cell, num_column, numeric_label, parse_subcommands,
    signed_numbers, string_label, var_display, words,
};
use crate::dist;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PostHocMethod {
    Lsd,
    Bonferroni,
    Sidak,
    Scheffe,
    Tukey,
    GamesHowell,
}

impl PostHocMethod {
    fn label(self) -> &'static str {
        match self {
            PostHocMethod::Lsd => "LSD",
            PostHocMethod::Bonferroni => "Bonferroni",
            PostHocMethod::Sidak => "Šidák",
            PostHocMethod::Scheffe => "Scheffé",
            PostHocMethod::Tukey => "Tukey HSD",
            PostHocMethod::GamesHowell => "Games-Howell",
        }
    }
}

struct GroupInfo {
    label: String,
    moments: WMoments,
}

struct OnewayResult {
    dep: usize,
    groups: Vec<GroupInfo>,
    total: WMoments,
    ss_between: f64,
    ss_within: f64,
    ss_total: f64,
    df_between: f64,
    df_within: f64,
    df_total: f64,
    ms_between: f64,
    ms_within: f64,
    f: f64,
    sig: f64,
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

fn parse_alpha(tokens: &[Token]) -> Option<f64> {
    for (i, tok) in tokens.iter().enumerate() {
        if tok.is_word("ALPHA") {
            for t in &tokens[i + 1..] {
                match t.kind {
                    TokenKind::Number(v) if (0.0..1.0).contains(&v) => return Some(v),
                    TokenKind::Punct('(') | TokenKind::Punct('=') => continue,
                    _ => break,
                }
            }
        }
    }
    None
}

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<Table>> {
    let subs = parse_subcommands(&command.tokens);

    // Split body on `BY`: `dep_vars BY factor`.
    let body = if subs.body.is_empty() {
        subs.get("VARIABLES").unwrap_or(&[])
    } else {
        &subs.body
    };
    let by_pos = body
        .iter()
        .position(|t| t.is_word("BY"))
        .ok_or_else(|| Error::semantic("ONEWAY: expected `dep BY factor`"))?;
    let dep_tokens = &body[..by_pos];
    let fac_tokens = &body[by_pos + 1..];

    let deps = expand_var_list(ds, dep_tokens);
    let facs = expand_var_list(ds, fac_tokens);
    if deps.is_empty() {
        return Err(Error::semantic("ONEWAY: no dependent variables named"));
    }
    let factor = *facs
        .first()
        .ok_or_else(|| Error::semantic("ONEWAY: no factor variable named"))?;
    for &dep in &deps {
        if num_column(ds, dep).is_none() {
            return Err(Error::semantic(format!(
                "ONEWAY: dependent variable '{}' must be numeric",
                ds.dict.vars[dep].name
            )));
        }
    }

    let listwise = subs.get("MISSING").is_some_and(|t| has_word(t, "LISTWISE"));

    let mut want_desc = subs.has("DESCRIPTIVES");
    let mut want_homog = subs.has("HOMOGENEITY");
    let mut want_welch = subs.has("WELCH");
    for toks in subs.get_all("STATISTICS") {
        for w in words(toks) {
            match w.as_str() {
                "DESCRIPTIVES" | "DESC" => want_desc = true,
                "HOMOGENEITY" | "HOMOG" => want_homog = true,
                "WELCH" => want_welch = true,
                "ALL" => {
                    want_desc = true;
                    want_homog = true;
                    want_welch = true;
                }
                _ => {}
            }
        }
    }

    let contrasts: Vec<Vec<f64>> = subs
        .get_all("CONTRAST")
        .into_iter()
        .map(signed_numbers)
        .filter(|v| !v.is_empty())
        .collect();

    let mut posthoc_methods: Vec<PostHocMethod> = Vec::new();
    let mut alpha = 0.05;
    for toks in subs.get_all("POSTHOC") {
        if let Some(a) = parse_alpha(toks) {
            alpha = a;
        }
        for w in words(toks) {
            let m = match w.as_str() {
                "LSD" => Some(PostHocMethod::Lsd),
                "BONFERRONI" | "BONF" => Some(PostHocMethod::Bonferroni),
                "SIDAK" => Some(PostHocMethod::Sidak),
                "SCHEFFE" => Some(PostHocMethod::Scheffe),
                "TUKEY" | "TUKEYHSD" => Some(PostHocMethod::Tukey),
                "GH" | "GAMESHOWELL" => Some(PostHocMethod::GamesHowell),
                _ => None,
            };
            if let Some(method) = m
                && !posthoc_methods.contains(&method)
            {
                posthoc_methods.push(method);
            }
        }
    }
    if let Some(toks) = subs.get("CRITERIA")
        && let Some(a) = parse_alpha(toks)
    {
        alpha = a;
    }

    // Listwise mask if requested.
    let listwise_cases: Vec<usize> = if listwise {
        (0..ds.n_cases())
            .filter(|&c| {
                case_weight(ds, c) > 0.0
                    && case_usable(ds, factor, c, include_missing)
                    && deps.iter().all(|&d| case_usable(ds, d, c, include_missing))
            })
            .collect()
    } else {
        (0..ds.n_cases())
            .filter(|&c| case_weight(ds, c) > 0.0 && case_usable(ds, factor, c, include_missing))
            .collect()
    };

    // Compute per-dependent-variable ANOVA.
    let mut results: Vec<OnewayResult> = Vec::with_capacity(deps.len());
    for &dep in &deps {
        let res = compute_oneway(ds, dep, factor, &listwise_cases, include_missing);
        results.push(res);
    }

    let mut out = Vec::new();
    let factor_label = var_display(ds, factor);
    let ci_pct = ((1.0 - alpha) * 100.0).round() as u32;

    // 1. Descriptives
    if want_desc {
        let mut t = Table::new(
            "Descriptives",
            vec![
                "".into(),
                factor_label.clone(),
                "N".into(),
                "Mean".into(),
                "Std. Deviation".into(),
                "Std. Error".into(),
                format!("{ci_pct}% Confidence Interval for Mean"),
                "".into(),
                "Minimum".into(),
                "Maximum".into(),
            ],
        );
        t.push_row(vec![
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Text("Lower Bound".into()),
            Cell::Text("Upper Bound".into()),
            Cell::Empty,
            Cell::Empty,
        ]);
        for res in &results {
            let dep_lbl = var_display(ds, res.dep);
            let dec = ds.dict.vars[res.dep].print_format.decimals;
            for (i, g) in res.groups.iter().enumerate() {
                let (lo, hi) = mean_ci(&g.moments, alpha);
                t.push_row(vec![
                    if i == 0 {
                        Cell::Text(dep_lbl.clone())
                    } else {
                        Cell::Empty
                    },
                    Cell::Text(g.label.clone()),
                    count_cell(g.moments.n()),
                    num_cell(g.moments.mean(), dec),
                    num_cell(g.moments.stddev(), dec),
                    num_cell(g.moments.se_mean(), dec),
                    num_cell(lo, dec),
                    num_cell(hi, dec),
                    num_cell(g.moments.min, dec),
                    num_cell(g.moments.max, dec),
                ]);
            }
            let (lo, hi) = mean_ci(&res.total, alpha);
            t.push_row(vec![
                if res.groups.is_empty() {
                    Cell::Text(dep_lbl)
                } else {
                    Cell::Empty
                },
                Cell::Text("Total".into()),
                count_cell(res.total.n()),
                num_cell(res.total.mean(), dec),
                num_cell(res.total.stddev(), dec),
                num_cell(res.total.se_mean(), dec),
                num_cell(lo, dec),
                num_cell(hi, dec),
                num_cell(res.total.min, dec),
                num_cell(res.total.max, dec),
            ]);
        }
        out.push(t);
    }

    // 2. Test of Homogeneity of Variances (Levene based on Mean)
    if want_homog {
        let mut t = Table::new(
            "Test of Homogeneity of Variances",
            vec![
                "".into(),
                "Levene Statistic".into(),
                "df1".into(),
                "df2".into(),
                "Sig.".into(),
            ],
        );
        for res in &results {
            let dec = ds.dict.vars[res.dep].print_format.decimals;
            let (stat, df1, df2, sig) = levene_test(&res.groups);
            t.push_row(vec![
                Cell::Text(var_display(ds, res.dep)),
                num_cell(stat, dec),
                count_cell(df1),
                count_cell(df2),
                num_cell(sig, 3),
            ]);
        }
        out.push(t);
    }

    // 3. ANOVA table
    {
        let mut t = Table::new(
            "ANOVA",
            vec![
                "".into(),
                "".into(),
                "Sum of Squares".into(),
                "df".into(),
                "Mean Square".into(),
                "F".into(),
                "Sig.".into(),
            ],
        );
        for res in &results {
            let dec = ds.dict.vars[res.dep].print_format.decimals;
            t.push_row(vec![
                Cell::Text(var_display(ds, res.dep)),
                Cell::Text("Between Groups".into()),
                num_cell(res.ss_between, dec),
                count_cell(res.df_between),
                num_cell(res.ms_between, dec),
                num_cell(res.f, dec),
                num_cell(res.sig, 3),
            ]);
            t.push_row(vec![
                Cell::Empty,
                Cell::Text("Within Groups".into()),
                num_cell(res.ss_within, dec),
                count_cell(res.df_within),
                num_cell(res.ms_within, dec),
                Cell::Empty,
                Cell::Empty,
            ]);
            t.push_row(vec![
                Cell::Empty,
                Cell::Text("Total".into()),
                num_cell(res.ss_total, dec),
                count_cell(res.df_total),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
            ]);
        }
        out.push(t);
    }

    // 4. Robust Tests of Equality of Means (Welch)
    if want_welch {
        let mut t = Table::new(
            "Robust Tests of Equality of Means",
            vec![
                "".into(),
                "".into(),
                "Statistic".into(),
                "df1".into(),
                "df2".into(),
                "Sig.".into(),
            ],
        );
        for res in &results {
            let (stat, df1, df2, sig) = welch_test(&res.groups);
            t.push_row(vec![
                Cell::Text(var_display(ds, res.dep)),
                Cell::Text("Welch".into()),
                num_cell(stat, 3),
                count_cell(df1),
                num_cell(df2, 3),
                num_cell(sig, 3),
            ]);
        }
        out.push(t);
    }

    // 5. Contrasts
    if !contrasts.is_empty() && results.iter().any(|r| r.groups.len() >= 2) {
        // Use the first result with groups for Contrast Coefficients header.
        if let Some(first_res) = results.iter().find(|r| r.groups.len() >= 2) {
            let k = first_res.groups.len();
            let mut coef_cols = vec!["Contrast".into(), factor_label.clone()];
            for _ in 1..k {
                coef_cols.push(String::new());
            }
            let mut ct = Table::new("Contrast Coefficients", coef_cols);
            let mut sub_hdr = vec![Cell::Empty];
            for g in &first_res.groups {
                sub_hdr.push(Cell::Text(g.label.clone()));
            }
            ct.push_row(sub_hdr);
            for (ci, coeffs) in contrasts.iter().enumerate() {
                if coeffs.len() != k {
                    continue;
                }
                let mut row = vec![count_cell((ci + 1) as f64)];
                for &c in coeffs {
                    row.push(if (c - c.round()).abs() < 1e-12 {
                        count_cell(c)
                    } else {
                        num_cell(c, 3)
                    });
                }
                ct.push_row(row);
            }
            out.push(ct);
        }

        let mut tests_t = Table::new(
            "Contrast Tests",
            vec![
                "".into(),
                "".into(),
                "Contrast".into(),
                "Value of Contrast".into(),
                "Std. Error".into(),
                "t".into(),
                "df".into(),
                "Sig. (2-tailed)".into(),
            ],
        );
        for res in &results {
            let k = res.groups.len();
            let dep_lbl = var_display(ds, res.dep);
            let valid_contrasts: Vec<(usize, &Vec<f64>)> = contrasts
                .iter()
                .enumerate()
                .filter(|(_, c)| c.len() == k)
                .collect();
            if valid_contrasts.is_empty() {
                continue;
            }
            // Assume equal variances block.
            for (idx_in_block, &(ci, coeffs)) in valid_contrasts.iter().enumerate() {
                let val: f64 = coeffs
                    .iter()
                    .zip(&res.groups)
                    .map(|(c, g)| c * g.moments.mean())
                    .sum();
                let sum_c2_n: f64 = coeffs
                    .iter()
                    .zip(&res.groups)
                    .map(|(c, g)| c * c / g.moments.n())
                    .sum();
                let se_eq = (res.ms_within * sum_c2_n).sqrt();
                let t_eq = if se_eq > 0.0 { val / se_eq } else { f64::NAN };
                let p_eq = dist::t_two_tail(t_eq, res.df_within);
                tests_t.push_row(vec![
                    if idx_in_block == 0 {
                        Cell::Text(dep_lbl.clone())
                    } else {
                        Cell::Empty
                    },
                    if idx_in_block == 0 {
                        Cell::Text("Assume equal variances".into())
                    } else {
                        Cell::Empty
                    },
                    count_cell((ci + 1) as f64),
                    num_cell(val, 3),
                    num_cell(se_eq, 3),
                    num_cell(t_eq, 3),
                    num_cell(res.df_within, ds.dict.vars[res.dep].print_format.decimals),
                    num_cell(p_eq, 3),
                ]);
            }
            // Does not assume equal variances block.
            for (idx_in_block, &(ci, coeffs)) in valid_contrasts.iter().enumerate() {
                let val: f64 = coeffs
                    .iter()
                    .zip(&res.groups)
                    .map(|(c, g)| c * g.moments.mean())
                    .sum();
                let terms: Vec<(f64, f64)> = coeffs
                    .iter()
                    .zip(&res.groups)
                    .map(|(c, g)| (c * c * g.moments.variance() / g.moments.n(), g.moments.n()))
                    .collect();
                let var_sum: f64 = terms.iter().map(|(v, _)| *v).sum();
                let se_uneq = var_sum.sqrt();
                let denom: f64 = terms
                    .iter()
                    .filter(|(_, n)| *n > 1.0)
                    .map(|(v, n)| v * v / (n - 1.0))
                    .sum();
                let df_uneq = if denom > 0.0 {
                    var_sum * var_sum / denom
                } else {
                    f64::NAN
                };
                let t_uneq = if se_uneq > 0.0 {
                    val / se_uneq
                } else {
                    f64::NAN
                };
                let p_uneq = dist::t_two_tail(t_uneq, df_uneq);
                tests_t.push_row(vec![
                    Cell::Empty,
                    if idx_in_block == 0 {
                        Cell::Text("Does not assume equal variances".into())
                    } else {
                        Cell::Empty
                    },
                    count_cell((ci + 1) as f64),
                    num_cell(val, 3),
                    num_cell(se_uneq, 3),
                    num_cell(t_uneq, 3),
                    num_cell(df_uneq, ds.dict.vars[res.dep].print_format.decimals),
                    num_cell(p_uneq, 3),
                ]);
            }
        }
        out.push(tests_t);
    }

    // 6. Multiple Comparisons (Post-hoc)
    if !posthoc_methods.is_empty() {
        for res in &results {
            if res.groups.len() < 2 {
                continue;
            }
            let dep_lbl = var_display(ds, res.dep);
            let mut mc = Table::new(
                format!("Multiple Comparisons ({dep_lbl})"),
                vec![
                    "".into(),
                    format!("(I) {factor_label}"),
                    format!("(J) {factor_label}"),
                    "Mean Difference (I - J)".into(),
                    "Std. Error".into(),
                    "Sig.".into(),
                    format!("{ci_pct}% Confidence Interval"),
                    "".into(),
                ],
            );
            mc.push_row(vec![
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Text("Lower Bound".into()),
                Cell::Text("Upper Bound".into()),
            ]);

            let k = res.groups.len();
            let dec = ds.dict.vars[res.dep].print_format.decimals;
            let n_pairs = (k * (k - 1) / 2) as f64;
            for &method in &posthoc_methods {
                let mut first_in_method = true;
                for i in 0..k {
                    let mut first_in_i = true;
                    for j in 0..k {
                        if i == j {
                            continue;
                        }
                        let gi = &res.groups[i];
                        let gj = &res.groups[j];
                        let diff = gi.moments.mean() - gj.moments.mean();
                        let (se, sig, half_w) = posthoc_pair(
                            method,
                            gi,
                            gj,
                            res.ms_within,
                            res.df_within,
                            k,
                            n_pairs,
                            alpha,
                        );
                        mc.push_row(vec![
                            if first_in_method {
                                first_in_method = false;
                                Cell::Text(method.label().into())
                            } else {
                                Cell::Empty
                            },
                            if first_in_i {
                                first_in_i = false;
                                Cell::Text(gi.label.clone())
                            } else {
                                Cell::Empty
                            },
                            Cell::Text(gj.label.clone()),
                            num_cell(diff, dec),
                            num_cell(se, dec),
                            num_cell(sig, 3),
                            num_cell(diff - half_w, dec),
                            num_cell(diff + half_w, dec),
                        ]);
                    }
                }
            }
            out.push(mc);
        }
    }

    Ok(out)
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

fn compute_oneway(
    ds: &Dataset,
    dep: usize,
    factor: usize,
    candidates: &[usize],
    include_missing: bool,
) -> OnewayResult {
    let dep_col = num_column(ds, dep).unwrap_or(&[]);
    let mut keys: Vec<CatKey> = Vec::new();
    let mut valid_cases = Vec::new();
    for &c in candidates {
        if case_usable(ds, dep, c, include_missing)
            && let Some(k) = case_key(ds, factor, c, include_missing)
        {
            if !keys.contains(&k) {
                keys.push(k);
            }
            valid_cases.push(c);
        }
    }
    keys.sort_by(|a, b| a.cmp_key(b));

    let mut total = WMoments::new();
    let mut groups: Vec<GroupInfo> = Vec::with_capacity(keys.len());
    for key in &keys {
        let mut gm = WMoments::new();
        for &c in &valid_cases {
            if case_key(ds, factor, c, include_missing).as_ref() == Some(key) {
                let w = case_weight(ds, c);
                let y = dep_col[c];
                gm.add(y, w);
                total.add(y, w);
            }
        }
        if gm.n() > 0.0 {
            let label = match key {
                CatKey::Num(x) => numeric_label(ds, factor, *x),
                CatKey::Str(s) => string_label(ds, factor, s),
            };
            groups.push(GroupInfo { label, moments: gm });
        }
    }

    let k = groups.len();
    let n = total.n();
    let y_bar = total.mean();
    let ss_between: f64 = groups
        .iter()
        .map(|g| g.moments.n() * (g.moments.mean() - y_bar).powi(2))
        .sum();
    let ss_within: f64 = groups
        .iter()
        .map(|g| {
            let gm = g.moments.mean();
            g.moments
                .values()
                .iter()
                .map(|&(y, w)| w * (y - gm).powi(2))
                .sum::<f64>()
        })
        .sum();
    let ss_total = ss_between + ss_within;

    let df_between = if k > 0 { (k - 1) as f64 } else { 0.0 };
    let df_within = (n - k as f64).max(0.0);
    let df_total = (n - 1.0).max(0.0);
    let ms_between = if df_between > 0.0 {
        ss_between / df_between
    } else {
        f64::NAN
    };
    let ms_within = if df_within > 0.0 {
        ss_within / df_within
    } else {
        f64::NAN
    };
    let f = if ms_between.is_finite() && ms_within > 0.0 {
        ms_between / ms_within
    } else {
        f64::NAN
    };
    let sig = if f.is_finite() {
        dist::f_sf(f, df_between, df_within)
    } else {
        f64::NAN
    };

    OnewayResult {
        dep,
        groups,
        total,
        ss_between,
        ss_within,
        ss_total,
        df_between,
        df_within,
        df_total,
        ms_between,
        ms_within,
        f,
        sig,
    }
}

fn mean_ci(m: &WMoments, alpha: f64) -> (f64, f64) {
    let df = m.n() - 1.0;
    if df <= 0.0 {
        return (f64::NAN, f64::NAN);
    }
    let crit = dist::t_quantile_two_tail(alpha, df);
    let hw = crit * m.se_mean();
    (m.mean() - hw, m.mean() + hw)
}

fn levene_test(groups: &[GroupInfo]) -> (f64, f64, f64, f64) {
    let k = groups.len();
    if k < 2 {
        return (f64::NAN, f64::NAN, f64::NAN, f64::NAN);
    }
    let mut grand_z = WMoments::new();
    let mut group_zs: Vec<WMoments> = Vec::with_capacity(k);
    for g in groups {
        let gm = g.moments.mean();
        let mut zm = WMoments::new();
        for &(y, w) in g.moments.values() {
            let z = (y - gm).abs();
            zm.add(z, w);
            grand_z.add(z, w);
        }
        group_zs.push(zm);
    }
    let n = grand_z.n();
    let df1 = (k - 1) as f64;
    let df2 = n - k as f64;
    if df2 <= 0.0 {
        return (f64::NAN, df1, df2, f64::NAN);
    }
    let z_bar = grand_z.mean();
    let ss_b: f64 = group_zs
        .iter()
        .map(|zm| zm.n() * (zm.mean() - z_bar).powi(2))
        .sum();
    let ss_w: f64 = group_zs
        .iter()
        .map(|zm| {
            let m = zm.mean();
            zm.values()
                .iter()
                .map(|&(z, w)| w * (z - m).powi(2))
                .sum::<f64>()
        })
        .sum();
    let f = if ss_w > 0.0 {
        (ss_b / df1) / (ss_w / df2)
    } else if ss_b == 0.0 {
        0.0
    } else {
        f64::NAN
    };
    let sig = if f.is_finite() {
        dist::f_sf(f, df1, df2)
    } else {
        f64::NAN
    };
    (f, df1, df2, sig)
}

fn welch_test(groups: &[GroupInfo]) -> (f64, f64, f64, f64) {
    let k = groups.len();
    if k < 2 {
        return (f64::NAN, f64::NAN, f64::NAN, f64::NAN);
    }
    let mut ws = Vec::with_capacity(k);
    for g in groups {
        let v = g.moments.variance();
        if !v.is_finite() || v <= 0.0 || g.moments.n() <= 1.0 {
            return (f64::NAN, (k - 1) as f64, f64::NAN, f64::NAN);
        }
        ws.push(g.moments.n() / v);
    }
    let w_sum: f64 = ws.iter().sum();
    let y_w: f64 = ws
        .iter()
        .zip(groups)
        .map(|(w, g)| w * g.moments.mean())
        .sum::<f64>()
        / w_sum;
    let kf = k as f64;
    let lambda: f64 = (3.0 / (kf * kf - 1.0))
        * ws.iter()
            .zip(groups)
            .map(|(w, g)| (1.0 - w / w_sum).powi(2) / (g.moments.n() - 1.0))
            .sum::<f64>();
    let num: f64 = ws
        .iter()
        .zip(groups)
        .map(|(w, g)| w * (g.moments.mean() - y_w).powi(2))
        .sum::<f64>()
        / (kf - 1.0);
    let den = 1.0 + (2.0 * (kf - 2.0) / 3.0) * lambda;
    let f = if den > 0.0 { num / den } else { f64::NAN };
    let df1 = kf - 1.0;
    let df2 = if lambda > 0.0 {
        1.0 / lambda
    } else {
        f64::INFINITY
    };
    let sig = if f.is_finite() && df2.is_finite() {
        dist::f_sf(f, df1, df2)
    } else {
        f64::NAN
    };
    (f, df1, df2, sig)
}

#[allow(clippy::too_many_arguments)]
fn posthoc_pair(
    method: PostHocMethod,
    gi: &GroupInfo,
    gj: &GroupInfo,
    ms_w: f64,
    df_w: f64,
    k: usize,
    n_pairs: f64,
    alpha: f64,
) -> (f64, f64, f64) {
    let diff = (gi.moments.mean() - gj.moments.mean()).abs();
    let ni = gi.moments.n();
    let nj = gj.moments.n();

    match method {
        PostHocMethod::GamesHowell => {
            let vi = gi.moments.variance() / ni;
            let vj = gj.moments.variance() / nj;
            let se = (vi + vj).sqrt();
            if !se.is_finite() || se <= 0.0 || ni <= 1.0 || nj <= 1.0 {
                return (se, f64::NAN, f64::NAN);
            }
            let df_ij = (vi + vj).powi(2) / (vi * vi / (ni - 1.0) + vj * vj / (nj - 1.0));
            let q = std::f64::consts::SQRT_2 * diff / se;
            let sig = dist::studentized_range_sf(q, k, df_ij);
            let q_crit = dist::studentized_range_quantile(alpha, k, df_ij);
            let hw = (q_crit / std::f64::consts::SQRT_2) * se;
            (se, sig, hw)
        }
        _ => {
            let se = (ms_w * (1.0 / ni + 1.0 / nj)).sqrt();
            if !se.is_finite() || se <= 0.0 || df_w <= 0.0 {
                return (se, f64::NAN, f64::NAN);
            }
            let t = diff / se;
            match method {
                PostHocMethod::Lsd => {
                    let sig = dist::t_two_tail(t, df_w);
                    let crit = dist::t_quantile_two_tail(alpha, df_w);
                    (se, sig, crit * se)
                }
                PostHocMethod::Bonferroni => {
                    let raw = dist::t_two_tail(t, df_w);
                    let sig = (raw * n_pairs).min(1.0);
                    let crit = dist::t_quantile_two_tail(alpha / n_pairs, df_w);
                    (se, sig, crit * se)
                }
                PostHocMethod::Sidak => {
                    let raw = dist::t_two_tail(t, df_w);
                    let sig = (1.0 - (1.0 - raw).powf(n_pairs)).clamp(0.0, 1.0);
                    let alpha_s = 1.0 - (1.0 - alpha).powf(1.0 / n_pairs);
                    let crit = dist::t_quantile_two_tail(alpha_s, df_w);
                    (se, sig, crit * se)
                }
                PostHocMethod::Scheffe => {
                    let df1 = (k - 1) as f64;
                    let f_val = (diff * diff) / (df1 * se * se);
                    let sig = dist::f_sf(f_val, df1, df_w);
                    let f_crit = dist::f_quantile(alpha, df1, df_w);
                    let hw = (df1 * f_crit).sqrt() * se;
                    (se, sig, hw)
                }
                PostHocMethod::Tukey => {
                    let q = std::f64::consts::SQRT_2 * diff / se;
                    let sig = dist::studentized_range_sf(q, k, df_w);
                    let q_crit = dist::studentized_range_quantile(alpha, k, df_w);
                    let hw = (q_crit / std::f64::consts::SQRT_2) * se;
                    (se, sig, hw)
                }
                PostHocMethod::GamesHowell => unreachable!(),
            }
        }
    }
}
