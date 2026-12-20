//! Measures of association for one two-way table: Kendall's tau-b and tau-c,
//! Gamma, Somers' d, Spearman/Pearson correlation, Lambda, Goodman and
//! Kruskal tau, the Uncertainty Coefficient and Eta, per the SPSS/PSPP
//! CROSSTABS algorithms. Shared by the two-way and layered CROSSTABS paths.

#![allow(clippy::needless_range_loop)]

use crate::dist::{norm_sf, t_two_tail};

/// Ordinal measures of one table (PSPP `crosstabs.c` / SPSS Algorithms).
pub struct OrdinalStats {
    pub btau_v: f64,
    pub btau_ase: f64,
    pub btau_t: f64,
    pub ctau_v: f64,
    pub ctau_ase: f64,
    pub ctau_t: f64,
    pub gamma_v: f64,
    pub gamma_ase: f64,
    pub gamma_t: f64,
    pub somers_v: [f64; 3],
    pub somers_ase: [f64; 3],
    pub somers_t: [f64; 3],
}

pub fn calc_ordinal(
    mat: &[Vec<f64>],
    row_tot: &[f64],
    col_tot: &[f64],
    total: f64,
) -> OrdinalStats {
    let nr = row_tot.len();
    let nc = col_tot.len();
    let q = nr.min(nc) as f64;
    let dr = total * total - row_tot.iter().map(|r| r * r).sum::<f64>();
    let dc = total * total - col_tot.iter().map(|c| c * c).sum::<f64>();

    let mut cum = vec![vec![0.0; nc]; nr];
    for c in 0..nc {
        let mut ct = 0.0;
        for r in 0..nr {
            ct += mat[r][c];
            cum[r][c] = ct;
        }
    }

    let mut p = 0.0;
    let mut q_cnt = 0.0;
    for i in 0..nr {
        let mut cij: f64 = (1..nc).map(|j| col_tot[j] - cum[i][j]).sum();
        let mut dij: f64 = if i > 0 {
            (1..nc).map(|j| cum[i - 1][j]).sum()
        } else {
            0.0
        };
        for j in 0..nc {
            let fij = mat[i][j];
            p += fij * cij;
            q_cnt += fij * dij;
            if j + 1 >= nc {
                break;
            }
            cij -= col_tot[j + 1] - cum[i][j + 1];
            dij += col_tot[j] - cum[i][j];
            if i > 0 {
                cij += cum[i - 1][j];
                dij -= cum[i - 1][j + 1];
            }
        }
    }

    let btau_v = (p - q_cnt) / (dr * dc).sqrt();
    let ctau_v = (q * (p - q_cnt)) / (total * total * (q - 1.0));
    let gamma_v = (p - q_cnt) / (p + q_cnt);

    let mut btau_cum = 0.0;
    let mut ctau_cum = 0.0;
    let mut gamma_cum = 0.0;
    let mut d_yx_cum = 0.0;
    let mut d_xy_cum = 0.0;
    for i in 0..nr {
        let mut cij: f64 = (1..nc).map(|j| col_tot[j] - cum[i][j]).sum();
        let mut dij: f64 = if i > 0 {
            (1..nc).map(|j| cum[i - 1][j]).sum()
        } else {
            0.0
        };
        for j in 0..nc {
            let fij = mat[i][j];
            let t_bt =
                2.0 * (dr * dc).sqrt() * (cij - dij) + btau_v * (row_tot[i] * dc + col_tot[j] * dr);
            btau_cum += fij * t_bt * t_bt;
            ctau_cum += fij * (cij - dij) * (cij - dij);
            let t_g = q_cnt * cij - p * dij;
            gamma_cum += fij * t_g * t_g;
            let t_yx = dr * (cij - dij) - (p - q_cnt) * (total - row_tot[i]);
            let t_xy = dc * (dij - cij) - (q_cnt - p) * (total - col_tot[j]);
            d_yx_cum += fij * t_yx * t_yx;
            d_xy_cum += fij * t_xy * t_xy;
            if j + 1 >= nc {
                break;
            }
            cij -= col_tot[j + 1] - cum[i][j + 1];
            dij += col_tot[j] - cum[i][j];
            if i > 0 {
                cij += cum[i - 1][j];
                dij -= cum[i - 1][j + 1];
            }
        }
    }

    let ctau_base = (ctau_cum - (p - q_cnt) * (p - q_cnt) / total).max(0.0);
    let btau_var = ((btau_cum
        - total * (total * (p - q_cnt) / (dr * dc).sqrt() * (dr + dc)).powi(2))
        / (dr * dc).powi(2))
    .max(0.0);
    let btau_ase = btau_var.sqrt();
    let btau_t = btau_v / (2.0 * (ctau_base / (dr * dc)).sqrt());
    let ctau_ase = (2.0 * q / ((q - 1.0) * total * total)) * ctau_base.sqrt();
    let ctau_t = ctau_v / ctau_ase;
    let gamma_ase = (4.0 / ((p + q_cnt) * (p + q_cnt))) * gamma_cum.max(0.0).sqrt();
    let gamma_t = gamma_v / ((2.0 / (p + q_cnt)) * ctau_base.sqrt());

    let somers_v = [
        (p - q_cnt) / (0.5 * (dc + dr)),
        (p - q_cnt) / dc,
        (p - q_cnt) / dr,
    ];
    let somers_ase = [
        f64::NAN,
        2.0 / (dc * dc) * d_xy_cum.max(0.0).sqrt(),
        2.0 / (dr * dr) * d_yx_cum.max(0.0).sqrt(),
    ];
    let somers_t = [
        somers_v[0] / (4.0 / (dc + dr) * ctau_base.sqrt()),
        somers_v[1] / (2.0 / dc * ctau_base.sqrt()),
        somers_v[2] / (2.0 / dr * ctau_base.sqrt()),
    ];

    OrdinalStats {
        btau_v,
        btau_ase,
        btau_t,
        ctau_v,
        ctau_ase,
        ctau_t,
        gamma_v,
        gamma_ase,
        gamma_t,
        somers_v,
        somers_ase,
        somers_t,
    }
}

