//! `FACTOR /MATRIX=IN(...)`: Principal Components / Factor Analysis from a matrix dataset.
//!
//! Reads a SPSS matrix dataset (`ROWTYPE_`, `VARNAME_`, numeric analysis variables)
//! from the active dataset (`*`) or a `.sav` file, performs symmetric eigendecomposition
//! (Householder tridiagonalization + implicit symmetric QR with Wilkinson shift),
//! and emits PSPP-conformant pivot tables (`Correlation Matrix`, `Covariance Matrix`,
//! `KMO and Bartlett's Test`, `Anti-Image Matrices`, `Communalities`,
//! `Total Variance Explained`, and `Component Matrix`).

use stubhead_core::{Cell, Command, Dataset, Error, OutputItem, Result, Table, Value};

use crate::Runtime;
use crate::commands::Cur;

pub(crate) fn fmt_f(v: f64, dec: usize) -> String {
    if v.is_nan() {
        return ".".to_string();
    }
    let abs = v.abs();
    let mut s = format!("{abs:.prec$}", prec = dec + 2);
    if s.ends_with("50") && abs > 0.0 {
        let bits = abs.to_bits();
        let bin_exp = (((bits >> 52) & 0x7ff) as i32) - 1022;
        let dec_exp = (bin_exp * 3) / 10;
        let fmt_dec = (16 - dec_exp).max(0) as usize;
        if fmt_dec > dec + 2 {
            s = format!("{abs:.fmt_dec$}");
        }
    }
    // Round string `s` at `dec` decimal places (half away from zero).
    let dot = s.find('.').unwrap_or(s.len());
    let round_up = if dec == 0 {
        s.as_bytes().get(dot + 1).is_some_and(|&b| b >= b'5')
    } else {
        s.as_bytes().get(dot + 1 + dec).is_some_and(|&b| b >= b'5')
    };
    let mut digits: Vec<u8> = if dec == 0 {
        s.as_bytes()[..dot].to_vec()
    } else {
        s.as_bytes()[..(dot + 1 + dec).min(s.len())].to_vec()
    };
    if round_up {
        let mut carry = true;
        for b in digits.iter_mut().rev() {
            if *b == b'.' {
                continue;
            }
            if *b == b'9' {
                *b = b'0';
            } else {
                *b += 1;
                carry = false;
                break;
            }
        }
        if carry {
            digits.insert(0, b'1');
        }
    }
    let mut out = String::from_utf8(digits).unwrap_or_default();
    let is_zero = out.bytes().all(|b| b == b'0' || b == b'.');
    if let Some(rest) = out.strip_prefix("0.") {
        out = format!(".{rest}");
    }
    if v < 0.0 && !is_zero {
        format!("-{out}")
    } else {
        out
    }
}

fn fmt_pct(pct: f64) -> String {
    format!("{}%", fmt_f(pct, 1))
}

