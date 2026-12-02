//! SPSS `QUICK CLUSTER` (K-means clustering) procedure.

use stubhead_core::{
    Cell, Command, Dataset, Error, Format, FormatKind, Measure, OutputItem, Result, Table, Value,
    VarType, Variable,
};

use crate::Runtime;
use crate::commands::{Cur, parse_var_list};

pub fn run(rt: &mut Runtime, cmd: &Command) -> Result<()> {
    rt.flush()?;
    let mut cur = Cur::new(&cmd.tokens);
    cur.match_id("CLUSTER");

    let vars = parse_var_list(rt.data(), &mut cur, false)?;
    if vars.is_empty() {
        return Err(Error::semantic(
            "QUICK CLUSTER: no variables specified".to_string(),
        ));
    }

    let mut ngroups: usize = 2;
    let mut maxiter: usize = 10;
    let mut epsilon: f64 = 0.02;
    let mut do_initial = true;
    let mut do_update = true;
    let mut print_initial = false;
    let mut print_cluster = false;
    let mut save_cluster: Option<Option<String>> = None;
    let mut save_distance: Option<Option<String>> = None;
    let mut include_missing = rt.session.settings.include_user_missing;

    while !cur.at_end() {
        cur.match_punct('/');
        let Some(sub) = cur.word() else {
            cur.next();
            continue;
        };
        cur.match_assign();
        match sub.to_ascii_uppercase().as_str() {
            "CRITERIA" => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    let Some(k) = cur.word() else {
                        cur.next();
                        continue;
                    };
                    match k.to_ascii_uppercase().as_str() {
                        "CLUSTER" | "CLUSTERS" => {
                            if cur.match_punct('(') {
                                if let Some(n) = cur.number() {
                                    if n < 1.0 {
                                        return Err(Error::semantic(
                                            "QUICK CLUSTER: number of clusters must be positive"
                                                .to_string(),
                                        ));
                                    }
                                    ngroups = n as usize;
                                }
                                while !cur.at_end() && !cur.match_punct(')') {
                                    cur.next();
                                }
                            }
                        }
                        "MXITER" => {
                            if cur.match_punct('(') {
                                if let Some(n) = cur.number() {
                                    maxiter = (n as usize).max(1);
                                }
                                while !cur.at_end() && !cur.match_punct(')') {
                                    cur.next();
                                }
                            }
                        }
                        "CONVERGE" => {
                            if cur.match_punct('(') {
                                if let Some(n) = cur.number() {
                                    epsilon = n;
                                }
                                while !cur.at_end() && !cur.match_punct(')') {
                                    cur.next();
                                }
                            }
                        }
                        "NOINITIAL" => do_initial = false,
                        "NOUPDATE" => do_update = false,
                        _ => {}
                    }
                }
            }
            "PRINT" => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    let Some(k) = cur.word() else {
                        cur.next();
                        continue;
                    };
                    match k.to_ascii_uppercase().as_str() {
                        "INITIAL" => print_initial = true,
                        "CLUSTER" => print_cluster = true,
                        _ => {}
                    }
                }
            }
            "SAVE" => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    let Some(k) = cur.word() else {
                        cur.next();
                        continue;
                    };
                    match k.to_ascii_uppercase().as_str() {
                        "CLUSTER" => {
                            let mut explicit = None;
                            if cur.match_punct('(') {
                                if let Some(w) = cur.word() {
                                    explicit = Some(w.to_string());
                                }
                                while !cur.at_end() && !cur.match_punct(')') {
                                    cur.next();
                                }
                            }
                            save_cluster = Some(explicit);
                        }
                        "DISTANCE" => {
                            let mut explicit = None;
                            if cur.match_punct('(') {
                                if let Some(w) = cur.word() {
                                    explicit = Some(w.to_string());
                                }
                                while !cur.at_end() && !cur.match_punct(')') {
                                    cur.next();
                                }
                            }
                            save_distance = Some(explicit);
                        }
                        _ => {}
                    }
                }
            }
            "MISSING" => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    if let Some(w) = cur.word() {
                        if w.eq_ignore_ascii_case("INCLUDE") {
                            include_missing = true;
                        }
                    } else {
                        cur.next();
                    }
                }
            }
            other => {
                return Err(Error::semantic(format!(
                    "QUICK CLUSTER: unsupported subcommand {other}"
                )));
            }
        }
    }

    let data = rt.data().clone();
    let n_cases = data.n_cases();
    let n_vars = vars.len();
    let dec = rt.default_format.decimals;

    // Collect valid cases (listwise across clustering variables).
    let mut valid_cases: Vec<(usize, Vec<f64>, f64)> = Vec::new();
    for c in 0..n_cases {
        let w = match data.dict.weight {
            Some(wi) => match data.value(wi, c) {
                Some(Value::Num(wv)) if wv > 0.0 && wv.is_finite() => wv,
                _ => continue,
            },
            None => 1.0,
        };
        let mut row = Vec::with_capacity(n_vars);
        let mut missing = false;
        for &idx in &vars {
            match data.value(idx, c) {
                Some(Value::Num(x))
                    if !x.is_nan()
                        && (include_missing || !data.dict.vars[idx].missing.is_missing_num(x)) =>
                {
                    row.push(x);
                }
                _ => {
                    missing = true;
                    break;
                }
            }
        }
        if !missing {
            valid_cases.push((c, row, w));
        }
    }

    if valid_cases.len() < ngroups {
        return Err(Error::semantic(
            "QUICK CLUSTER: fewer valid cases than clusters".to_string(),
        ));
    }

    // 1. Initial cluster centers (exact SPSS/PSPP algorithm).
    let mut centers: Vec<Vec<f64>> = valid_cases
        .iter()
        .take(ngroups)
        .map(|(_, row, _)| row.clone())
        .collect();

    if do_initial {
        for (_, row, _) in valid_cases.iter().skip(ngroups) {
            let (m, mn, mm) = centers_mindist(&centers);
            let (mq, delta, mp) = nearest_two(&centers, row);
            if delta > m {
                let d_mn = sq_dist(&centers[mn], row);
                let d_mm = sq_dist(&centers[mm], row);
                let which = if d_mn > d_mm { mm } else { mn };
                centers[which] = row.clone();
            } else if sq_dist(&centers[mp], row) > min_dist_from(&centers, mq) {
                centers[mq] = row.clone();
            }
        }
    }
    let initial_centers = centers.clone();
    let (init_min_dist, _, _) = centers_mindist(&centers);
    let conv_criteria = epsilon * init_min_dist;

    // 2. K-means iterations (exact PSPP kmeans_cluster loop).
    let mut counts = vec![0.0f64; ngroups];
    let mut updated = centers.clone();
    for _iter in 0..maxiter {
        // Step 2: running/batch mean including initial center with weight +1.
        counts.fill(0.0);
        for g in 0..ngroups {
            for j in 0..n_vars {
                updated[g][j] = centers[g][j];
            }
        }
        for (_, row, w) in &valid_cases {
            let (g, _, _) = nearest_two(&centers, row);
            counts[g] += *w;
            for j in 0..n_vars {
                updated[g][j] += row[j] * *w;
            }
        }
        for g in 0..ngroups {
            let denom = counts[g] + 1.0;
            for j in 0..n_vars {
                updated[g][j] /= denom;
            }
        }
        centers = updated.clone();

        // Step 3: reassign and compute pure cluster means.
        counts.fill(0.0);
        for g in 0..ngroups {
            for j in 0..n_vars {
                updated[g][j] = 0.0;
            }
        }
        for (_, row, w) in &valid_cases {
            let (g, _, _) = nearest_two(&centers, row);
            counts[g] += *w;
            for j in 0..n_vars {
                updated[g][j] += row[j] * *w;
            }
        }
        for g in 0..ngroups {
            if counts[g] > 0.0 {
                for j in 0..n_vars {
                    updated[g][j] /= counts[g];
                }
            }
        }
        let d = max_center_diff(&updated, &centers);
        centers = updated.clone();
        if d < conv_criteria || !do_update {
            break;
        }
    }

    // Recompute final cluster counts & assignments against `centers`.
    counts.fill(0.0);
    for (_, row, w) in &valid_cases {
        let (g, _, _) = nearest_two(&centers, row);
        counts[g] += *w;
    }

    // Order clusters by column 0 of final centers (PSPP `kmeans_order_groups`).
    let mut group_order: Vec<usize> = (0..ngroups).collect();
    group_order.sort_by(|&a, &b| {
        centers[a][0]
            .partial_cmp(&centers[b][0])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut inv_order = vec![0usize; ngroups];
    for (display_idx, &orig_idx) in group_order.iter().enumerate() {
        inv_order[orig_idx] = display_idx + 1; // 1-based cluster number
    }

    // Emit tables.
    if print_initial {
        rt.session.emit(OutputItem::Table(build_centers_table(
            "Initial Cluster Centers",
            &data,
            &vars,
            &initial_centers,
            &group_order,
            dec,
        )));
    }
    rt.session.emit(OutputItem::Table(build_centers_table(
        "Final Cluster Centers",
        &data,
        &vars,
        &centers,
        &group_order,
        dec,
    )));

    // Number of Cases in each Cluster.
    let mut count_table = Table::new(
        "Number of Cases in each Cluster",
        vec![String::new(), String::new(), "Count".into()],
    );
    let mut total_valid = 0.0f64;
    for i in 0..ngroups {
        let cnt = counts[group_order[i]];
        total_valid += cnt;
        count_table.push_row(vec![
            if i == 0 {
                Cell::Text("Cluster".into())
            } else {
                Cell::Empty
            },
            Cell::Num((i + 1) as f64, 0),
            Cell::Num(cnt, 0),
        ]);
    }
    count_table.push_row(vec![
        Cell::Text("Valid".into()),
        Cell::Empty,
        Cell::Num(total_valid, 0),
    ]);
    rt.session.emit(OutputItem::Table(count_table));

    // Per-case membership and distance.
    let mut saved_cluster = vec![f64::NAN; n_cases];
    let mut saved_distance = vec![f64::NAN; n_cases];
    let mut mem_table = if print_cluster {
        Some(Table::new(
            "Cluster Membership",
            vec!["Case Number".into(), "Cluster".into()],
        ))
    } else {
        None
    };
    for (c, row, _) in &valid_cases {
        let (orig_g, sq_d, _) = nearest_two(&centers, row);
        let cluster_num = inv_order[orig_g];
        saved_cluster[*c] = cluster_num as f64;
        saved_distance[*c] = sq_d.sqrt();
        if let Some(ref mut mt) = mem_table {
            mt.push_row(vec![
                Cell::Num((*c + 1) as f64, 0),
                Cell::Num(cluster_num as f64, 0),
            ]);
        }
    }
    if let Some(mt) = mem_table {
        rt.session.emit(OutputItem::Table(mt));
    }

    // Save requested variables onto permanent dataset.
    let mut used_names: Vec<String> = rt
        .data()
        .dict
        .vars
        .iter()
        .map(|v| v.name.to_ascii_lowercase())
        .collect();
    if let Some(explicit) = save_cluster {
        let name = explicit.unwrap_or_else(|| next_qcl_name(&used_names));
        used_names.push(name.to_ascii_lowercase());
        let mut var = Variable::new(name, VarType::Numeric);
        var.print_format = Format::new(FormatKind::F, 8, 2);
        var.write_format = var.print_format;
        var.measure = Measure::Nominal;
        rt.write_permanent_numeric_var(var, &saved_cluster);
    }
    if let Some(explicit) = save_distance {
        let name = explicit.unwrap_or_else(|| next_qcl_name(&used_names));
        used_names.push(name.to_ascii_lowercase());
        let mut var = Variable::new(name, VarType::Numeric);
        var.print_format = Format::new(FormatKind::F, 8, 2);
        var.write_format = var.print_format;
        var.measure = Measure::Scale;
        rt.write_permanent_numeric_var(var, &saved_distance);
    }

    Ok(())
}

fn next_qcl_name(used: &[String]) -> String {
    for i in 0..10000 {
        let cand = format!("QCL_{i}");
        if !used.iter().any(|u| u.eq_ignore_ascii_case(&cand)) {
            return cand;
        }
    }
    "QCL_0".to_string()
}

fn sq_dist(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| (x - y) * (x - y))
        .sum()
}