pub fn calc_r(
    mat: &[Vec<f64>],
    row_tot: &[f64],
    col_tot: &[f64],
    total: f64,
    xv: &[f64],
    yv: &[f64],
) -> (f64, f64, f64, f64) {
    let nr = xv.len();
    let nc = yv.len();
    let mut sum_xy = 0.0;
    for i in 0..nr {
        for j in 0..nc {
            sum_xy += mat[i][j] * xv[i] * yv[j];
        }
    }
    let sum_x: f64 = (0..nr).map(|i| xv[i] * row_tot[i]).sum();
    let sum_x2: f64 = (0..nr).map(|i| xv[i] * xv[i] * row_tot[i]).sum();
    let sum_y: f64 = (0..nc).map(|j| yv[j] * col_tot[j]).sum();
    let sum_y2: f64 = (0..nc).map(|j| yv[j] * yv[j] * col_tot[j]).sum();
    let xbar = sum_x / total;
    let ybar = sum_y / total;
    let s = sum_xy - sum_x * sum_y / total;
    let sx = sum_x2 - sum_x * sum_x / total;
    let sy = sum_y2 - sum_y * sum_y / total;
    let t_den = (sx * sy).sqrt();
    let r = s / t_den;
    let t_val = r / (1.0 - r * r).max(0.0).sqrt() * (total - 2.0).sqrt();
    let sig = if total > 2.0 && t_val.is_infinite() {
        // |r| = 1: the t statistic is infinite and the p-value is 0 (PSPP .000).
        0.0
    } else if total > 2.0 {
        t_two_tail(t_val, total - 2.0)
    } else {
        f64::NAN
    };

    let mut acc = 0.0;
    for i in 0..nr {
        for j in 0..nc {
            let xr = xv[i] - xbar;
            let yr = yv[j] - ybar;
            let tmp = t_den * xr * yr - (s / (2.0 * t_den)) * (xr * xr * sy + yr * yr * sx);
            acc += mat[i][j] * tmp * tmp;
        }
    }
    let ase = acc.max(0.0).sqrt() / (t_den * t_den);
    (r, ase, t_val, sig)
}

/// Directional measures of one table.
pub struct DirStats {
    pub lam_v: [Option<f64>; 3],
    pub lam_ase: [Option<f64>; 3],
    pub lam_t: [Option<f64>; 3],
    pub lam_sig: [Option<f64>; 3],
    pub gk_tau_r: Option<f64>,
    pub gk_tau_c: Option<f64>,
    pub uc_v: [Option<f64>; 3],
    pub uc_ase: [Option<f64>; 3],
    pub uc_t: [Option<f64>; 3],
    pub eta_r: Option<f64>,
    pub eta_c: Option<f64>,
}