/// Returns true if a `FACTOR` command specifies a `MATRIX` subcommand.
pub fn has_matrix_subcommand(cmd: &Command) -> bool {
    cmd.tokens
        .iter()
        .any(|t| t.word().is_some_and(|w| w.eq_ignore_ascii_case("MATRIX")))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Correlation,
    Covariance,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MatrixKind {
    Corr,
    Cov,
}

struct PrintFlags {
    initial: bool,
    extraction: bool,
    correlation: bool,
    covariance: bool,
    aic: bool,
    kmo: bool,
}

impl Default for PrintFlags {
    fn default() -> Self {
        Self {
            initial: true,
            extraction: true,
            correlation: false,
            covariance: false,
            aic: false,
            kmo: false,
        }
    }
}

pub fn run(rt: &mut Runtime, cmd: &Command) -> Result<()> {
    rt.flush()?;

    let mut matrix_kind = MatrixKind::Corr;
    let mut matrix_file: Option<String> = None;
    let mut analysis_vars: Vec<String> = Vec::new();
    let mut method = Method::Correlation;
    let mut print = PrintFlags::default();
    let mut explicit_print = false;
    let mut n_factors: Option<usize> = None;
    let mut min_eigen: Option<f64> = None;
    let mut sort = false;
    let mut blank = 0.0f64;

    let mut cur = Cur::new(&cmd.tokens);
    while !cur.at_end() {
        cur.match_punct('/');
        let Some(sub) = cur.word() else {
            cur.next();
            continue;
        };
        let sub_up = sub.to_ascii_uppercase();
        match sub_up.as_str() {
            "MATRIX" => {
                cur.match_assign();
                if cur.match_id("IN") {
                    cur.match_assign();
                    if cur.match_punct('(') {
                        let mut depth = 1i32;
                        while !cur.at_end() && depth > 0 {
                            if cur.match_punct(')') {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                                continue;
                            }
                            if cur.match_punct('(') {
                                depth += 1;
                                continue;
                            }
                            if let Some(w) = cur.word() {
                                let wu = w.to_ascii_uppercase();
                                if wu == "COR" || wu == "CORR" {
                                    matrix_kind = MatrixKind::Corr;
                                    cur.match_assign();
                                    if cur.match_punct('*') {
                                        matrix_file = None;
                                    } else if let Some(s) = cur.string() {
                                        matrix_file = Some(s.to_string());
                                    }
                                } else if wu == "COV" {
                                    matrix_kind = MatrixKind::Cov;
                                    cur.match_assign();
                                    if cur.match_punct('*') {
                                        matrix_file = None;
                                    } else if let Some(s) = cur.string() {
                                        matrix_file = Some(s.to_string());
                                    }
                                } else if wu == "FAC" {
                                    cur.match_assign();
                                    cur.next();
                                }
                            } else {
                                cur.next();
                            }
                        }
                    }
                }
            }
            "ANALYSIS" | "VARIABLES" | "VAR" => {
                cur.match_assign();
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.match_punct(',') {
                        continue;
                    }
                    if let Some(w) = cur.word() {
                        analysis_vars.push(w.to_string());
                    } else {
                        cur.next();
                    }
                }
            }
            "METHOD" => {
                cur.match_assign();
                if let Some(w) = cur.word() {
                    let wu = w.to_ascii_uppercase();
                    if wu.starts_with("COV") {
                        method = Method::Covariance;
                    } else {
                        method = Method::Correlation;
                    }
                }
            }
            "PRINT" => {
                cur.match_assign();
                if !explicit_print {
                    explicit_print = true;
                    print = PrintFlags {
                        initial: false,
                        extraction: false,
                        correlation: false,
                        covariance: false,
                        aic: false,
                        kmo: false,
                    };
                }
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.match_punct(',') {
                        continue;
                    }
                    if let Some(w) = cur.word() {
                        match w.to_ascii_uppercase().as_str() {
                            "DEFAULT" => {
                                print.initial = true;
                                print.extraction = true;
                            }
                            "INITIAL" => print.initial = true,
                            "EXTRACTION" => print.extraction = true,
                            "CORRELATION" | "CORR" => print.correlation = true,
                            "COVARIANCE" | "COV" => print.covariance = true,
                            "AIC" => print.aic = true,
                            "KMO" => print.kmo = true,
                            "ALL" => {
                                print.initial = true;
                                print.extraction = true;
                                print.correlation = true;
                                print.covariance = true;
                                print.aic = true;
                                print.kmo = true;
                            }
                            _ => {}
                        }
                    } else {
                        cur.next();
                    }
                }
            }
            "CRITERIA" => {
                cur.match_assign();
                while !cur.at_end() && !cur.peek_punct('/') {
                    if let Some(w) = cur.word() {
                        match w.to_ascii_uppercase().as_str() {
                            "FACTORS" => {
                                if cur.match_punct('(') {
                                    if let Some(n) = cur.number() {
                                        n_factors = Some(n.max(1.0) as usize);
                                    }
                                    cur.match_punct(')');
                                }
                            }
                            "MINEIGEN" => {
                                if cur.match_punct('(') {
                                    if let Some(e) = cur.number() {
                                        min_eigen = Some(e);
                                    }
                                    cur.match_punct(')');
                                }
                            }
                            "DEFAULT" => {
                                n_factors = None;
                                min_eigen = Some(1.0);
                            }
                            _ => {
                                if cur.peek_punct('(') {
                                    let _ = cur.skip_group();
                                }
                            }
                        }
                    } else {
                        cur.next();
                    }
                }
            }
            "FORMAT" => {
                cur.match_assign();
                while !cur.at_end() && !cur.peek_punct('/') {
                    if let Some(w) = cur.word() {
                        match w.to_ascii_uppercase().as_str() {
                            "SORT" => sort = true,
                            "DEFAULT" => {
                                sort = false;
                                blank = 0.0;
                            }
                            "BLANK" if cur.match_punct('(') => {
                                if let Some(b) = cur.number() {
                                    blank = b;
                                }
                                cur.match_punct(')');
                            }
                            _ => {}
                        }
                    } else {
                        cur.next();
                    }
                }
            }
            _ => {
                while !cur.at_end() && !cur.peek_punct('/') {
                    if cur.peek_punct('(') {
                        let _ = cur.skip_group();
                    } else {
                        cur.next();
                    }
                }
            }
        }
    }

    let loaded_ds;
    let ds: &Dataset = if let Some(ref path) = matrix_file {
        loaded_ds = crate::fsio::read_sav(rt.session, path)?;
        &loaded_ds
    } else {
        rt.data()
    };

    // Expand TO ranges in analysis_vars against dataset dictionary.
    let expanded_vars = expand_analysis_vars(ds, &analysis_vars)?;
    let (var_names, raw_mat, n_obs, stddevs) = extract_matrix(ds, matrix_kind, &expanded_vars)?;
    let p = var_names.len();
    if p < 2 {
        return Err(Error::semantic(
            "FACTOR: at least 2 numeric variables are required".to_string(),
        ));
    }

    // Build correlation and/or covariance matrices.
    let (corr_mat, cov_mat) = match matrix_kind {
        MatrixKind::Corr => {
            let cov = if let Some(ref sds) = stddevs {
                let mut c = vec![vec![0.0; p]; p];
                for i in 0..p {
                    for j in 0..p {
                        c[i][j] = raw_mat[i][j] * sds[i] * sds[j];
                    }
                }
                Some(c)
            } else {
                None
            };
            (Some(raw_mat.clone()), cov)
        }
        MatrixKind::Cov => {
            let mut corr = vec![vec![0.0; p]; p];
            for i in 0..p {
                for j in 0..p {
                    let denom = (raw_mat[i][i].abs() * raw_mat[j][j].abs()).sqrt();
                    corr[i][j] = if denom > 0.0 {
                        raw_mat[i][j] / denom
                    } else {
                        0.0
                    };
                }
            }
            (Some(corr), Some(raw_mat.clone()))
        }
    };

    let analysis_raw = match method {
        Method::Correlation => corr_mat.as_ref().unwrap_or(&raw_mat),
        Method::Covariance => cov_mat.as_ref().unwrap_or(&raw_mat),
    };

    // Symmetrize from lower triangle (matching GSL's gsl_eigen_symmv convention).
    let mut sym = vec![vec![0.0; p]; p];
    for i in 0..p {
        for j in 0..=i {
            sym[i][j] = analysis_raw[i][j];
            sym[j][i] = analysis_raw[i][j];
        }
    }

    let dec = rt.default_format.decimals as usize;

    // Compute KMO & Bartlett's Test and Anti-Image Matrices from correlation matrix if requested.
    let (kmo_result, aic_result) = if print.kmo || print.aic {
        if let Some(ref r) = corr_mat {
            let mut r_sym = vec![vec![0.0; p]; p];
            for i in 0..p {
                for j in 0..=i {
                    r_sym[i][j] = r[i][j];
                    r_sym[j][i] = r[i][j];
                }
            }
            if let Some((r_inv, det_r)) = invert_and_det(&r_sym) {
                let mut ai_cov = vec![vec![0.0; p]; p];
                let mut ai_cor = vec![vec![0.0; p]; p];
                let mut sum_r2 = 0.0;
                let mut sum_a2 = 0.0;
                for i in 0..p {
                    for j in 0..p {
                        ai_cov[i][j] = r_inv[i][j] / (r_inv[i][i] * r_inv[j][j]);
                        if i != j {
                            let a = r_inv[i][j] / (r_inv[i][i] * r_inv[j][j]).sqrt();
                            ai_cor[i][j] = a;
                            sum_r2 += r_sym[i][j] * r_sym[i][j];
                            sum_a2 += a * a;
                        }
                    }
                }
                for i in 0..p {
                    let mut ri2 = 0.0;
                    let mut ai2 = 0.0;
                    for j in 0..p {
                        if i != j {
                            ri2 += r_sym[i][j] * r_sym[i][j];
                            ai2 += ai_cor[i][j] * ai_cor[i][j];
                        }
                    }
                    ai_cor[i][i] = if ri2 + ai2 > 0.0 {
                        ri2 / (ri2 + ai2)
                    } else {
                        0.0
                    };
                }
                let kmo = if sum_r2 + sum_a2 > 0.0 {
                    sum_r2 / (sum_r2 + sum_a2)
                } else {
                    0.0
                };
                let n = n_obs.unwrap_or(0.0);
                let df = p * (p - 1) / 2;
                let chi2 = if det_r > 0.0 {
                    -(n - 1.0 - (2.0 * p as f64 + 5.0) / 6.0) * det_r.ln()
                } else {
                    f64::NAN
                };
                let sig = if chi2.is_finite() && chi2 >= 0.0 {
                    chi2_sf(chi2, df as f64)
                } else {
                    f64::NAN
                };
                (Some((kmo, chi2, df, sig)), Some((ai_cov, ai_cor)))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    // 1. KMO and Bartlett's Test
    if print.kmo
        && let Some((kmo, chi2, df, sig)) = kmo_result
    {
        let mut t = Table::new("KMO and Bartlett's Test", Vec::new());
        t.rows.push(vec![
            Cell::Text("Kaiser-Meyer-Olkin Measure of Sampling Adequacy".to_string()),
            Cell::Text(String::new()),
            Cell::Text(fmt_f(kmo, 3)),
        ]);
        t.rows.push(vec![
            Cell::Text("Bartlett's Test of Sphericity".to_string()),
            Cell::Text("Approx. Chi-Square".to_string()),
            Cell::Text(fmt_f(chi2, 3)),
        ]);
        t.rows.push(vec![
            Cell::Text(String::new()),
            Cell::Text("df".to_string()),
            Cell::Text(df.to_string()),
        ]);
        t.rows.push(vec![
            Cell::Text(String::new()),
            Cell::Text("Sig.".to_string()),
            Cell::Text(fmt_f(sig, 3)),
        ]);
        rt.session.emit(OutputItem::Table(t));
    }

    // 2. Correlation Matrix (uses original raw values as PSPP displays them)
    if print.correlation
        && let Some(ref corr) = corr_mat
    {
        let mut t = Table::new("Correlation Matrix", Vec::new());
        t.column_titles.push(String::new());
        t.column_titles.push(String::new());
        for v in &var_names {
            t.column_titles.push(v.clone());
        }
        for (i, v) in var_names.iter().enumerate() {
            let mut row = Vec::with_capacity(p + 2);
            row.push(Cell::Text(if i == 0 {
                "Correlation".to_string()
            } else {
                String::new()
            }));
            row.push(Cell::Text(v.clone()));
            for j in 0..p {
                row.push(Cell::Text(fmt_f(corr[i][j], 3)));
            }
            t.rows.push(row);
        }
        rt.session.emit(OutputItem::Table(t));
    }

    // 3. Covariance Matrix
    if print.covariance
        && let Some(ref cov) = cov_mat
    {
        let mut t = Table::new("Covariance Matrix", Vec::new());
        t.column_titles.push(String::new());
        for v in &var_names {
            t.column_titles.push(v.clone());
        }
        for (i, v) in var_names.iter().enumerate() {
            let mut row = Vec::with_capacity(p + 1);
            row.push(Cell::Text(v.clone()));
            for j in 0..p {
                row.push(Cell::Text(fmt_f(cov[i][j], dec)));
            }
            t.rows.push(row);
        }
        rt.session.emit(OutputItem::Table(t));
    }

    // Initial eigendecomposition (sorted by |eigenvalue| descending, matching GSL).
    let (init_eval, init_evec) = sym_eigen_gsl(&sym);

    // Determine number of extracted components (PSPP factor.c n_extracted_factors rule).
    let n_ext = if let Some(nf) = n_factors {
        nf.min(p)
    } else if let Some(me) = min_eigen {
        let mut k = 0usize;
        for (i, &ev) in init_eval.iter().enumerate() {
            k = i;
            if ev.abs() < me {
                break;
            }
        }
        k
    } else {
        // PSPP default min_eigen = SYSMIS (-DBL_MAX) -> loop ends at p - 1.
        p.saturating_sub(1)
    };
    if n_ext == 0 {
        return Ok(());
    }

    // Initial communalities: sum_k |eval_k| * evec_{ik}^2 (matches PSPP PC path).
    let mut init_comm = vec![0.0; p];
    for i in 0..p {
        let mut s = 0.0;
        for k in 0..p {
            s += init_eval[k].abs() * init_evec[i][k] * init_evec[i][k];
        }
        init_comm[i] = s;
    }

    // Second eigen pass with initial communalities on diagonal (identical to PSPP iterate_factor_matrix).
    let mut r_work = sym.clone();
    for i in 0..p {
        r_work[i][i] = init_comm[i];
    }
    let (ext_eval, ext_evec) = sym_eigen_gsl(&r_work);

    // Component loadings: L[i][k] = ext_evec[i][k] * sqrt(|ext_eval[k]|).
    let mut loadings = vec![vec![0.0; n_ext]; p];
    let mut ext_comm = vec![0.0; p];
    for i in 0..p {
        let mut c = 0.0;
        for k in 0..n_ext {
            let val = ext_evec[i][k] * ext_eval[k].abs().sqrt();
            loadings[i][k] = val;
            c += val * val;
        }
        ext_comm[i] = c;
    }

    // 4. Anti-Image Matrices
    if print.aic
        && let Some((ai_cov, ai_cor)) = aic_result
    {
        let mut t = Table::new("Anti-Image Matrices", Vec::new());
        t.column_titles.push(String::new());
        t.column_titles.push(String::new());
        for v in &var_names {
            t.column_titles.push(v.clone());
        }
        for (i, v) in var_names.iter().enumerate() {
            let mut row = Vec::with_capacity(p + 2);
            row.push(Cell::Text(if i == 0 {
                "Anti-image Covariance".to_string()
            } else {
                String::new()
            }));
            row.push(Cell::Text(v.clone()));
            for j in 0..p {
                row.push(Cell::Text(fmt_f(ai_cov[i][j], dec)));
            }
            t.rows.push(row);
        }
        for (i, v) in var_names.iter().enumerate() {
            let mut row = Vec::with_capacity(p + 2);
            row.push(Cell::Text(if i == 0 {
                "Anti-image Correlation".to_string()
            } else {
                String::new()
            }));
            row.push(Cell::Text(v.clone()));
            for j in 0..p {
                row.push(Cell::Text(fmt_f(ai_cor[i][j], dec)));
            }
            t.rows.push(row);
        }
        rt.session.emit(OutputItem::Table(t));
    }

    // 5. Communalities
    if print.initial || print.extraction {
        let mut t = Table::new("Communalities", Vec::new());
        t.column_titles.push(String::new());
        if print.initial {
            t.column_titles.push("Initial".to_string());
        }
        if print.extraction {
            t.column_titles.push("Extraction".to_string());
        }
        for (i, v) in var_names.iter().enumerate() {
            let mut row = vec![Cell::Text(v.clone())];
            if print.initial {
                row.push(Cell::Text(fmt_f(init_comm[i], dec)));
            }
            if print.extraction {
                row.push(Cell::Text(fmt_f(ext_comm[i], dec)));
            }
            t.rows.push(row);
        }
        rt.session.emit(OutputItem::Table(t));
    }

    // 6. Total Variance Explained
    if print.initial || print.extraction {
        let mut t = Table::new("Total Variance Explained", Vec::new());
        let total_var: f64 = init_eval.iter().sum();
        t.column_titles.push(String::new());
        let mut sub_hdr = vec![Cell::Text(String::new())];
        if print.initial {
            t.column_titles.push("Initial Eigenvalues".to_string());
            t.column_titles.push(String::new());
            t.column_titles.push(String::new());
            sub_hdr.push(Cell::Text("Total".to_string()));
            sub_hdr.push(Cell::Text("% of Variance".to_string()));
            sub_hdr.push(Cell::Text("Cumulative %".to_string()));
        }
        if print.extraction {
            t.column_titles
                .push("Extraction Sums of Squared Loadings".to_string());
            t.column_titles.push(String::new());
            t.column_titles.push(String::new());
            sub_hdr.push(Cell::Text("Total".to_string()));
            sub_hdr.push(Cell::Text("% of Variance".to_string()));
            sub_hdr.push(Cell::Text("Cumulative %".to_string()));
        }
        t.rows.push(sub_hdr);

        let mut init_cum = 0.0;
        let mut ext_cum = 0.0;
        for i in 0..p {
            let mut row = vec![Cell::Text((i + 1).to_string())];
            if print.initial {
                let lam = init_eval[i];
                let pct = if total_var > 0.0 {
                    100.0 * lam / total_var
                } else {
                    0.0
                };
                init_cum += pct;
                row.push(Cell::Text(fmt_f(lam, dec)));
                row.push(Cell::Text(fmt_pct(pct)));
                row.push(Cell::Text(fmt_pct(init_cum)));
            }
            if print.extraction {
                if i < n_ext {
                    let lam = init_eval[i];
                    let pct = if total_var > 0.0 {
                        100.0 * lam / total_var
                    } else {
                        0.0
                    };
                    ext_cum += pct;
                    row.push(Cell::Text(fmt_f(lam, dec)));
                    row.push(Cell::Text(fmt_pct(pct)));
                    row.push(Cell::Text(fmt_pct(ext_cum)));
                } else {
                    row.push(Cell::Text(String::new()));
                    row.push(Cell::Text(String::new()));
                    row.push(Cell::Text(String::new()));
                }
            }
            t.rows.push(row);
        }
        rt.session.emit(OutputItem::Table(t));
    }

    // 7. Component Matrix
    {
        let mut t = Table::new("Component Matrix", Vec::new());
        t.column_titles.push(String::new());
        t.column_titles.push("Component".to_string());
        for _ in 1..n_ext {
            t.column_titles.push(String::new());
        }
        let mut sub_hdr = vec![Cell::Text(String::new())];
        for k in 1..=n_ext {
            sub_hdr.push(Cell::Text(k.to_string()));
        }
        t.rows.push(sub_hdr);

        let perm = if sort {
            sort_matrix_indirect(&loadings)
        } else {
            (0..p).collect()
        };

        for &ri in &perm {
            let mut row = vec![Cell::Text(var_names[ri].clone())];
            for k in 0..n_ext {
                let x = loadings[ri][k];
                if x.abs() < blank {
                    row.push(Cell::Text(String::new()));
                } else {
                    row.push(Cell::Text(fmt_f(x, dec)));
                }
            }
            t.rows.push(row);
        }
        rt.session.emit(OutputItem::Table(t));
    }

    Ok(())
}

fn expand_analysis_vars(ds: &Dataset, raw: &[String]) -> Result<Vec<String>> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        if i + 2 < raw.len() && raw[i + 1].eq_ignore_ascii_case("TO") {
            let s = ds
                .dict
                .by_name(&raw[i])
                .ok_or_else(|| Error::semantic(format!("unknown variable {}", raw[i])))?;
            let e = ds
                .dict
                .by_name(&raw[i + 2])
                .ok_or_else(|| Error::semantic(format!("unknown variable {}", raw[i + 2])))?;
            let (lo, hi) = if s <= e { (s, e) } else { (e, s) };
            for idx in lo..=hi {
                out.push(ds.dict.vars[idx].name.clone());
            }
            i += 3;
        } else {
            let idx = ds
                .dict
                .by_name(&raw[i])
                .ok_or_else(|| Error::semantic(format!("unknown variable {}", raw[i])))?;
            out.push(ds.dict.vars[idx].name.clone());
            i += 1;
        }
    }
    Ok(out)
}