fn centers_mindist(centers: &[Vec<f64>]) -> (f64, usize, usize) {
    let mut best = f64::INFINITY;
    let mut mn = 0;
    let mut mm = 1.min(centers.len().saturating_sub(1));
    for i in 0..centers.len() {
        for j in (i + 1)..centers.len() {
            let d = sq_dist(&centers[i], &centers[j]);
            if d < best {
                best = d;
                mn = i;
                mm = j;
            }
        }
    }
    (best, mn, mm)
}

fn min_dist_from(centers: &[Vec<f64>], which: usize) -> f64 {
    let mut best = f64::INFINITY;
    for (i, c) in centers.iter().enumerate() {
        if i == which {
            continue;
        }
        let d = sq_dist(c, &centers[which]);
        if d < best {
            best = d;
        }
    }
    best
}

fn nearest_two(centers: &[Vec<f64>], row: &[f64]) -> (usize, f64, usize) {
    let mut d0 = f64::INFINITY;
    let mut d1 = f64::INFINITY;
    let mut g0 = 0usize;
    let mut g1 = 0usize;
    for (i, c) in centers.iter().enumerate() {
        let d = sq_dist(c, row);
        if d < d0 {
            d1 = d0;
            g1 = g0;
            d0 = d;
            g0 = i;
        } else if d < d1 {
            d1 = d;
            g1 = i;
        }
    }
    (g0, d0, g1)
}

fn max_center_diff(m1: &[Vec<f64>], m2: &[Vec<f64>]) -> f64 {
    m1.iter()
        .zip(m2.iter())
        .map(|(a, b)| sq_dist(a, b))
        .fold(f64::NEG_INFINITY, f64::max)
}

fn build_centers_table(
    title: &str,
    data: &Dataset,
    vars: &[usize],
    centers: &[Vec<f64>],
    group_order: &[usize],
    dec: u8,
) -> Table {
    let ngroups = group_order.len();
    let mut col_titles = vec![String::new(), "Cluster".into()];
    for _ in 1..ngroups {
        col_titles.push(String::new());
    }
    let mut table = Table::new(title, col_titles);
    let mut hdr = vec![Cell::Empty];
    for i in 0..ngroups {
        hdr.push(Cell::Num((i + 1) as f64, 0));
    }
    table.push_row(hdr);
    for (vi, &var_idx) in vars.iter().enumerate() {
        let mut row = vec![Cell::Text(data.dict.vars[var_idx].name.clone())];
        for &g in group_order {
            row.push(Cell::Num(centers[g][vi], dec));
        }
        table.push_row(row);
    }
    table
}
