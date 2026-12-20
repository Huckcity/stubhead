//! 3-way layered `CROSSTABS` (`row BY col BY layer [/STATISTICS=...]`).
//!
//! Computes layered contingency tables, Chi-Square Tests (Pearson, Likelihood Ratio,
//! Linear-by-Linear Association), Symmetric Measures (Phi, Cramer's V, Contingency
//! Coefficient, Kendall's tau-b, Kendall's tau-c, Gamma, Spearman Correlation,
//! Pearson's R), and Directional Measures (Lambda, Goodman & Kruskal tau,
//! Uncertainty Coefficient, Somers' d, Eta) per SPSS/PSPP Algorithms.

use std::collections::BTreeMap;

use stubhead_core::{Cell, Command, Dataset, OutputItem, Result, Table, TokenKind, Value};

use crate::Runtime;
use crate::factor_matrix::{chi2_sf, fmt_f};
use crate::format::format_num;
use stubhead_stats::dist::norm_sf;
use stubhead_stats::xtab_measures::{calc_directional, calc_ordinal, calc_r};

/// One weighted cell: (layer, row, column, weight).
type ZrcWeight = (f64, f64, f64, f64);
/// A layer value and its weighted (row, column, weight) cells.
type Layer = (f64, Vec<(f64, f64, f64)>);

#[derive(Default)]
struct XtabStats {
    chisq: bool,
    phi: bool,
    cc: bool,
    btau: bool,
    ctau: bool,
    gamma: bool,
    corr: bool,
    lambda: bool,
    uc: bool,
    d: bool,
    eta: bool,
}

impl XtabStats {
    fn all() -> Self {
        Self {
            chisq: true,
            phi: true,
            cc: true,
            btau: true,
            ctau: true,
            gamma: true,
            corr: true,
            lambda: true,
            uc: true,
            d: true,
            eta: true,
        }
    }
    fn any_sym(&self) -> bool {
        self.phi || self.cc || self.btau || self.ctau || self.gamma || self.corr
    }
    fn any_dir(&self) -> bool {
        self.lambda || self.uc || self.d || self.eta
    }
}