#[allow(clippy::type_complexity)]
fn extract_matrix(
    ds: &Dataset,
    kind: MatrixKind,
    requested: &[String],
) -> Result<(Vec<String>, Vec<Vec<f64>>, Option<f64>, Option<Vec<f64>>)> {
    let rowtype_idx = ds
        .dict
        .by_name("ROWTYPE_")
        .ok_or_else(|| Error::semantic("matrix dataset missing ROWTYPE_".to_string()))?;
    let varname_idx = ds.dict.by_name("VARNAME_");

    // Matrix continuous variables are all numeric columns after VARNAME_ (or ROWTYPE_).
    let start_col = varname_idx.map(|v| v + 1).unwrap_or(rowtype_idx + 1);
    let mut all_cols: Vec<(usize, String)> = Vec::new();
    for idx in start_col..ds.dict.vars.len() {
        if ds.dict.vars[idx].is_numeric() {
            all_cols.push((idx, ds.dict.vars[idx].name.clone()));
        }
    }

    let wanted_names: Vec<String> = if requested.is_empty() {
        all_cols.iter().map(|(_, n)| n.clone()).collect()
    } else {
        requested.to_vec()
    };

    let wanted_cols: Vec<usize> = wanted_names
        .iter()
        .map(|name| {
            ds.dict
                .by_name(name)
                .ok_or_else(|| Error::semantic(format!("unknown variable {name}")))
        })
        .collect::<Result<Vec<_>>>()?;

    let p = wanted_names.len();
    let mut mat = vec![vec![f64::NAN; p]; p];
    let mut n_obs: Option<f64> = None;
    let mut stddevs: Option<Vec<f64>> = None;

    let target_tag = match kind {
        MatrixKind::Corr => "CORR",
        MatrixKind::Cov => "COV",
    };

    let n_cases = ds.n_cases();
    let mut row_pos = 0usize;
    for case in 0..n_cases {
        let rtype = match ds.value(rowtype_idx, case) {
            Some(Value::Str(s)) => s.trim().to_ascii_uppercase(),
            _ => continue,
        };
        if rtype == "N" || rtype == "N_VECTOR" {
            let mut sum = 0.0;
            let mut cnt = 0usize;
            for &cidx in &wanted_cols {
                if let Some(Value::Num(x)) = ds.value(cidx, case)
                    && x.is_finite()
                {
                    sum += x;
                    cnt += 1;
                }
            }
            if cnt > 0 {
                n_obs = Some(sum / cnt as f64);
            }
        } else if rtype == "STDDEV" || rtype == "SD" {
            let mut sds = Vec::with_capacity(p);
            for &cidx in &wanted_cols {
                let v = match ds.value(cidx, case) {
                    Some(Value::Num(x)) => x,
                    _ => f64::NAN,
                };
                sds.push(v);
            }
            stddevs = Some(sds);
        } else if rtype == target_tag {
            let vname = varname_idx.and_then(|vi| match ds.value(vi, case) {
                Some(Value::Str(s)) => Some(s.trim().to_string()),
                _ => None,
            });
            let target_row = if let Some(ref vn) = vname {
                wanted_names.iter().position(|w| w.eq_ignore_ascii_case(vn))
            } else if row_pos < p {
                let r = row_pos;
                row_pos += 1;
                Some(r)
            } else {
                None
            };
            if let Some(ri) = target_row {
                for (ci, &cidx) in wanted_cols.iter().enumerate() {
                    if let Some(Value::Num(x)) = ds.value(cidx, case) {
                        mat[ri][ci] = x;
                    }
                }
            }
        }
    }

    // Fill any missing half by symmetry.
    for i in 0..p {
        for j in 0..p {
            if mat[i][j].is_nan() && !mat[j][i].is_nan() {
                mat[i][j] = mat[j][i];
            }
        }
    }

    Ok((wanted_names, mat, n_obs, stddevs))
}

