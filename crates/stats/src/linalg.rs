//! Shared linear algebra primitives: pivoting solvers, matrix inverse,
//! column-pivoted Householder QR (for rank-deficient OLS / GLM), and
//! symmetric Jacobi eigendecomposition (for FACTOR).

/// Solve `A x = b` via Gaussian elimination with partial pivoting.
pub fn solve_linear(a: &[Vec<f64>], b: &[f64]) -> Option<Vec<f64>> {
    let n = a.len();
    if n == 0 || b.len() != n {
        return None;
    }
    let mut m: Vec<Vec<f64>> = a.to_vec();
    let mut rhs: Vec<f64> = b.to_vec();

    for col in 0..n {
        let mut pivot = col;
        let mut max_val = m[col][col].abs();
        for (row, r) in m.iter().enumerate().skip(col + 1) {
            if r[col].abs() > max_val {
                max_val = r[col].abs();
                pivot = row;
            }
        }
        if max_val < 1e-14 || !max_val.is_finite() {
            return None;
        }
        if pivot != col {
            m.swap(col, pivot);
            rhs.swap(col, pivot);
        }
        let diag = m[col][col];
        for row in (col + 1)..n {
            let factor = m[row][col] / diag;
            if factor == 0.0 {
                continue;
            }
            m[row][col] = 0.0;
            for j in (col + 1)..n {
                m[row][j] -= factor * m[col][j];
            }
            rhs[row] -= factor * rhs[col];
        }
    }

    let mut x = vec![0.0; n];
    for i in (0..n).rev() {
        let mut sum = rhs[i];
        for j in (i + 1)..n {
            sum -= m[i][j] * x[j];
        }
        let diag = m[i][i];
        if diag.abs() < 1e-14 {
            return None;
        }
        x[i] = sum / diag;
    }
    Some(x)
}

/// Invert a square matrix via Gauss-Jordan elimination with partial pivoting.
pub fn invert_matrix(a: &[Vec<f64>]) -> Option<Vec<Vec<f64>>> {
    let n = a.len();
    if n == 0 {
        return Some(Vec::new());
    }
    let mut m: Vec<Vec<f64>> = a.to_vec();
    let mut inv = vec![vec![0.0; n]; n];
    for (i, row) in inv.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    for col in 0..n {
        let mut pivot = col;
        let mut max_val = m[col][col].abs();
        for (row, r) in m.iter().enumerate().skip(col + 1) {
            if r[col].abs() > max_val {
                max_val = r[col].abs();
                pivot = row;
            }
        }
        if max_val < 1e-13 || !max_val.is_finite() {
            return None;
        }
        m.swap(col, pivot);
        inv.swap(col, pivot);
        let scale = m[col][col];
        for j in 0..n {
            m[col][j] /= scale;
            inv[col][j] /= scale;
        }
        for row in 0..n {
            if row == col {
                continue;
            }
            let factor = m[row][col];
            if factor == 0.0 {
                continue;
            }
            for j in 0..n {
                m[row][j] -= factor * m[col][j];
                inv[row][j] -= factor * inv[col][j];
            }
        }
    }
    Some(inv)
}

/// Column-pivoted Householder QR decomposition of an `n x p` matrix `X`
/// (stored column-major as `cols[j][i]`), enabling accurate rank detection
/// and least-squares projection `||Q_r^T y||^2` even for rank-deficient designs.
pub struct PivotedQr {
    /// Number of columns.
    pub p: usize,
    /// Detected numerical rank `<= min(n, p)`.
    pub rank: usize,
    /// Permutation: `perm[k]` is the original column index placed at position `k`.
    pub perm: Vec<usize>,
    /// Upper-triangular `R` (only first `rank` rows are meaningful, `rank x p`).
    pub r: Vec<Vec<f64>>,
    /// Householder reflectors `(v_k, beta_k)` for `k in 0..rank`, where `v_k`
    /// has length `n - k` corresponding to rows `k..n`.
    reflectors: Vec<(Vec<f64>, f64)>,
}