pub fn calc_directional(
    mat: &[Vec<f64>],
    row_tot: &[f64],
    col_tot: &[f64],
    total: f64,
    xv: &[f64],
    yv: &[f64],
) -> DirStats {
    let nr = row_tot.len();
    let nc = col_tot.len();

    let mut fim = vec![0.0; nr];
    let mut fim_idx = vec![0usize; nr];
    for i in 0..nr {
        let mut mx = mat[i][0];
        let mut idx = 0;
        for j in 1..nc {
            if mat[i][j] > mx {
                mx = mat[i][j];
                idx = j;
            }
        }
        fim[i] = mx;
        fim_idx[i] = idx;
    }
    let sum_fim: f64 = fim.iter().sum();

    let mut fmj = vec![0.0; nc];
    let mut fmj_idx = vec![0usize; nc];
    for j in 0..nc {
        let mut mx = mat[0][j];
        let mut idx = 0;
        for i in 1..nr {
            if mat[i][j] > mx {
                mx = mat[i][j];
                idx = i;
            }
        }
        fmj[j] = mx;
        fmj_idx[j] = idx;
    }
    let sum_fmj: f64 = fmj.iter().sum();

    let mut rm = row_tot[0];
    let mut rm_idx = 0;
    for i in 1..nr {
        if row_tot[i] > rm {
            rm = row_tot[i];
            rm_idx = i;
        }
    }
    let mut cm = col_tot[0];
    let mut cm_idx = 0;
    for j in 1..nc {
        if col_tot[j] > cm {
            cm = col_tot[j];
            cm_idx = j;
        }
    }

    let lv0 = (sum_fim + sum_fmj - cm - rm) / (2.0 * total - rm - cm);
    let lv1 = (sum_fmj - rm) / (total - rm);
    let lv2 = (sum_fim - cm) / (total - cm);

    let acc2_ase1: f64 = (0..nr)
        .filter(|&i| cm_idx == fim_idx[i])
        .map(|i| fim[i])
        .sum();
    let lase2 = ((total - sum_fim) * (sum_fim + cm - 2.0 * acc2_ase1) / (total - cm).powi(3))
        .max(0.0)
        .sqrt();
    let acc2_ase0: f64 = (0..nr)
        .filter(|&i| cm_idx != fim_idx[i])
        .map(|i| mat[i][fim_idx[i]] + mat[i][cm_idx])
        .sum();
    let lt2 = lv2 / ((acc2_ase0 - (sum_fim - cm).powi(2) / total).max(0.0).sqrt() / (total - cm));

    let acc1_ase1: f64 = (0..nc)
        .filter(|&j| rm_idx == fmj_idx[j])
        .map(|j| fmj[j])
        .sum();
    let lase1 = ((total - sum_fmj) * (sum_fmj + rm - 2.0 * acc1_ase1) / (total - rm).powi(3))
        .max(0.0)
        .sqrt();
    let acc1_ase0: f64 = (0..nc)
        .filter(|&j| rm_idx != fmj_idx[j])
        .map(|j| mat[fmj_idx[j]][j] + mat[rm_idx][j])
        .sum();
    let lt1 = lv1 / ((acc1_ase0 - (sum_fmj - rm).powi(2) / total).max(0.0).sqrt() / (total - rm));

    let mut acc0 = 0.0;
    let mut acc1 = 0.0;
    for i in 0..nr {
        for j in 0..nc {
            let t0 = (fmj_idx[j] == i) as i32 as f64 + (fim_idx[i] == j) as i32 as f64;
            let t1 = (i == rm_idx) as i32 as f64 + (j == cm_idx) as i32 as f64;
            acc0 += mat[i][j] * (t0 - t1).powi(2);
            acc1 += mat[i][j] * (t0 + (lv0 - 1.0) * t1).powi(2);
        }
    }
    let lase0 = (acc1 - 4.0 * total * lv0 * lv0).max(0.0).sqrt() / (2.0 * total - rm - cm);
    let lt0 = lv0
        / ((acc0 - (sum_fim + sum_fmj - cm - rm).powi(2) / total)
            .max(0.0)
            .sqrt()
            / (2.0 * total - rm - cm));

    let lsig = [
        Some(2.0 * norm_sf(lt0)),
        Some(2.0 * norm_sf(lt1)),
        Some(2.0 * norm_sf(lt2)),
    ];

    // Goodman & Kruskal tau
    let mut sum_fij2_ri = 0.0;
    let mut sum_fij2_ci = 0.0;
    for i in 0..nr {
        for j in 0..nc {
            let t = mat[i][j] * mat[i][j];
            sum_fij2_ri += t / row_tot[i];
            sum_fij2_ci += t / col_tot[j];
        }
    }
    let sum_ri2: f64 = row_tot.iter().map(|r| r * r).sum();
    let sum_cj2: f64 = col_tot.iter().map(|c| c * c).sum();
    let gk_tau_r = Some((total * sum_fij2_ci - sum_ri2) / (total * total - sum_ri2));
    let gk_tau_c = Some((total * sum_fij2_ri - sum_cj2) / (total * total - sum_cj2));

    // Uncertainty Coefficient
    let ux: f64 = row_tot
        .iter()
        .filter(|&&r| r > 0.0)
        .map(|&r| -(r / total) * (r / total).ln())
        .sum();
    let uy: f64 = col_tot
        .iter()
        .filter(|&&c| c > 0.0)
        .map(|&c| -(c / total) * (c / total).ln())
        .sum();
    let mut uxy = 0.0;
    let mut p_uc = 0.0;
    let mut ase1_yx = 0.0;
    let mut ase1_xy = 0.0;
    let mut ase1_sym = 0.0;
    for i in 0..nr {
        for j in 0..nc {
            let e = mat[i][j];
            if e <= 0.0 {
                continue;
            }
            p_uc += e * ((col_tot[j] * row_tot[i]) / (total * e)).ln().powi(2);
            uxy -= (e / total) * (e / total).ln();
        }
    }
    for i in 0..nr {
        for j in 0..nc {
            let e = mat[i][j];
            if e <= 0.0 {
                continue;
            }
            ase1_yx +=
                e * (uy * (e / row_tot[i]).ln() + (ux - uxy) * (col_tot[j] / total).ln()).powi(2);
            ase1_xy +=
                e * (ux * (e / col_tot[j]).ln() + (uy - uxy) * (row_tot[i] / total).ln()).powi(2);
            ase1_sym += e
                * (uxy * ((row_tot[i] * col_tot[j]) / (total * total)).ln()
                    - (ux + uy) * (e / total).ln())
                .powi(2);
        }
    }
    let ucv0 = 2.0 * (ux + uy - uxy) / (ux + uy);
    let ucase0 = (2.0 / (total * (ux + uy).powi(2))) * ase1_sym.max(0.0).sqrt();
    let ucv1 = (ux + uy - uxy) / ux;
    let ucase1 = ase1_xy.max(0.0).sqrt() / (total * ux * ux);
    let uct1 = ucv1 / ((p_uc - total * (ux + uy - uxy).powi(2)).max(0.0).sqrt() / (total * ux));
    let ucv2 = (ux + uy - uxy) / uy;
    let ucase2 = ase1_yx.max(0.0).sqrt() / (total * uy * uy);
    let uct2 = ucv2 / ((p_uc - total * (ux + uy - uxy).powi(2)).max(0.0).sqrt() / (total * uy));

    // Eta
    let sum_x: f64 = (0..nr).map(|i| xv[i] * row_tot[i]).sum();
    let sum_x2: f64 = (0..nr).map(|i| xv[i] * xv[i] * row_tot[i]).sum();
    let sx = sum_x2 - sum_x * sum_x / total;
    let mut sxw = 0.0;
    for j in 0..nc {
        let mut csum = 0.0;
        for i in 0..nr {
            sxw += xv[i] * xv[i] * mat[i][j];
            csum += xv[i] * mat[i][j];
        }
        sxw -= csum * csum / col_tot[j];
    }
    let eta_r = Some((1.0 - sxw / sx).max(0.0).sqrt());

    let sum_y: f64 = (0..nc).map(|j| yv[j] * col_tot[j]).sum();
    let sum_y2: f64 = (0..nc).map(|j| yv[j] * yv[j] * col_tot[j]).sum();
    let sy = sum_y2 - sum_y * sum_y / total;
    let mut syw = 0.0;
    for i in 0..nr {
        let mut rsum = 0.0;
        for j in 0..nc {
            syw += yv[j] * yv[j] * mat[i][j];
            rsum += yv[j] * mat[i][j];
        }
        syw -= rsum * rsum / row_tot[i];
    }
    let eta_c = Some((1.0 - syw / sy).max(0.0).sqrt());

    DirStats {
        lam_v: [Some(lv0), Some(lv1), Some(lv2)],
        lam_ase: [Some(lase0), Some(lase1), Some(lase2)],
        lam_t: [Some(lt0), Some(lt1), Some(lt2)],
        lam_sig: lsig,
        gk_tau_r,
        gk_tau_c,
        uc_v: [Some(ucv0), Some(ucv1), Some(ucv2)],
        uc_ase: [Some(ucase0), Some(ucase1), Some(ucase2)],
        uc_t: [None, Some(uct1), Some(uct2)],
        eta_r,
        eta_c,
    }
}
