//! FACTOR: Principal Components (PC) and Principal Axis Factoring (PAF),
//! raw-data and `MATRIX=IN(COR=*|COV=*)` inputs, correlation and covariance
//! methods, Anti-Image Matrices (AIC), KMO & Bartlett's Test of Sphericity,
//! Communalities, Total Variance Explained, Component/Factor Matrix (with
//! `/FORMAT=SORT` and `/FORMAT=BLANK`), and Kaiser-normalized Varimax rotation.

use stubhead_core::{
    Cell, ColumnValues, Command, Dataset, Error, OutputItem, Result, Session, Table, Token,
    TokenKind,
};

use crate::data::{
    WMoments, case_usable, case_weight, count_cell, expand_var_list, has_word,
    include_user_missing, is_sysmiss, num_cell, num_column, parse_subcommands, spss_pct_cell,
    var_display, words,
};
use crate::dist;
use crate::linalg::{invert_matrix, jacobi_eigen_symmetric};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Extraction {
    Pc,
    Paf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rotation {
    Varimax,
    NoRotate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnalysisMethod {
    Correlation,
    Covariance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatrixKind {
    Cor,
    Cov,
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

fn parse_paren_number(tokens: &[Token], keyword: &str) -> Option<f64> {
    for (i, tok) in tokens.iter().enumerate() {
        if tok.is_word(keyword) {
            for t in &tokens[i + 1..] {
                match t.kind {
                    TokenKind::Punct('(') | TokenKind::Punct('=') => continue,
                    TokenKind::Number(v) => return Some(v),
                    _ => break,
                }
            }
        }
    }
    None
}

fn detect_matrix_in(subs: &crate::data::Subcommands) -> Option<MatrixKind> {
    let check = |tokens: &[Token]| -> Option<MatrixKind> {
        let ws = words(tokens);
        if ws.iter().any(|w| w == "IN") {
            if ws.iter().any(|w| w == "COV" || w == "COVARIANCE") {
                return Some(MatrixKind::Cov);
            }
            return Some(MatrixKind::Cor);
        }
        None
    };
    if let Some(toks) = subs.get("MATRIX")
        && let Some(k) = check(toks)
    {
        return Some(k);
    }
    if subs.body.iter().any(|t| t.is_word("MATRIX")) {
        return check(&subs.body);
    }
    None
}

struct MatrixInput {
    matrix: Vec<Vec<f64>>,
    cov_matrix: Option<Vec<Vec<f64>>>,
    n_obs: f64,
    means: Option<Vec<f64>>,
    sds: Option<Vec<f64>>,
}

fn read_matrix_input(
    ds: &Dataset,
    vars: &[usize],
    kind: MatrixKind,
    method: AnalysisMethod,
) -> Result<MatrixInput> {
    let rowtype_idx = ds
        .dict
        .by_name("ROWTYPE_")
        .ok_or_else(|| Error::semantic("FACTOR: MATRIX=IN requires ROWTYPE_ variable"))?;
    let varname_idx = ds.dict.by_name("VARNAME_");

    let rowtypes = match &ds.columns[rowtype_idx].values {
        ColumnValues::Str(v) => v,
        _ => {
            return Err(Error::semantic(
                "FACTOR: ROWTYPE_ must be a string variable",
            ));
        }
    };
    let varnames = varname_idx.and_then(|idx| match &ds.columns[idx].values {
        ColumnValues::Str(v) => Some(v.as_slice()),
        _ => None,
    });

    let p = vars.len();
    let var_names_upper: Vec<String> = vars
        .iter()
        .map(|&v| ds.dict.vars[v].name.to_ascii_uppercase())
        .collect();
    let cols: Vec<&[f64]> = vars
        .iter()
        .map(|&v| num_column(ds, v).expect("numeric"))
        .collect();

    let mut mat = vec![vec![f64::NAN; p]; p];
    let mut means_vec: Option<Vec<f64>> = None;
    let mut sds_vec: Option<Vec<f64>> = None;
    let mut n_obs = 0.0f64;

    let want_rt = match kind {
        MatrixKind::Cor => "CORR",
        MatrixKind::Cov => "COV",
    };

    let mut sequential_row = 0usize;
    for r in 0..ds.n_cases() {
        let rt = rowtypes[r]
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        if rt == "MEAN" {
            means_vec = Some(cols.iter().map(|c| c[r]).collect());
        } else if rt == "STDDEV" || rt == "SD" {
            sds_vec = Some(cols.iter().map(|c| c[r]).collect());
        } else if rt == "N" {
            for col in &cols {
                if !is_sysmiss(col[r]) && col[r] > 0.0 {
                    n_obs = col[r];
                    break;
                }
            }
        } else if rt == want_rt || (kind == MatrixKind::Cor && rt == "COR") {
            let row_pos = if let Some(vns) = varnames {
                let vn = vns[r].as_deref().unwrap_or("").trim().to_ascii_uppercase();
                var_names_upper.iter().position(|n| n == &vn)
            } else if sequential_row < p {
                let pos = sequential_row;
                sequential_row += 1;
                Some(pos)
            } else {
                None
            };
            if let Some(i) = row_pos {
                for j in 0..p {
                    let val = cols[j][r];
                    if !is_sysmiss(val) {
                        mat[i][j] = val;
                    }
                }
            }
        }
    }

    // Symmetrize if lower or upper triangle only.
    for i in 0..p {
        if !mat[i][i].is_finite() {
            mat[i][i] = if kind == MatrixKind::Cor {
                1.0
            } else if let Some(ref sds) = sds_vec {
                sds[i] * sds[i]
            } else {
                1.0
            };
        }
        for j in (i + 1)..p {
            if !mat[i][j].is_finite() && mat[j][i].is_finite() {
                mat[i][j] = mat[j][i];
            } else if !mat[j][i].is_finite() && mat[i][j].is_finite() {
                mat[j][i] = mat[i][j];
            } else if !mat[i][j].is_finite() && !mat[j][i].is_finite() {
                mat[i][j] = 0.0;
                mat[j][i] = 0.0;
            }
        }
    }

    let (analysis_mat, cov_mat) = match (kind, method) {
        (MatrixKind::Cor, AnalysisMethod::Correlation) => (mat, None),
        (MatrixKind::Cov, AnalysisMethod::Covariance) => (mat.clone(), Some(mat)),
        (MatrixKind::Cov, AnalysisMethod::Correlation) => {
            let mut corr = vec![vec![0.0; p]; p];
            for i in 0..p {
                corr[i][i] = 1.0;
                for j in (i + 1)..p {
                    let denom = (mat[i][i] * mat[j][j]).max(0.0).sqrt();
                    let r = if denom > 0.0 {
                        (mat[i][j] / denom).clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    corr[i][j] = r;
                    corr[j][i] = r;
                }
            }
            (corr, Some(mat))
        }
        (MatrixKind::Cor, AnalysisMethod::Covariance) => {
            if let Some(ref sds) = sds_vec {
                let mut cov = vec![vec![0.0; p]; p];
                for i in 0..p {
                    for j in 0..p {
                        cov[i][j] = mat[i][j] * sds[i] * sds[j];
                    }
                }
                (cov.clone(), Some(cov))
            } else {
                (mat, None)
            }
        }
    };

    Ok(MatrixInput {
        matrix: analysis_mat,
        cov_matrix: cov_mat,
        n_obs,
        means: means_vec,
        sds: sds_vec,
    })
}

fn build(ds: &Dataset, command: &Command, include_missing: bool) -> Result<Vec<Table>> {
    let subs = parse_subcommands(&command.tokens);
    let matrix_in = detect_matrix_in(&subs);

    let mut vars = if let Some(toks) = subs.get("ANALYSIS") {
        if has_word(toks, "ALL") {
            if let Some(vtoks) = subs.get("VARIABLES").or_else(|| subs.get("VAR")) {
                expand_var_list(ds, vtoks)
            } else {
                (0..ds.dict.vars.len()).collect()
            }
        } else {
            expand_var_list(ds, toks)
        }
    } else if let Some(toks) = subs.get("VARIABLES").or_else(|| subs.get("VAR")) {
        expand_var_list(ds, toks)
    } else if !subs.body.is_empty() && matrix_in.is_none() {
        expand_var_list(ds, &subs.body)
    } else {
        (0..ds.dict.vars.len()).collect()
    };
    // Keep only numeric variables (excluding matrix metadata columns).
    vars.retain(|&v| {
        num_column(ds, v).is_some()
            && !ds.dict.vars[v].name.eq_ignore_ascii_case("ROWTYPE_")
            && !ds.dict.vars[v].name.eq_ignore_ascii_case("VARNAME_")
    });
    if vars.len() < 2 {
        return Err(Error::semantic(
            "FACTOR: at least 2 numeric variables are required",
        ));
    }

    let method = if let Some(toks) = subs.get("METHOD") {
        let ws = words(toks);
        if ws.iter().any(|w| w == "COVARIANCE" || w == "COV") {
            AnalysisMethod::Covariance
        } else {
            AnalysisMethod::Correlation
        }
    } else {
        AnalysisMethod::Correlation
    };

    let extraction = if let Some(toks) = subs.get("EXTRACTION") {
        let ws = words(toks);
        if ws.iter().any(|w| w == "PAF") {
            Extraction::Paf
        } else {
            Extraction::Pc
        }
    } else {
        Extraction::Pc
    };

    let rotation = if let Some(toks) = subs.get("ROTATION") {
        let ws = words(toks);
        if ws.iter().any(|w| w == "NOROTATE" || w == "NONE") {
            Rotation::NoRotate
        } else {
            Rotation::Varimax
        }
    } else {
        Rotation::Varimax
    };

    // Scope `/CRITERIA`: CRITERIA before `/EXTRACTION` governs extraction;
    // CRITERIA after `/EXTRACTION` governs rotation (so `/CRITERIA=ITERATE(0)`
    // before `/ROTATION=NOROTATE` does not clobber PAF extraction iterations).
    let mut fixed_factors: Option<usize> = None;
    let mut mineigen = 1.0_f64;
    let mut has_criteria = false;
    let mut max_iter = 25usize;
    let mut seen_extraction = false;
    for (key, toks) in &subs.subs {
        if key.eq_ignore_ascii_case("EXTRACTION") {
            seen_extraction = true;
        } else if key.eq_ignore_ascii_case("CRITERIA") {
            if let Some(k) = parse_paren_number(toks, "FACTORS") {
                fixed_factors = Some((k.round() as usize).max(1));
                has_criteria = true;
            }
            if let Some(e) = parse_paren_number(toks, "MINEIGEN") {
                mineigen = e;
                has_criteria = true;
            }
            if !seen_extraction && let Some(it) = parse_paren_number(toks, "ITERATE") {
                max_iter = (it.round() as usize).clamp(1, 500);
            }
        }
    }

    let mut format_sort = false;
    let mut format_blank: Option<f64> = None;
    for toks in subs.get_all("FORMAT") {
        let ws = words(toks);
        if ws.iter().any(|w| w == "SORT") {
            format_sort = true;
        }
        if let Some(b) = parse_paren_number(toks, "BLANK") {
            format_blank = Some(b);
        }
    }

    let mut print_univariate = false;
    let mut print_corr = false;
    let mut print_cov = false;
    let mut print_aic = false;
    let mut print_kmo = false;
    let mut print_initial = true;
    let mut print_extraction = true;
    let mut print_rotation = true;
    let print_subs = subs.get_all("PRINT");
    if !print_subs.is_empty() {
        print_initial = false;
        print_extraction = false;
        print_rotation = false;
        for toks in print_subs {
            for w in words(toks) {
                match w.as_str() {
                    "DEFAULT" => {
                        print_initial = true;
                        print_extraction = true;
                        print_rotation = true;
                    }
                    "ALL" => {
                        print_univariate = true;
                        print_corr = true;
                        print_aic = true;
                        print_kmo = true;
                        print_initial = true;
                        print_extraction = true;
                        print_rotation = true;
                    }
                    "UNIVARIATE" => print_univariate = true,
                    "CORRELATION" | "CORR" => print_corr = true,
                    "COVARIANCE" | "COV" => print_cov = true,
                    "AIC" => print_aic = true,
                    "KMO" => print_kmo = true,
                    "INITIAL" => print_initial = true,
                    "EXTRACTION" => print_extraction = true,
                    "ROTATION" => print_rotation = true,
                    _ => {}
                }
            }
        }
    }

    let p = vars.len();
    let (analysis_mat, corr_for_kmo, cov_mat_opt, total_w, moments_opt) =
        if let Some(mk) = matrix_in {
            let mi = read_matrix_input(ds, &vars, mk, method)?;
            let corr_kmo = if method == AnalysisMethod::Correlation {
                mi.matrix.clone()
            } else {
                let mut r = vec![vec![0.0; p]; p];
                for i in 0..p {
                    r[i][i] = 1.0;
                    for j in (i + 1)..p {
                        let d = (mi.matrix[i][i] * mi.matrix[j][j]).max(0.0).sqrt();
                        let v = if d > 0.0 {
                            (mi.matrix[i][j] / d).clamp(-1.0, 1.0)
                        } else {
                            0.0
                        };
                        r[i][j] = v;
                        r[j][i] = v;
                    }
                }
                r
            };
            let _ = (&mi.means, &mi.sds);
            (mi.matrix, corr_kmo, mi.cov_matrix, mi.n_obs, None)
        } else {
            // Listwise complete cases.
            let cases: Vec<usize> = (0..ds.n_cases())
                .filter(|&c| {
                    case_weight(ds, c) > 0.0
                        && vars.iter().all(|&v| case_usable(ds, v, c, include_missing))
                })
                .collect();
            if cases.len() < 2 {
                return Ok(Vec::new());
            }

            let cols: Vec<&[f64]> = vars
                .iter()
                .map(|&v| num_column(ds, v).expect("numeric"))
                .collect();
            let ws: Vec<f64> = cases.iter().map(|&c| case_weight(ds, c)).collect();
            let total_w: f64 = ws.iter().sum();

            let mut moments: Vec<WMoments> = Vec::with_capacity(p);
            for col in &cols {
                let mut m = WMoments::new();
                for (&c, &w) in cases.iter().zip(&ws) {
                    m.add(col[c], w);
                }
                moments.push(m);
            }

            let means: Vec<f64> = moments.iter().map(|m| m.mean()).collect();
            let sds: Vec<f64> = moments.iter().map(|m| m.stddev()).collect();
            let mut corr = vec![vec![0.0; p]; p];
            let mut cov = vec![vec![0.0; p]; p];
            for i in 0..p {
                corr[i][i] = 1.0;
                cov[i][i] = sds[i] * sds[i];
                for j in (i + 1)..p {
                    let mut sxy = 0.0;
                    for (&c, &w) in cases.iter().zip(&ws) {
                        sxy += w * (cols[i][c] - means[i]) * (cols[j][c] - means[j]);
                    }
                    let c_ij = if total_w > 1.0 {
                        sxy / (total_w - 1.0)
                    } else {
                        0.0
                    };
                    cov[i][j] = c_ij;
                    cov[j][i] = c_ij;
                    let denom = (total_w - 1.0) * sds[i] * sds[j];
                    let r = if denom > 0.0 {
                        (sxy / denom).clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    corr[i][j] = r;
                    corr[j][i] = r;
                }
            }
            let am = if method == AnalysisMethod::Covariance {
                cov.clone()
            } else {
                corr.clone()
            };
            (am, corr, Some(cov), total_w, Some(moments))
        };

    let (init_evals, init_evecs) = jacobi_eigen_symmetric(&analysis_mat);

    // Determine number of components/factors to extract.
    let n_factors = if let Some(k) = fixed_factors {
        k.min(p)
    } else if matrix_in.is_some() && !has_criteria {
        p.saturating_sub(1).max(1)
    } else {
        let count = init_evals.iter().filter(|&&e| e >= mineigen).count();
        count.max(1).min(p)
    };

    // Initial communalities & extraction loadings.
    let (init_comm, loadings, extr_ss) = match extraction {
        Extraction::Pc => {
            let init_comm: Vec<f64> = (0..p).map(|i| analysis_mat[i][i]).collect();
            let mut load = vec![vec![0.0; n_factors]; p];
            let mut ss = vec![0.0; n_factors];
            for k in 0..n_factors {
                let lam = init_evals[k].max(0.0);
                let rt = lam.sqrt();
                for i in 0..p {
                    load[i][k] = init_evecs[i][k] * rt;
                }
                ss[k] = lam;
            }
            (init_comm, load, ss)
        }
        Extraction::Paf => extract_paf(&analysis_mat, n_factors, max_iter),
    };

    let extr_comm: Vec<f64> = (0..p)
        .map(|i| loadings[i].iter().map(|v| v * v).sum())
        .collect();

    // Rotation (Kaiser-normalized Varimax).
    let rotated = if rotation == Rotation::Varimax && n_factors >= 2 {
        let rot = varimax_kaiser(&loadings);
        let rot_ss: Vec<f64> = (0..n_factors)
            .map(|k| rot.iter().map(|row| row[k] * row[k]).sum())
            .collect();
        Some((rot, rot_ss))
    } else {
        None
    };

    let mut out = Vec::new();
    let var_names: Vec<String> = vars.iter().map(|&v| var_display(ds, v)).collect();

    // 1. Optional Descriptive Statistics
    if print_univariate && let Some(ref moments) = moments_opt {
        let mut t = Table::new(
            "Descriptive Statistics",
            vec![
                "".into(),
                "Mean".into(),
                "Std. Deviation".into(),
                "Analysis N".into(),
            ],
        );
        for (i, m) in moments.iter().enumerate() {
            t.push_row(vec![
                Cell::Text(var_names[i].clone()),
                num_cell(m.mean(), 3),
                num_cell(m.stddev(), 3),
                count_cell(m.n()),
            ]);
        }
        out.push(t);
    }

    // 2. Optional Correlation Matrix
    if print_corr {
        let mut hdr = vec!["".into(), "".into()];
        hdr.extend(var_names.iter().cloned());
        let mut t = Table::new("Correlation Matrix", hdr);
        for i in 0..p {
            let mut row = vec![
                if i == 0 {
                    Cell::Text("Correlation".into())
                } else {
                    Cell::Empty
                },
                Cell::Text(var_names[i].clone()),
            ];
            for &val in &corr_for_kmo[i] {
                row.push(num_cell(val, 3));
            }
            t.push_row(row);
        }
        out.push(t);
    }

    // 2b. Optional Covariance Matrix
    if print_cov && let Some(ref cov_mat) = cov_mat_opt {
        let mut hdr = vec!["".into()];
        hdr.extend(var_names.iter().cloned());
        let mut t = Table::new("Covariance Matrix", hdr);
        for i in 0..p {
            let mut row = vec![Cell::Text(var_names[i].clone())];
            for &val in &cov_mat[i] {
                row.push(num_cell(val, 3));
            }
            t.push_row(row);
        }
        out.push(t);
    }

    // 2c. Optional Anti-Image Matrices (AIC)
    if print_aic && let Some(inv) = invert_matrix(&corr_for_kmo) {
        let mut hdr = vec!["".into(), "".into()];
        hdr.extend(var_names.iter().cloned());
        let mut t = Table::new("Anti-Image Matrices", hdr);
        // Anti-image Covariance: inv[i][j] / (inv[i][i] * inv[j][j])
        for i in 0..p {
            let mut row = vec![
                if i == 0 {
                    Cell::Text("Anti-image Covariance".into())
                } else {
                    Cell::Empty
                },
                Cell::Text(var_names[i].clone()),
            ];
            for j in 0..p {
                let denom = inv[i][i] * inv[j][j];
                let val = if denom > 0.0 {
                    inv[i][j] / denom
                } else {
                    f64::NAN
                };
                row.push(num_cell(val, 3));
            }
            t.push_row(row);
        }
        // Anti-image Correlation: off-diag = inv[i][j] / sqrt(inv[i][i]*inv[j][j]), diag = MSA_i
        for i in 0..p {
            let mut row = vec![
                if i == 0 {
                    Cell::Text("Anti-image Correlation".into())
                } else {
                    Cell::Empty
                },
                Cell::Text(var_names[i].clone()),
            ];
            for j in 0..p {
                if i == j {
                    let mut sum_r2 = 0.0;
                    let mut sum_q2 = 0.0;
                    for k in 0..p {
                        if k == i {
                            continue;
                        }
                        sum_r2 += corr_for_kmo[i][k].powi(2);
                        let d = (inv[i][i] * inv[k][k]).max(0.0).sqrt();
                        if d > 0.0 {
                            let q = inv[i][k] / d;
                            sum_q2 += q * q;
                        }
                    }
                    let msa = if sum_r2 + sum_q2 > 0.0 {
                        sum_r2 / (sum_r2 + sum_q2)
                    } else {
                        f64::NAN
                    };
                    row.push(num_cell(msa, 3));
                } else {
                    let d = (inv[i][i] * inv[j][j]).max(0.0).sqrt();
                    let val = if d > 0.0 { inv[i][j] / d } else { f64::NAN };
                    row.push(num_cell(val, 3));
                }
            }
            t.push_row(row);
        }
        out.push(t);
    }

    // 3. Optional KMO and Bartlett's Test
    if print_kmo {
        let kmo = compute_kmo(&corr_for_kmo);
        let (kmo_evals, _) = jacobi_eigen_symmetric(&corr_for_kmo);
        let det: f64 = kmo_evals.iter().product();
        let df_bart = (p * (p - 1) / 2) as f64;
        let chi2_bart = if det > 0.0 && total_w > 1.0 {
            -((total_w - 1.0) - (2.0 * p as f64 + 5.0) / 6.0) * det.ln()
        } else {
            f64::NAN
        };
        let sig_bart = if chi2_bart.is_finite() {
            dist::chi2_sf(chi2_bart, df_bart)
        } else {
            f64::NAN
        };
        let mut t = Table::new(
            "KMO and Bartlett's Test",
            vec!["".into(), "".into(), "".into()],
        );
        t.push_row(vec![
            Cell::Text("Kaiser-Meyer-Olkin Measure of Sampling Adequacy".into()),
            Cell::Empty,
            num_cell(kmo, 3),
        ]);
        t.push_row(vec![
            Cell::Text("Bartlett's Test of Sphericity".into()),
            Cell::Text("Approx. Chi-Square".into()),
            num_cell(chi2_bart, 3),
        ]);
        t.push_row(vec![
            Cell::Empty,
            Cell::Text("df".into()),
            count_cell(df_bart),
        ]);
        t.push_row(vec![
            Cell::Empty,
            Cell::Text("Sig.".into()),
            num_cell(sig_bart, 3),
        ]);
        out.push(t);
    }

    // 4. Communalities
    if print_initial || print_extraction {
        let mut hdr = vec!["".into(), "Initial".into()];
        if print_extraction {
            hdr.push("Extraction".into());
        }
        let mut t = Table::new("Communalities", hdr);
        for i in 0..p {
            let mut row = vec![Cell::Text(var_names[i].clone()), num_cell(init_comm[i], 3)];
            if print_extraction {
                row.push(num_cell(extr_comm[i], 3));
            }
            t.push_row(row);
        }
        out.push(t);
    }

    // 5. Total Variance Explained
    if print_initial || print_extraction || print_rotation {
        let has_extr = print_extraction;
        let has_rot = print_rotation && rotated.is_some();
        let mut hdr = vec![
            "".into(),
            "Initial Eigenvalues".into(),
            "".into(),
            "".into(),
        ];
        let mut sub = vec![
            Cell::Empty,
            Cell::Text("Total".into()),
            Cell::Text("% of Variance".into()),
            Cell::Text("Cumulative %".into()),
        ];
        if has_extr {
            hdr.extend([
                "Extraction Sums of Squared Loadings".into(),
                "".into(),
                "".into(),
            ]);
            sub.extend([
                Cell::Text("Total".into()),
                Cell::Text("% of Variance".into()),
                Cell::Text("Cumulative %".into()),
            ]);
        }
        if has_rot {
            hdr.extend([
                "Rotation Sums of Squared Loadings".into(),
                "".into(),
                "".into(),
            ]);
            sub.extend([
                Cell::Text("Total".into()),
                Cell::Text("% of Variance".into()),
                Cell::Text("Cumulative %".into()),
            ]);
        }
        let mut t = Table::new("Total Variance Explained", hdr);
        t.push_row(sub);

        let total_var: f64 = (0..p).map(|i| analysis_mat[i][i]).sum::<f64>().max(1e-300);
        let mut cum_init = 0.0;
        let mut cum_extr = 0.0;
        let mut cum_rot = 0.0;
        for k in 0..p {
            let ev = init_evals[k];
            let pct_init = 100.0 * ev / total_var;
            cum_init += pct_init;
            let mut row = vec![
                count_cell((k + 1) as f64),
                num_cell(ev, 3),
                spss_pct_cell(pct_init),
                spss_pct_cell(cum_init),
            ];
            if has_extr {
                if k < n_factors {
                    let ess = extr_ss[k];
                    let pct_e = 100.0 * ess / total_var;
                    cum_extr += pct_e;
                    row.push(num_cell(ess, 3));
                    row.push(spss_pct_cell(pct_e));
                    row.push(spss_pct_cell(cum_extr));
                } else {
                    row.push(Cell::Empty);
                    row.push(Cell::Empty);
                    row.push(Cell::Empty);
                }
            }
            if has_rot && let Some((_, ref rot_ss)) = rotated {
                if k < n_factors {
                    let rss = rot_ss[k];
                    let pct_r = 100.0 * rss / total_var;
                    cum_rot += pct_r;
                    row.push(num_cell(rss, 3));
                    row.push(spss_pct_cell(pct_r));
                    row.push(spss_pct_cell(cum_rot));
                } else {
                    row.push(Cell::Empty);
                    row.push(Cell::Empty);
                    row.push(Cell::Empty);
                }
            }
            t.push_row(row);
        }
        out.push(t);
    }

    // 6. Component / Factor Matrix
    let comp_kind = match extraction {
        Extraction::Pc => "Component",
        Extraction::Paf => "Factor",
    };
    let emit_comp_matrix =
        print_extraction || (matrix_in.is_some() && (print_aic || print_kmo || print_cov));
    if emit_comp_matrix {
        let mut hdr = vec!["".into(), comp_kind.into()];
        for _ in 1..n_factors {
            hdr.push(String::new());
        }
        let mut t = Table::new(format!("{comp_kind} Matrix"), hdr);
        let mut sub = vec![Cell::Empty];
        for k in 1..=n_factors {
            sub.push(count_cell(k as f64));
        }
        t.push_row(sub);
        let row_order = loading_row_order(&loadings, format_sort);
        for i in row_order {
            let mut row = vec![Cell::Text(var_names[i].clone())];
            for &val in &loadings[i] {
                if let Some(th) = format_blank
                    && val.abs() < th
                {
                    row.push(Cell::Empty);
                } else {
                    row.push(num_cell(val, 3));
                }
            }
            t.push_row(row);
        }
        out.push(t);
    }

    // 7. Rotated Component / Factor Matrix
    if print_rotation && let Some((ref rot, _)) = rotated {
        let mut hdr = vec!["".into(), comp_kind.into()];
        for _ in 1..n_factors {
            hdr.push(String::new());
        }
        let mut t = Table::new(format!("Rotated {comp_kind} Matrix"), hdr);
        let mut sub = vec![Cell::Empty];
        for k in 1..=n_factors {
            sub.push(count_cell(k as f64));
        }
        t.push_row(sub);
        let row_order = loading_row_order(rot, format_sort);
        for i in row_order {
            let mut row = vec![Cell::Text(var_names[i].clone())];
            for &val in &rot[i] {
                if let Some(th) = format_blank
                    && val.abs() < th
                {
                    row.push(Cell::Empty);
                } else {
                    row.push(num_cell(val, 3));
                }
            }
            t.push_row(row);
        }
        out.push(t);
    }

    Ok(out)
}

fn loading_row_order(loadings: &[Vec<f64>], sort: bool) -> Vec<usize> {
    let mut order: Vec<usize> = (0..loadings.len()).collect();
    if !sort {
        return order;
    }
    order.sort_by(|&a, &b| {
        let dom = |row: &[f64]| -> (usize, f64) {
            let mut best_k = 0usize;
            let mut best_v = -1.0f64;
            for (k, &v) in row.iter().enumerate() {
                if v.abs() > best_v {
                    best_v = v.abs();
                    best_k = k;
                }
            }
            (best_k, best_v)
        };
        let (ka, va) = dom(&loadings[a]);
        let (kb, vb) = dom(&loadings[b]);
        ka.cmp(&kb).then_with(|| vb.total_cmp(&va))
    });
    order
}

fn compute_kmo(corr: &[Vec<f64>]) -> f64 {
    let p = corr.len();
    let Some(inv) = invert_matrix(corr) else {
        return f64::NAN;
    };
    let mut sum_r2 = 0.0;
    let mut sum_q2 = 0.0;
    for i in 0..p {
        for j in 0..p {
            if i == j {
                continue;
            }
            sum_r2 += corr[i][j] * corr[i][j];
            let denom = (inv[i][i] * inv[j][j]).max(0.0).sqrt();
            if denom > 0.0 {
                let q = -inv[i][j] / denom;
                sum_q2 += q * q;
            }
        }
    }
    if sum_r2 + sum_q2 > 0.0 {
        sum_r2 / (sum_r2 + sum_q2)
    } else {
        f64::NAN
    }
}

fn extract_paf(
    corr: &[Vec<f64>],
    n_factors: usize,
    max_iter: usize,
) -> (Vec<f64>, Vec<Vec<f64>>, Vec<f64>) {
    let p = corr.len();
    // Initial communalities: squared multiple correlations (1 - 1 / inv(R)_ii).
    let init_comm: Vec<f64> = if let Some(inv) = invert_matrix(corr) {
        (0..p)
            .map(|i| {
                if inv[i][i] > 0.0 {
                    (1.0 - 1.0 / inv[i][i]).clamp(0.0, 1.0)
                } else {
                    0.5
                }
            })
            .collect()
    } else {
        (0..p)
            .map(|i| {
                corr[i]
                    .iter()
                    .enumerate()
                    .filter(|&(j, _)| j != i)
                    .map(|(_, &r)| r.abs())
                    .fold(0.0_f64, f64::max)
            })
            .collect()
    };

    let mut comm = init_comm.clone();
    let mut loadings = vec![vec![0.0; n_factors]; p];
    let mut ss = vec![0.0; n_factors];

    for _ in 0..max_iter {
        let mut reduced = corr.to_vec();
        for i in 0..p {
            reduced[i][i] = comm[i];
        }
        let (evals, evecs) = jacobi_eigen_symmetric(&reduced);
        let mut next_load = vec![vec![0.0; n_factors]; p];
        let mut next_ss = vec![0.0; n_factors];
        for k in 0..n_factors {
            let lam = evals[k].max(0.0);
            let rt = lam.sqrt();
            for i in 0..p {
                next_load[i][k] = evecs[i][k] * rt;
            }
            next_ss[k] = lam;
        }
        let next_comm: Vec<f64> = (0..p)
            .map(|i| next_load[i].iter().map(|v| v * v).sum())
            .collect();
        let max_diff = comm
            .iter()
            .zip(&next_comm)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f64, f64::max);
        loadings = next_load;
        ss = next_ss;
        comm = next_comm;
        if max_diff < 1e-3 || comm.iter().any(|&c| c > 1.0) {
            break;
        }
    }
    (init_comm, loadings, ss)
}

/// Kaiser-normalized orthogonal Varimax rotation (exact match to SPSS/R).
fn varimax_kaiser(loadings: &[Vec<f64>]) -> Vec<Vec<f64>> {
    let p = loadings.len();
    let m = loadings.first().map(|r| r.len()).unwrap_or(0);
    if p == 0 || m < 2 {
        return loadings.to_vec();
    }

    // Row normalization by sqrt(communality).
    let h: Vec<f64> = loadings
        .iter()
        .map(|row| {
            let norm = row.iter().map(|v| v * v).sum::<f64>().sqrt();
            if norm > 1e-12 { norm } else { 1.0 }
        })
        .collect();
    let mut b: Vec<Vec<f64>> = (0..p)
        .map(|i| (0..m).map(|k| loadings[i][k] / h[i]).collect())
        .collect();

    let pf = p as f64;
    for _sweep in 0..100 {
        let mut max_phi = 0.0_f64;
        for r in 0..m {
            for s in (r + 1)..m {
                let mut a_sum = 0.0;
                let mut b_sum = 0.0;
                let mut c_sum = 0.0;
                let mut d_sum = 0.0;
                for row in &b {
                    let x = row[r];
                    let y = row[s];
                    let u = x * x - y * y;
                    let v = 2.0 * x * y;
                    a_sum += u;
                    b_sum += v;
                    c_sum += u * u - v * v;
                    d_sum += 2.0 * u * v;
                }
                let num = d_sum - 2.0 * a_sum * b_sum / pf;
                let den = c_sum - (a_sum * a_sum - b_sum * b_sum) / pf;
                let phi = 0.25 * num.atan2(den);
                if phi.abs() > max_phi {
                    max_phi = phi.abs();
                }
                if phi.abs() > 1e-12 {
                    let cos_p = phi.cos();
                    let sin_p = phi.sin();
                    for row in &mut b {
                        let x = row[r];
                        let y = row[s];
                        row[r] = x * cos_p + y * sin_p;
                        row[s] = -x * sin_p + y * cos_p;
                    }
                }
            }
        }
        if max_phi < 1e-10 {
            break;
        }
    }

    // Denormalize rows.
    let mut rot: Vec<Vec<f64>> = (0..p)
        .map(|i| (0..m).map(|k| b[i][k] * h[i]).collect())
        .collect();

    // Sort factors descending by sum of squared loadings and enforce positive sum/dominant sign.
    let mut order: Vec<usize> = (0..m).collect();
    let ssq: Vec<f64> = (0..m)
        .map(|k| rot.iter().map(|row| row[k] * row[k]).sum())
        .collect();
    order.sort_by(|&a, &b| ssq[b].total_cmp(&ssq[a]));

    let mut sorted = vec![vec![0.0; m]; p];
    for (new_k, &old_k) in order.iter().enumerate() {
        let sum_load: f64 = rot.iter().map(|row| row[old_k]).sum();
        let sign = if sum_load < 0.0 { -1.0 } else { 1.0 };
        for i in 0..p {
            sorted[i][new_k] = rot[i][old_k] * sign;
        }
    }
    rot = sorted;
    rot
}