impl PivotedQr {
    /// Factorize `cols` (a slice of `p` columns, each of length `n`).
    pub fn decompose(cols: &[Vec<f64>], n: usize) -> Self {
        let p = cols.len();
        if p == 0 || n == 0 {
            return PivotedQr {
                p,
                rank: 0,
                perm: (0..p).collect(),
                r: Vec::new(),
                reflectors: Vec::new(),
            };
        }
        let mut a: Vec<Vec<f64>> = cols.to_vec();
        let mut perm: Vec<usize> = (0..p).collect();
        let mut col_norms_sq: Vec<f64> = a
            .iter()
            .map(|c| c.iter().map(|v| v * v).sum::<f64>())
            .collect();

        let max_k = n.min(p);
        let mut reflectors: Vec<(Vec<f64>, f64)> = Vec::new();
        let mut max_diag = 0.0f64;

        for k in 0..max_k {
            // Recompute remaining column norms periodically to avoid drift.
            for j in k..p {
                col_norms_sq[j] = a[j][k..].iter().map(|v| v * v).sum::<f64>();
            }
            // Pick pivot column with largest remaining norm.
            let mut piv = k;
            let mut best = col_norms_sq[k];
            for (j, &nsq) in col_norms_sq.iter().enumerate().skip(k + 1) {
                if nsq > best {
                    best = nsq;
                    piv = j;
                }
            }
            let norm = best.sqrt();
            let tol = if k == 0 {
                1e-12
            } else {
                1e-10 * max_diag * (n.max(p) as f64).sqrt()
            };
            if norm <= tol || !norm.is_finite() {
                break;
            }
            if k == 0 {
                max_diag = norm;
            }
            if piv != k {
                a.swap(k, piv);
                perm.swap(k, piv);
                col_norms_sq.swap(k, piv);
            }

            // Construct Householder reflector for a[k][k..n].
            let x0 = a[k][k];
            let alpha = if x0 >= 0.0 { -norm } else { norm };
            let mut v: Vec<f64> = a[k][k..].to_vec();
            v[0] = x0 - alpha;
            let vtv: f64 = v.iter().map(|t| t * t).sum();
            let beta = if vtv > 0.0 { 2.0 / vtv } else { 0.0 };

            // Apply reflector to columns k..p.
            a[k][k] = alpha;
            for item in a[k].iter_mut().skip(k + 1) {
                *item = 0.0;
            }
            for col in a.iter_mut().skip(k + 1) {
                let dot: f64 = v.iter().zip(&col[k..]).map(|(vi, ci)| vi * ci).sum();
                let s = beta * dot;
                for (ci, vi) in col[k..].iter_mut().zip(&v) {
                    *ci -= s * vi;
                }
            }
            reflectors.push((v, beta));
        }

        let rank = reflectors.len();
        let mut r = vec![vec![0.0; p]; rank];
        for (i, r_row) in r.iter_mut().enumerate() {
            for (j, col) in a.iter().enumerate() {
                if j >= i {
                    r_row[j] = col[i];
                }
            }
        }

        PivotedQr {
            p,
            rank,
            perm,
            r,
            reflectors,
        }
    }

    /// Compute `Q^T y`.
    pub fn apply_qt(&self, y: &[f64]) -> Vec<f64> {
        let mut qy = y.to_vec();
        for (k, (v, beta)) in self.reflectors.iter().enumerate() {
            let dot: f64 = v.iter().zip(&qy[k..]).map(|(vi, yi)| vi * yi).sum();
            let s = beta * dot;
            for (yi, vi) in qy[k..].iter_mut().zip(v) {
                *yi -= s * vi;
            }
        }
        qy
    }

    /// Projection sum of squares `||Q_r^T y||^2` (model SS for this column space)
    /// and residual sum of squares `||y - Q_r Q_r^T y||^2`.
    pub fn ssr_and_sse(&self, y: &[f64]) -> (f64, f64) {
        let qy = self.apply_qt(y);
        let ssr: f64 = qy[..self.rank].iter().map(|v| v * v).sum();
        let sse: f64 = qy[self.rank..].iter().map(|v| v * v).sum();
        (ssr, sse)
    }

    /// Basic least-squares solution `beta` (length `p`, aliased columns set to 0)
    /// along with a mask of which original columns are in the independent basis.
    pub fn solve_basic(&self, y: &[f64]) -> (Vec<f64>, Vec<bool>) {
        let qy = self.apply_qt(y);
        let r = self.rank;
        let mut x_perm = vec![0.0; r];
        for i in (0..r).rev() {
            let mut sum = qy[i];
            for j in (i + 1)..r {
                sum -= self.r[i][j] * x_perm[j];
            }
            x_perm[i] = sum / self.r[i][i];
        }
        let mut beta = vec![0.0; self.p];
        let mut estimable = vec![false; self.p];
        for i in 0..r {
            let orig = self.perm[i];
            beta[orig] = x_perm[i];
            estimable[orig] = true;
        }
        (beta, estimable)
    }

    /// Diagonal entries of `(R_11^T R_11)^{-1}` mapped back to original columns
    /// (`None` for aliased columns).
    pub fn basis_inv_diag(&self) -> Vec<Option<f64>> {
        let r = self.rank;
        let mut out = vec![None; self.p];
        if r == 0 {
            return out;
        }
        // Invert upper triangular R_11 (r x r).
        let mut r_inv = vec![vec![0.0; r]; r];
        for i in (0..r).rev() {
            r_inv[i][i] = 1.0 / self.r[i][i];
            for j in (i + 1)..r {
                let mut sum = 0.0;
                for k in (i + 1)..=j {
                    sum += self.r[i][k] * r_inv[k][j];
                }
                r_inv[i][j] = -sum / self.r[i][i];
            }
        }
        // (R_11^T R_11)^{-1} = R_11^{-1} (R_11^{-1})^T, diagonal i is sum_j r_inv[i][j]^2.
        for (i, row) in r_inv.iter().enumerate() {
            let diag: f64 = row.iter().map(|v| v * v).sum();
            out[self.perm[i]] = Some(diag);
        }
        out
    }
}