/// PSPP's `sort_matrix_indirect`: groups rows by largest-magnitude component column,
/// descending within each column.
fn sort_matrix_indirect(loadings: &[Vec<f64>]) -> Vec<usize> {
    let n = loadings.len();
    let m = loadings.first().map(|r| r.len()).unwrap_or(0);
    let mut mat: Vec<Vec<f64>> = loadings
        .iter()
        .map(|row| row.iter().map(|v| v.abs()).collect())
        .collect();
    let mut perm: Vec<usize> = (0..n).collect();
    let mut col = 0usize;
    let mut row_n = 0usize;
    while col < m && row_n < n {
        // Indices of all rows sorted ascending by mat[r][col] (stable),
        // matching gsl_sort_vector_index.
        let mut p: Vec<usize> = (0..n).collect();
        p.sort_by(|&a, &b| {
            mat[a][col]
                .partial_cmp(&mat[b][col])
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut taken = 0usize;
        for idx_rev in 0..n {
            let r = p[n - 1 - idx_rev];
            let mut max_j = 0usize;
            let mut max_v = f64::NEG_INFINITY;
            for (j, &val) in mat[r].iter().enumerate() {
                if val > max_v {
                    max_v = val;
                    max_j = j;
                }
            }
            if max_j > col {
                break;
            }
            for j in (col + 1)..m {
                mat[r][j] = -f64::MAX;
            }
            taken += 1;
        }
        // Apply perm_shift_apply(perm, p, row_n):
        // Place the reversed order of p[..n] starting at offset row_n, skipping already-placed entries.
        let mut next_perm = Vec::with_capacity(n);
        next_perm.extend_from_slice(&perm[..row_n]);
        for &r in p.iter().rev() {
            if !next_perm.contains(&r) {
                next_perm.push(r);
            }
        }
        perm = next_perm;
        // Wait: count only newly placed rows whose max_j == col
        // PSPP's perm_shift_apply simply overwrites perm[row_n..] with reversed p filtered or shifted.
        // Note: rows already placed in perm[..row_n] had their mat[r][col] set to -f64::MAX in earlier cols,
        // so they naturally sit at the bottom of `p` (and are skipped by `!next_perm.contains`).
        // Therefore `taken` equals the exact count of rows whose max was at `col`!
        row_n = (row_n + taken).min(n);
        col += 1;
    }
    perm
}

/// Symmetric eigendecomposition matching GSL's `gsl_eigen_symmv` + `GSL_EIGEN_SORT_ABS_DESC`:
/// Householder tridiagonalization (`symmtd_decomp` + `symmtd_unpack`) followed by
/// implicit symmetric QR with Wilkinson shift (`qrstep`).
fn sym_eigen_gsl(a: &[Vec<f64>]) -> (Vec<f64>, Vec<Vec<f64>>) {
    let n = a.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    if n == 1 {
        return (vec![a[0][0]], vec![vec![1.0]]);
    }

    // 1. Householder tridiagonalization matching gsl_linalg_symmtd_decomp
    let mut work = a.to_vec();
    let mut tau = vec![0.0; n - 1];
    for i in 0..(n - 2) {
        let m = n - i - 1;
        // Compute Householder vector for work[i+1..n][i]
        let mut xnorm2 = 0.0;
        for r in (i + 2)..n {
            xnorm2 += work[r][i] * work[r][i];
        }
        let xnorm = xnorm2.sqrt();
        let alpha = work[i + 1][i];
        let t = if xnorm == 0.0 {
            0.0
        } else {
            let beta = -alpha.signum() * (alpha * alpha + xnorm2).sqrt();
            let t = (beta - alpha) / beta;
            let scale = 1.0 / (alpha - beta);
            for r in (i + 2)..n {
                work[r][i] *= scale;
            }
            work[i + 1][i] = beta;
            t
        };
        tau[i] = t;
        if t != 0.0 {
            // v[0] = 1, v[k] = work[i + 1 + k][i] for k = 1..m
            let mut v = vec![0.0; m];
            v[0] = 1.0;
            for k in 1..m {
                v[k] = work[i + 1 + k][i];
            }
            // x = tau * A_sub * v (using lower triangle of A_sub)
            let mut x = vec![0.0; m];
            for r in 0..m {
                let mut sum = 0.0;
                for c in 0..m {
                    let a_rc = if r >= c {
                        work[i + 1 + r][i + 1 + c]
                    } else {
                        work[i + 1 + c][i + 1 + r]
                    };
                    sum += a_rc * v[c];
                }
                x[r] = t * sum;
            }
            let dot: f64 = v.iter().zip(x.iter()).map(|(a, b)| a * b).sum();
            let c_scale = -0.5 * t * dot;
            for r in 0..m {
                x[r] += c_scale * v[r];
            }
            // Symmetric rank-2 update of lower triangle of A_sub: A -= v*x^T + x*v^T
            for r in 0..m {
                for c in 0..=r {
                    work[i + 1 + r][i + 1 + c] -= v[r] * x[c] + x[r] * v[c];
                }
            }
        }
    }

    let mut d = vec![0.0; n];
    let mut sd = vec![0.0; n - 1];
    for i in 0..n {
        d[i] = work[i][i];
    }
    for i in 0..(n - 1) {
        sd[i] = work[i + 1][i];
    }

    // 2. Unpack orthogonal matrix Q matching gsl_linalg_symmtd_unpack
    let mut q = vec![vec![0.0; n]; n];
    for i in 0..n {
        q[i][i] = 1.0;
    }
    for i in (0..(n - 2)).rev() {
        let t = tau[i];
        if t == 0.0 {
            continue;
        }
        let m = n - i - 1;
        let mut v = vec![0.0; m];
        v[0] = 1.0;
        for k in 1..m {
            v[k] = work[i + 1 + k][i];
        }
        // Apply H = I - tau * v * v^T from the left to Q[i+1..n, i+1..n]
        for col in (i + 1)..n {
            let mut dot = 0.0;
            for k in 0..m {
                dot += v[k] * q[i + 1 + k][col];
            }
            let factor = t * dot;
            for k in 0..m {
                q[i + 1 + k][col] -= factor * v[k];
            }
        }
    }

    // 3. Implicit symmetric QR with Wilkinson shift (matching GSL's qrstep)
    let eps = f64::EPSILON;
    let mut b = n - 1;
    let mut iter = 0usize;
    let max_iter = 60 * n;
    while b > 0 && iter < max_iter {
        iter += 1;
        // Chop small subdiagonal elements (GSL chop_small_elements)
        for i in 0..b {
            if sd[i].abs() <= eps * (d[i].abs() + d[i + 1].abs()) {
                sd[i] = 0.0;
            }
        }
        if sd[b - 1] == 0.0 {
            b -= 1;
            continue;
        }
        // Find start a of unreduced block ending at b
        let mut a_idx = b - 1;
        while a_idx > 0 && sd[a_idx - 1] != 0.0 {
            a_idx -= 1;
        }

        // Trailing 2x2 Wilkinson shift (GSL trailing_eigenvalue)
        let ta = d[b - 1];
        let tb = d[b];
        let tab = sd[b - 1];
        let dt = (ta - tb) / 2.0;
        let mu = if dt > 0.0 {
            tb - tab * (tab / (dt + dt.hypot(tab)))
        } else if dt == 0.0 {
            tb - tab.abs()
        } else {
            tb + tab * (tab / (-dt + dt.hypot(tab)))
        };

        let mut x = d[a_idx] - mu;
        let mut z = sd[a_idx];
        for k in a_idx..b {
            let (c, s) = create_givens(x, z);
            // Apply Givens rotation to tridiagonal matrix
            if k > a_idx {
                sd[k - 1] = c * x - s * z;
            }
            let dk = d[k];
            let dk1 = d[k + 1];
            let ek = sd[k];
            let ak = c * c * dk + s * s * dk1 - 2.0 * s * c * ek;
            let ak1 = s * s * dk + c * c * dk1 + 2.0 * s * c * ek;
            let bk = s * c * (dk - dk1) + (c * c - s * s) * ek;
            d[k] = ak;
            d[k + 1] = ak1;
            sd[k] = bk;
            if k < b - 1 {
                let ek1 = sd[k + 1];
                x = bk;
                z = -s * ek1;
                sd[k + 1] = c * ek1;
            }
            // Accumulate eigenvectors: Q[:, k..k+2] = Q[:, k..k+2] * G^T
            for r in 0..n {
                let qk = q[r][k];
                let qk1 = q[r][k + 1];
                q[r][k] = c * qk - s * qk1;
                q[r][k + 1] = s * qk + c * qk1;
            }
        }
    }

    // 4. Sort by |eigenvalue| descending (GSL_EIGEN_SORT_ABS_DESC)
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&i, &j| {
        d[j].abs()
            .partial_cmp(&d[i].abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let evals: Vec<f64> = order.iter().map(|&i| d[i]).collect();
    let mut evecs = vec![vec![0.0; n]; n];
    for (new_c, &old_c) in order.iter().enumerate() {
        for r in 0..n {
            evecs[r][new_c] = q[r][old_c];
        }
    }
    (evals, evecs)
}

/// Givens rotation `(c, s)` matching GSL's `create_givens(a, b)` such that
/// `[c -s; s c] * [a; b] = [r; 0]`.
fn create_givens(a: f64, b: f64) -> (f64, f64) {
    if b == 0.0 {
        (1.0, 0.0)
    } else if b.abs() > a.abs() {
        let t = -a / b;
        let s = 1.0 / (1.0 + t * t).sqrt();
        (s * t, s)
    } else {
        let t = -b / a;
        let c = 1.0 / (1.0 + t * t).sqrt();
        (c, c * t)
    }
}

/// Gauss-Jordan matrix inverse + determinant with partial pivoting.
fn invert_and_det(a: &[Vec<f64>]) -> Option<(Vec<Vec<f64>>, f64)> {
    let n = a.len();
    let mut aug = vec![vec![0.0; 2 * n]; n];
    for i in 0..n {
        for j in 0..n {
            aug[i][j] = a[i][j];
        }
        aug[i][n + i] = 1.0;
    }
    let mut det = 1.0;
    for col in 0..n {
        let mut piv = col;
        let mut best = aug[col][col].abs();
        for r in (col + 1)..n {
            if aug[r][col].abs() > best {
                best = aug[r][col].abs();
                piv = r;
            }
        }
        if best < 1e-15 {
            return None;
        }
        if piv != col {
            aug.swap(piv, col);
            det = -det;
        }
        let diag = aug[col][col];
        det *= diag;
        for c in 0..(2 * n) {
            aug[col][c] /= diag;
        }
        for r in 0..n {
            if r != col {
                let f = aug[r][col];
                if f != 0.0 {
                    for c in 0..(2 * n) {
                        aug[r][c] -= f * aug[col][c];
                    }
                }
            }
        }
    }
    let inv = aug.into_iter().map(|row| row[n..].to_vec()).collect();
    Some((inv, det))
}

/// Upper tail probability `P(Chi2_df >= x)` via regularized upper incomplete gamma `Q(df/2, x/2)`.
pub(crate) fn chi2_sf(x: f64, df: f64) -> f64 {
    if x <= 0.0 {
        return 1.0;
    }
    if df <= 0.0 {
        return f64::NAN;
    }
    gamma_q(0.5 * df, 0.5 * x)
}

fn gamma_q(a: f64, x: f64) -> f64 {
    if x < a + 1.0 {
        // Series representation for P(a, x), return 1 - P
        let mut sum = 1.0 / a;
        let mut term = sum;
        let mut ap = a;
        for _ in 0..200 {
            ap += 1.0;
            term *= x / ap;
            sum += term;
            if term.abs() < sum.abs() * 1e-14 {
                break;
            }
        }
        let p = sum * (-x + a * x.ln() - ln_gamma(a)).exp();
        (1.0 - p).clamp(0.0, 1.0)
    } else {
        // Lentz continued fraction for Q(a, x)
        let mut b = x + 1.0 - a;
        let mut c = 1.0 / 1e-30;
        let mut d = 1.0 / b;
        let mut h = d;
        for i in 1..=200 {
            let an = -(i as f64) * (i as f64 - a);
            b += 2.0;
            d = an * d + b;
            if d.abs() < 1e-30 {
                d = 1e-30;
            }
            c = b + an / c;
            if c.abs() < 1e-30 {
                c = 1e-30;
            }
            d = 1.0 / d;
            let del = d * c;
            h *= del;
            if (del - 1.0).abs() < 1e-14 {
                break;
            }
        }
        ((-x + a * x.ln() - ln_gamma(a)).exp() * h).clamp(0.0, 1.0)
    }
}

fn ln_gamma(z: f64) -> f64 {
    // Lanczos approximation (g=7, n=9)
    const COEFFS: [f64; 9] = [
        0.9999999999998099,
        676.5203681218851,
        -1259.1392167224028,
        771.3234287776531,
        -176.6150291621406,
        12.507343278686905,
        -0.13857109526572012,
        9.984369578019572e-6,
        1.5056327351493116e-7,
    ];
    let z = z - 1.0;
    let mut x = COEFFS[0];
    for (i, &c) in COEFFS.iter().enumerate().skip(1) {
        x += c / (z + i as f64);
    }
    let t = z + 7.5;
    0.5 * (2.0 * std::f64::consts::PI).ln() + (z + 0.5) * t.ln() - t + x.ln()
}