/// Returns `Ok(true)` if the command is a 3-way `CROSSTABS` (`r BY c BY layer`) and was executed.
pub fn try_run_3way(rt: &mut Runtime, cmd: &Command) -> Result<bool> {
    let ds = rt.data().clone();
    let ds = &ds;
    let toks = &cmd.tokens;

    // Parse `[TABLES [=]] r BY c BY z` before the first `/` (or after `/TABLES`).
    let mut r_idx = None;
    let mut c_idx = None;
    let mut z_idx = None;
    let mut stats = XtabStats::default();

    let mut i = 0usize;
    while i < toks.len() {
        if matches!(toks[i].kind, TokenKind::Punct('/')) {
            i += 1;
            if let Some(sub) = toks.get(i).and_then(|t| t.word()) {
                let up = sub.to_ascii_uppercase();
                i += 1;
                if toks
                    .get(i)
                    .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
                {
                    i += 1;
                }
                match up.as_str() {
                    "TABLES" => {
                        if let Some((r, c, z, next_i)) = parse_3way_spec(ds, toks, i) {
                            r_idx = Some(r);
                            c_idx = Some(c);
                            z_idx = Some(z);
                            i = next_i;
                            continue;
                        }
                    }
                    "STATISTICS" | "STAT" => {
                        while i < toks.len() && !matches!(toks[i].kind, TokenKind::Punct('/')) {
                            if let Some(w) = toks[i].word() {
                                match w.to_ascii_uppercase().as_str() {
                                    "ALL" => stats = XtabStats::all(),
                                    "CHISQ" => stats.chisq = true,
                                    "PHI" => stats.phi = true,
                                    "CC" => stats.cc = true,
                                    "BTAU" => stats.btau = true,
                                    "CTAU" => stats.ctau = true,
                                    "GAMMA" => stats.gamma = true,
                                    "CORR" => stats.corr = true,
                                    "LAMBDA" => stats.lambda = true,
                                    "UC" => stats.uc = true,
                                    "D" => stats.d = true,
                                    "ETA" => stats.eta = true,
                                    _ => {}
                                }
                            }
                            i += 1;
                        }
                        continue;
                    }
                    _ => {
                        while i < toks.len() && !matches!(toks[i].kind, TokenKind::Punct('/')) {
                            i += 1;
                        }
                        continue;
                    }
                }
            }
            continue;
        }
        if r_idx.is_none() {
            let mut j = i;
            if toks
                .get(j)
                .is_some_and(|t| t.word().is_some_and(|w| w.eq_ignore_ascii_case("TABLES")))
            {
                j += 1;
                if toks
                    .get(j)
                    .is_some_and(|t| matches!(t.kind, TokenKind::Punct('=')))
                {
                    j += 1;
                }
            }
            if let Some((r, c, z, next_i)) = parse_3way_spec(ds, toks, j) {
                r_idx = Some(r);
                c_idx = Some(c);
                z_idx = Some(z);
                i = next_i;
                continue;
            }
        }
        i += 1;
    }

    let (Some(ri), Some(ci), Some(zi)) = (r_idx, c_idx, z_idx) else {
        return Ok(false);
    };

    let rvar = &ds.dict.vars[ri];
    let cvar = &ds.dict.vars[ci];
    let zvar = &ds.dict.vars[zi];
    let dec = rt.default_format.decimals as usize;

    // Accumulate weighted (z, r, c) cells, then apply `/COUNT`.
    let count = stubhead_stats::CountRule::from_tokens(toks);
    let mut missing = 0.0f64;
    let weight_idx = ds.dict.weight;
    let mut all_cols_set: BTreeMap<u64, f64> = BTreeMap::new();
    let mut cells_map: BTreeMap<(u64, u64, u64), ZrcWeight> = BTreeMap::new();

    for case in 0..ds.n_cases() {
        let w = match weight_idx {
            Some(wi) => match ds.value(wi, case) {
                Some(Value::Num(wv))
                    if wv.is_finite()
                        && wv > 0.0
                        && !ds.dict.vars[wi].missing.is_missing_num(wv) =>
                {
                    count.case_weight(wv)
                }
                _ => continue,
            },
            None => 1.0,
        };
        if w <= 0.0 {
            continue;
        }
        let rv = match ds.value(ri, case) {
            Some(Value::Num(v)) if v.is_finite() && !rvar.missing.is_missing_num(v) => Some(v),
            _ => None,
        };
        let cv = match ds.value(ci, case) {
            Some(Value::Num(v)) if v.is_finite() && !cvar.missing.is_missing_num(v) => Some(v),
            _ => None,
        };
        let zv = match ds.value(zi, case) {
            Some(Value::Num(v)) if v.is_finite() && !zvar.missing.is_missing_num(v) => Some(v),
            _ => None,
        };
        if let (Some(r), Some(c), Some(z)) = (rv, cv, zv) {
            cells_map
                .entry((f64_key(z), f64_key(r), f64_key(c)))
                .or_insert((z, r, c, 0.0))
                .3 += w;
        } else {
            missing += w;
        }
    }
    let mut layers_map: BTreeMap<u64, Layer> = BTreeMap::new();
    for (_, (z, r, c, w)) in cells_map {
        let w = count.cell(w);
        if w <= 0.0 {
            continue;
        }
        all_cols_set.insert(f64_key(c), c);
        layers_map
            .entry(f64_key(z))
            .or_insert_with(|| (z, Vec::new()))
            .1
            .push((r, c, w));
    }
    let valid: f64 = layers_map
        .values()
        .flat_map(|(_, cells)| cells.iter().map(|&(_, _, w)| w))
        .sum();
    // Counts print with the weight variable's decimals (as PSPP), whole otherwise.
    let count_dec = weight_idx
        .map(|wi| ds.dict.vars[wi].print_format.decimals as usize)
        .unwrap_or(0);
    let fmt_count = |v: f64| -> String {
        if count_dec == 0 {
            format!("{}", v.round() as i64)
        } else {
            fmt_f(v, count_dec)
        }
    };

    let title = format!("{} × {} × {}", rvar.name, cvar.name, zvar.name);

    // 1. Summary table
    let mut summary = Table::new(
        "Summary",
        vec![
            String::new(),
            "Cases".to_string(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ],
    );
    summary.rows.push(vec![
        Cell::Text(String::new()),
        Cell::Text("Valid".to_string()),
        Cell::Text(String::new()),
        Cell::Text("Missing".to_string()),
        Cell::Text(String::new()),
        Cell::Text("Total".to_string()),
        Cell::Text(String::new()),
    ]);
    summary.rows.push(vec![
        Cell::Text(String::new()),
        Cell::Text("N".to_string()),
        Cell::Text("Percent".to_string()),
        Cell::Text("N".to_string()),
        Cell::Text("Percent".to_string()),
        Cell::Text("N".to_string()),
        Cell::Text("Percent".to_string()),
    ]);
    let total = valid + missing;
    let vpct = if total > 0.0 {
        100.0 * valid / total
    } else {
        0.0
    };
    let mpct = if total > 0.0 {
        100.0 * missing / total
    } else {
        0.0
    };
    summary.rows.push(vec![
        Cell::Text(title.clone()),
        Cell::Text(fmt_count(valid)),
        Cell::Text(format!("{}%", fmt_f(vpct, 1))),
        Cell::Text(fmt_count(missing)),
        Cell::Text(format!("{}%", fmt_f(mpct, 1))),
        Cell::Text(fmt_count(total)),
        Cell::Text("100.0%".to_string()),
    ]);
    rt.session.emit(OutputItem::Table(summary));

    let mut all_cols: Vec<f64> = all_cols_set.into_values().collect();
    all_cols.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut layers: Vec<Layer> = layers_map.into_values().collect();
    layers.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    // 2. Layered Crosstabulation table
    let nc_all = all_cols.len();
    let mut xt_cols = vec![
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        cvar.name.clone(),
    ];
    for _ in 1..nc_all {
        xt_cols.push(String::new());
    }
    xt_cols.push("Total".to_string());
    let mut xt_table = Table::new(title, xt_cols);
    let mut sub_hdr = vec![
        Cell::Text(String::new()),
        Cell::Text(String::new()),
        Cell::Text(String::new()),
        Cell::Text(String::new()),
        Cell::Text(String::new()),
    ];
    for &cv in &all_cols {
        sub_hdr.push(Cell::Text(
            format_num(cvar.print_format, cv).trim().to_string(),
        ));
    }
    sub_hdr.push(Cell::Text(String::new()));
    xt_table.rows.push(sub_hdr);

    // Prepare per-layer 2-way grids for statistics.
    struct LayerGrid {
        z_str: String,
        r_vals: Vec<f64>,
        c_vals: Vec<f64>,
        mat: Vec<Vec<f64>>,
        row_tot: Vec<f64>,
        col_tot: Vec<f64>,
        total: f64,
    }
    let mut layer_grids: Vec<LayerGrid> = Vec::new();

    for (li, (zv, pairs)) in layers.iter().enumerate() {
        let z_str = format_num(zvar.print_format, *zv).trim().to_string();
        let mut r_set: BTreeMap<u64, f64> = BTreeMap::new();
        let mut c_set: BTreeMap<u64, f64> = BTreeMap::new();
        for &(r, c, _) in pairs {
            r_set.insert(f64_key(r), r);
            c_set.insert(f64_key(c), c);
        }
        let mut r_vals: Vec<f64> = r_set.into_values().collect();
        r_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mut c_vals: Vec<f64> = c_set.into_values().collect();
        c_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

        // Build full-column display grid (using `all_cols`)
        let nr = r_vals.len();
        let mut disp_grid = vec![vec![0.0f64; nc_all]; nr];
        for &(r, c, w) in pairs {
            let ri_p = r_vals.iter().position(|&v| v == r).unwrap();
            let ci_p = all_cols.iter().position(|&v| v == c).unwrap();
            disp_grid[ri_p][ci_p] += w;
        }
        for (ri_p, &rv) in r_vals.iter().enumerate() {
            let mut row = vec![
                Cell::Text(if li == 0 && ri_p == 0 {
                    zvar.name.clone()
                } else {
                    String::new()
                }),
                Cell::Text(if ri_p == 0 {
                    z_str.clone()
                } else {
                    String::new()
                }),
                Cell::Text(if ri_p == 0 {
                    rvar.name.clone()
                } else {
                    String::new()
                }),
                Cell::Text(format_num(rvar.print_format, rv).trim().to_string()),
                Cell::Text("Count".to_string()),
            ];
            let rsum: f64 = disp_grid[ri_p].iter().sum();
            for &cnt in &disp_grid[ri_p] {
                row.push(Cell::Text(fmt_count(cnt)));
            }
            row.push(Cell::Text(fmt_count(rsum)));
            xt_table.rows.push(row);
        }
        let mut tot_row = vec![
            Cell::Text(String::new()),
            Cell::Text(String::new()),
            Cell::Text("Total".to_string()),
            Cell::Text(String::new()),
            Cell::Text("Count".to_string()),
        ];
        for ci_p in 0..nc_all {
            let csum: f64 = (0..nr).map(|r| disp_grid[r][ci_p]).sum();
            tot_row.push(Cell::Text(fmt_count(csum)));
        }
        let layer_total: f64 = pairs.iter().map(|&(_, _, w)| w).sum();
        tot_row.push(Cell::Text(fmt_count(layer_total)));
        xt_table.rows.push(tot_row);

        // Compact populated grid for statistics
        let nc = c_vals.len();
        let mut mat = vec![vec![0.0; nc]; nr];
        let mut row_tot = vec![0.0; nr];
        let mut col_tot = vec![0.0; nc];
        for &(r, c, w) in pairs {
            let ri_p = r_vals.iter().position(|&v| v == r).unwrap();
            let ci_p = c_vals.iter().position(|&v| v == c).unwrap();
            mat[ri_p][ci_p] += w;
            row_tot[ri_p] += w;
            col_tot[ci_p] += w;
        }
        layer_grids.push(LayerGrid {
            z_str,
            r_vals,
            c_vals,
            mat,
            row_tot,
            col_tot,
            total: layer_total,
        });
    }
    rt.session.emit(OutputItem::Table(xt_table));

    // 3. Chi-Square Tests
    if stats.chisq {
        let mut t = Table::new(
            "Chi-Square Tests",
            vec![
                String::new(),
                String::new(),
                String::new(),
                "Value".to_string(),
                "df".to_string(),
                "Asymptotic Sig. (2-tailed)".to_string(),
            ],
        );
        for (li, g) in layer_grids.iter().enumerate() {
            let nr = g.r_vals.len();
            let nc = g.c_vals.len();
            if nr < 2 || nc < 2 || g.total <= 0.0 {
                continue;
            }
            let df = (nr - 1) * (nc - 1);
            let mut xp = 0.0;
            let mut lr = 0.0;
            for r in 0..nr {
                for c in 0..nc {
                    let e = g.row_tot[r] * g.col_tot[c] / g.total;
                    let f = g.mat[r][c];
                    xp += (f - e) * (f - e) / e;
                    if f > 0.0 {
                        lr += 2.0 * f * (f / e).ln();
                    }
                }
            }
            let (r_pearson, _, _, _) = calc_r(
                &g.mat, &g.row_tot, &g.col_tot, g.total, &g.r_vals, &g.c_vals,
            );
            let lbl = (g.total - 1.0) * r_pearson * r_pearson;
            t.rows.push(vec![
                Cell::Text(if li == 0 {
                    zvar.name.clone()
                } else {
                    String::new()
                }),
                Cell::Text(g.z_str.clone()),
                Cell::Text("Pearson Chi-Square".to_string()),
                Cell::Text(fmt_f(xp, dec)),
                Cell::Text(df.to_string()),
                Cell::Text(fmt_f(chi2_sf(xp, df as f64), 3)),
            ]);
            t.rows.push(vec![
                Cell::Text(String::new()),
                Cell::Text(String::new()),
                Cell::Text("Likelihood Ratio".to_string()),
                Cell::Text(fmt_f(lr, dec)),
                Cell::Text(df.to_string()),
                Cell::Text(fmt_f(chi2_sf(lr, df as f64), 3)),
            ]);
            t.rows.push(vec![
                Cell::Text(String::new()),
                Cell::Text(String::new()),
                Cell::Text("Linear-by-Linear Association".to_string()),
                Cell::Text(fmt_f(lbl, dec)),
                Cell::Text("1".to_string()),
                Cell::Text(fmt_f(chi2_sf(lbl, 1.0), 3)),
            ]);
            t.rows.push(vec![
                Cell::Text(String::new()),
                Cell::Text(String::new()),
                Cell::Text("N of Valid Cases".to_string()),
                Cell::Text(fmt_count(g.total)),
                Cell::Text(String::new()),
                Cell::Text(String::new()),
            ]);
        }
        rt.session.emit(OutputItem::Table(t));
    }

    // 4. Symmetric Measures
    if stats.any_sym() {
        let mut t = Table::new(
            "Symmetric Measures",
            vec![
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                "Value".to_string(),
                "Asymp. Std. Error".to_string(),
                "Approx. T".to_string(),
                "Approx. Sig.".to_string(),
            ],
        );
        for (li, g) in layer_grids.iter().enumerate() {
            let nr = g.r_vals.len();
            let nc = g.c_vals.len();
            let q = nr.min(nc);
            if q <= 1 || g.total <= 0.0 {
                continue;
            }
            let mut xp = 0.0;
            for r in 0..nr {
                for c in 0..nc {
                    let e = g.row_tot[r] * g.col_tot[c] / g.total;
                    let f = g.mat[r][c];
                    xp += (f - e) * (f - e) / e;
                }
            }
            let ord = calc_ordinal(&g.mat, &g.row_tot, &g.col_tot, g.total);
            // Midranks for Spearman
            let mut r_ranks = vec![0.0; nr];
            let mut s = 0.0;
            for i in 0..nr {
                r_ranks[i] = s + (g.row_tot[i] + 1.0) / 2.0;
                s += g.row_tot[i];
            }
            let mut c_ranks = vec![0.0; nc];
            s = 0.0;
            for j in 0..nc {
                c_ranks[j] = s + (g.col_tot[j] + 1.0) / 2.0;
                s += g.col_tot[j];
            }
            let spearman = calc_r(&g.mat, &g.row_tot, &g.col_tot, g.total, &r_ranks, &c_ranks);
            let pearson = calc_r(
                &g.mat, &g.row_tot, &g.col_tot, g.total, &g.r_vals, &g.c_vals,
            );

            let fmt_opt_f = |v: Option<f64>, d: usize| -> String {
                v.filter(|x| x.is_finite())
                    .map(|x| fmt_f(x, d))
                    .unwrap_or_default()
            };

            let mut first_in_layer = true;
            let mut push_sym = |cat: &str,
                                name: &str,
                                v: Option<f64>,
                                ase: Option<f64>,
                                tv: Option<f64>,
                                sig: Option<f64>| {
                t.rows.push(vec![
                    Cell::Text(if li == 0 && first_in_layer {
                        zvar.name.clone()
                    } else {
                        String::new()
                    }),
                    Cell::Text(if first_in_layer {
                        g.z_str.clone()
                    } else {
                        String::new()
                    }),
                    Cell::Text(cat.to_string()),
                    Cell::Text(name.to_string()),
                    Cell::Text(fmt_opt_f(v, dec)),
                    Cell::Text(fmt_opt_f(ase, dec)),
                    Cell::Text(fmt_opt_f(tv, dec)),
                    Cell::Text(fmt_opt_f(sig, 3)),
                ]);
                first_in_layer = false;
            };

            let mut nom_hdr = "Nominal by Nominal";
            if stats.phi {
                push_sym(
                    nom_hdr,
                    "Phi",
                    Some((xp / g.total).sqrt()),
                    None,
                    None,
                    None,
                );
                nom_hdr = "";
                push_sym(
                    nom_hdr,
                    "Cramer's V",
                    Some((xp / (g.total * (q - 1) as f64)).sqrt()),
                    None,
                    None,
                    None,
                );
            }
            if stats.cc {
                push_sym(
                    nom_hdr,
                    "Contingency Coefficient",
                    Some((xp / (xp + g.total)).sqrt()),
                    None,
                    None,
                    None,
                );
            }
            let mut ord_hdr = "Ordinal by Ordinal";
            if stats.btau {
                push_sym(
                    ord_hdr,
                    "Kendall's tau-b",
                    Some(ord.btau_v),
                    Some(ord.btau_ase),
                    Some(ord.btau_t),
                    None,
                );
                ord_hdr = "";
            }
            if stats.ctau {
                push_sym(
                    ord_hdr,
                    "Kendall's tau-c",
                    Some(ord.ctau_v),
                    Some(ord.ctau_ase),
                    Some(ord.ctau_t),
                    None,
                );
                ord_hdr = "";
            }
            if stats.gamma {
                push_sym(
                    ord_hdr,
                    "Gamma",
                    Some(ord.gamma_v),
                    Some(ord.gamma_ase),
                    Some(ord.gamma_t),
                    None,
                );
                ord_hdr = "";
            }
            if stats.corr {
                push_sym(
                    ord_hdr,
                    "Spearman Correlation",
                    Some(spearman.0),
                    Some(spearman.1),
                    Some(spearman.2),
                    Some(spearman.3),
                );
                push_sym(
                    "Interval by Interval",
                    "Pearson's R",
                    Some(pearson.0),
                    Some(pearson.1),
                    Some(pearson.2),
                    Some(pearson.3),
                );
            }
            t.rows.push(vec![
                Cell::Text(String::new()),
                Cell::Text(String::new()),
                Cell::Text("N of Valid Cases".to_string()),
                Cell::Text(String::new()),
                Cell::Text(fmt_count(g.total)),
                Cell::Text(String::new()),
                Cell::Text(String::new()),
                Cell::Text(String::new()),
            ]);
        }
        rt.session.emit(OutputItem::Table(t));
    }

    // 5. Directional Measures
    if stats.any_dir() {
        let mut t = Table::new(
            "Directional Measures",
            vec![
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                "Value".to_string(),
                "Asymp. Std. Error".to_string(),
                "Approx. T".to_string(),
                "Approx. Sig.".to_string(),
            ],
        );
        let r_dep = format!("{} Dependent", rvar.name);
        let c_dep = format!("{} Dependent", cvar.name);
        let fmt_opt_f = |v: Option<f64>, d: usize| -> String {
            v.filter(|x| x.is_finite())
                .map(|x| fmt_f(x, d))
                .unwrap_or_default()
        };

        for (li, g) in layer_grids.iter().enumerate() {
            let nr = g.r_vals.len();
            let nc = g.c_vals.len();
            if nr < 2 || nc < 2 || g.total <= 0.0 {
                continue;
            }
            let dir = calc_directional(
                &g.mat, &g.row_tot, &g.col_tot, g.total, &g.r_vals, &g.c_vals,
            );
            let ord = calc_ordinal(&g.mat, &g.row_tot, &g.col_tot, g.total);

            let mut first_in_layer = true;
            let mut push_dir = |cat: &str,
                                stat_name: &str,
                                sub_name: &str,
                                v: Option<f64>,
                                ase: Option<f64>,
                                tv: Option<f64>,
                                sig: Option<f64>| {
                t.rows.push(vec![
                    Cell::Text(if li == 0 && first_in_layer {
                        zvar.name.clone()
                    } else {
                        String::new()
                    }),
                    Cell::Text(if first_in_layer {
                        g.z_str.clone()
                    } else {
                        String::new()
                    }),
                    Cell::Text(cat.to_string()),
                    Cell::Text(stat_name.to_string()),
                    Cell::Text(sub_name.to_string()),
                    Cell::Text(fmt_opt_f(v, dec)),
                    Cell::Text(fmt_opt_f(ase, dec)),
                    Cell::Text(fmt_opt_f(tv, dec)),
                    Cell::Text(fmt_opt_f(sig, 3)),
                ]);
                first_in_layer = false;
            };

            let mut nom_hdr = "Nominal by Nominal";
            if stats.lambda {
                push_dir(
                    nom_hdr,
                    "Lambda",
                    "Symmetric",
                    dir.lam_v[0],
                    dir.lam_ase[0],
                    dir.lam_t[0],
                    dir.lam_sig[0],
                );
                nom_hdr = "";
                push_dir(
                    nom_hdr,
                    "",
                    &r_dep,
                    dir.lam_v[1],
                    dir.lam_ase[1],
                    dir.lam_t[1],
                    dir.lam_sig[1],
                );
                push_dir(
                    nom_hdr,
                    "",
                    &c_dep,
                    dir.lam_v[2],
                    dir.lam_ase[2],
                    dir.lam_t[2],
                    dir.lam_sig[2],
                );
                push_dir(
                    nom_hdr,
                    "Goodman and Kruskal tau",
                    &r_dep,
                    dir.gk_tau_r,
                    None,
                    None,
                    None,
                );
                push_dir(nom_hdr, "", &c_dep, dir.gk_tau_c, None, None, None);
            }
            if stats.uc {
                push_dir(
                    nom_hdr,
                    "Uncertainty Coefficient",
                    "Symmetric",
                    dir.uc_v[0],
                    dir.uc_ase[0],
                    dir.uc_t[0],
                    None,
                );
                push_dir(
                    "",
                    "",
                    &r_dep,
                    dir.uc_v[1],
                    dir.uc_ase[1],
                    dir.uc_t[1],
                    None,
                );
                push_dir(
                    "",
                    "",
                    &c_dep,
                    dir.uc_v[2],
                    dir.uc_ase[2],
                    dir.uc_t[2],
                    None,
                );
            }
            if stats.d {
                push_dir(
                    "Ordinal by Ordinal",
                    "Somers' d",
                    "Symmetric",
                    Some(ord.somers_v[0]),
                    None,
                    Some(ord.somers_t[0]),
                    Some(2.0 * norm_sf(ord.somers_t[0].abs())),
                );
                push_dir(
                    "",
                    "",
                    &r_dep,
                    Some(ord.somers_v[1]),
                    Some(ord.somers_ase[1]),
                    Some(ord.somers_t[1]),
                    Some(2.0 * norm_sf(ord.somers_t[1].abs())),
                );
                push_dir(
                    "",
                    "",
                    &c_dep,
                    Some(ord.somers_v[2]),
                    Some(ord.somers_ase[2]),
                    Some(ord.somers_t[2]),
                    Some(2.0 * norm_sf(ord.somers_t[2].abs())),
                );
            }
            if stats.eta {
                push_dir(
                    "Nominal by Interval",
                    "Eta",
                    &r_dep,
                    dir.eta_r,
                    None,
                    None,
                    None,
                );
                push_dir("", "", &c_dep, dir.eta_c, None, None, None);
            }
        }
        rt.session.emit(OutputItem::Table(t));
    }

    Ok(true)
}

fn parse_3way_spec(
    ds: &Dataset,
    toks: &[stubhead_core::Token],
    start: usize,
) -> Option<(usize, usize, usize, usize)> {
    let w0 = toks.get(start)?.word()?;
    let r = ds.dict.by_name(w0)?;
    if !toks.get(start + 1)?.is_word("BY") {
        return None;
    }
    let w1 = toks.get(start + 2)?.word()?;
    let c = ds.dict.by_name(w1)?;
    if !toks.get(start + 3)?.is_word("BY") {
        return None;
    }
    let w2 = toks.get(start + 4)?.word()?;
    let z = ds.dict.by_name(w2)?;
    Some((r, c, z, start + 5))
}

fn f64_key(v: f64) -> u64 {
    if v == 0.0 {
        0.0f64.to_bits()
    } else {
        v.to_bits()
    }
}