/// Symmetric Jacobi eigendecomposition.
///
/// Returns `(eigenvalues, eigenvectors)` sorted in descending order of
/// eigenvalue, where `eigenvectors[row][k]` is entry `row` of eigenvector `k`.
/// Each eigenvector is unit-normalized with its largest-magnitude entry positive.
pub fn jacobi_eigen_symmetric(a: &[Vec<f64>]) -> (Vec<f64>, Vec<Vec<f64>>) {
    let n = a.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut d: Vec<Vec<f64>> = a.to_vec();
    let mut v = vec![vec![0.0; n]; n];
    for (i, row) in v.iter_mut().enumerate() {
        row[i] = 1.0;
    }

    let max_sweeps = 100 * n * n + 50;
    for _ in 0..max_sweeps {
        // Find largest off-diagonal element.
        let mut p = 0;
        let mut q = 1.min(n - 1);
        let mut max_off = 0.0f64;
        for (i, row) in d.iter().enumerate() {
            for (j, &val) in row.iter().enumerate().skip(i + 1) {
                if val.abs() > max_off {
                    max_off = val.abs();
                    p = i;
                    q = j;
                }
            }
        }
        if max_off < 1e-14 || p == q {
            break;
        }
        let app = d[p][p];
        let aqq = d[q][q];
        let apq = d[p][q];
        let tau = (aqq - app) / (2.0 * apq);
        let t = if tau >= 0.0 {
            1.0 / (tau + (1.0 + tau * tau).sqrt())
        } else {
            -1.0 / (-tau + (1.0 + tau * tau).sqrt())
        };
        let c = 1.0 / (1.0 + t * t).sqrt();
        let s = t * c;

        d[p][p] = app - t * apq;
        d[q][q] = aqq + t * apq;
        d[p][q] = 0.0;
        d[q][p] = 0.0;

        for r in 0..n {
            if r != p && r != q {
                let arp = d[r][p];
                let arq = d[r][q];
                d[r][p] = c * arp - s * arq;
                d[p][r] = d[r][p];
                d[r][q] = s * arp + c * arq;
                d[q][r] = d[r][q];
            }
        }
        for row in &mut v {
            let vrp = row[p];
            let vrq = row[q];
            row[p] = c * vrp - s * vrq;
            row[q] = s * vrp + c * vrq;
        }
    }

    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&i, &j| d[j][j].total_cmp(&d[i][i]));

    let eigenvalues: Vec<f64> = order.iter().map(|&i| d[i][i]).collect();
    let mut vecs = vec![vec![0.0; n]; n];
    for (new_col, &old_col) in order.iter().enumerate() {
        let mut max_abs = 0.0f64;
        let mut sign = 1.0f64;
        for row in &v {
            if row[old_col].abs() > max_abs {
                max_abs = row[old_col].abs();
                sign = if row[old_col] < 0.0 { -1.0 } else { 1.0 };
            }
        }
        for i in 0..n {
            vecs[i][new_col] = v[i][old_col] * sign;
        }
    }
    (eigenvalues, vecs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jacobi_symmetric_eigen_is_accurate() {
        let a = vec![
            vec![4.0, 1.0, 2.0],
            vec![1.0, 3.0, 0.5],
            vec![2.0, 0.5, 5.0],
        ];
        let (vals, vecs) = jacobi_eigen_symmetric(&a);
        // Check A * v_k == lambda_k * v_k and orthogonality.
        for k in 0..3 {
            for i in 0..3 {
                let av: f64 = (0..3).map(|j| a[i][j] * vecs[j][k]).sum();
                assert!((av - vals[k] * vecs[i][k]).abs() < 1e-12);
            }
            for m in 0..3 {
                let dot: f64 = (0..3).map(|i| vecs[i][k] * vecs[i][m]).sum();
                let target = if k == m { 1.0 } else { 0.0 };
                assert!((dot - target).abs() < 1e-12);
            }
        }
        assert!(vals[0] >= vals[1] && vals[1] >= vals[2]);
    }

    #[test]
    fn pivoted_qr_handles_rank_deficiency() {
        // Col 2 = Col 0 + Col 1 (rank 2 out of 3).
        let cols = vec![
            vec![1.0, 1.0, 1.0, 1.0],
            vec![1.0, 2.0, 3.0, 4.0],
            vec![2.0, 3.0, 4.0, 5.0],
        ];
        let y = vec![2.0, 4.0, 6.0, 8.0];
        let qr = PivotedQr::decompose(&cols, 4);
        assert_eq!(qr.rank, 2);
        let (ssr, sse) = qr.ssr_and_sse(&y);
        assert!((ssr - 120.0).abs() < 1e-10);
        assert!(sse.abs() < 1e-10);
    }
}
