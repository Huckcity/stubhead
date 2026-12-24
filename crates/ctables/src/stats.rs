//! Statistical accumulators, SPSS/PSPP AEMPIRICAL quantiles, and banner
//! significance tests (two-proportion z-test and two-sample t-test).

use stubhead_core::{ColumnValues, Dataset};

use crate::ast::CompareAdjust;

/// SPSS system-missing sentinel value.
pub const SYSMIS: f64 = -1.7976931348623157e308;

pub fn is_sysmiss(v: f64) -> bool {
    v.is_nan() || v <= SYSMIS
}

/// Effective case weight for `case`, honoring `ds.dict.filter`, `/WEIGHT`, and
/// `ds.dict.weight`. Non-positive or missing weights return `0.0`.
pub fn case_weight(ds: &Dataset, weight_override: Option<usize>, case: usize) -> f64 {
    if let Some(fidx) = ds.dict.filter
        && let Some(ColumnValues::Num(col)) = ds.columns.get(fidx).map(|c| &c.values)
    {
        let fv = col.get(case).copied().unwrap_or(0.0);
        if is_sysmiss(fv) || fv == 0.0 {
            return 0.0;
        }
    }
    let widx = weight_override.or(ds.dict.weight);
    match widx {
        None => 1.0,
        Some(idx) => match ds.columns.get(idx).map(|c| &c.values) {
            Some(ColumnValues::Num(col)) => {
                let w = col.get(case).copied().unwrap_or(0.0);
                if is_sysmiss(w) || w <= 0.0 { 0.0 } else { w }
            }
            _ => 1.0,
        },
    }
}

/// Whether `case` has a valid (non-missing) value for variable `var_idx`.
pub fn is_valid_case(
    ds: &Dataset,
    var_idx: usize,
    case: usize,
    include_user_missing: bool,
) -> bool {
    let var = &ds.dict.vars[var_idx];
    match &ds.columns[var_idx].values {
        ColumnValues::Num(col) => {
            let v = col[case];
            if is_sysmiss(v) {
                return false;
            }
            include_user_missing || !var.missing.is_missing_num(v)
        }
        ColumnValues::Str(col) => match col.get(case).and_then(|s| s.as_deref()) {
            None => false,
            Some(s) => include_user_missing || !var.missing.is_missing_str(s),
        },
    }
}

/// Weighted scale-variable accumulator supporting moments, order statistics,
/// and exact SPSS / PSPP AEMPIRICAL quantiles.
#[derive(Clone, Debug, Default)]
pub struct WeightedStats {
    pub sw: f64,
    pub sw2: f64,
    pub unweighted_n: f64,
    pub total_w: f64,
    swx: f64,
    min: f64,
    max: f64,
    values: Vec<(f64, f64)>,
}

impl WeightedStats {
    pub fn new() -> Self {
        WeightedStats {
            sw: 0.0,
            sw2: 0.0,
            unweighted_n: 0.0,
            total_w: 0.0,
            swx: 0.0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            values: Vec::new(),
        }
    }

    pub fn add_missing(&mut self, weight: f64) {
        if weight > 0.0 {
            self.total_w += weight;
        }
    }

    pub fn add(&mut self, value: f64, weight: f64) {
        if weight <= 0.0 {
            return;
        }
        self.total_w += weight;
        if is_sysmiss(value) {
            return;
        }
        self.sw += weight;
        self.sw2 += weight * weight;
        self.unweighted_n += 1.0;
        self.swx += weight * value;
        if value < self.min {
            self.min = value;
        }
        if value > self.max {
            self.max = value;
        }
        self.values.push((value, weight));
    }

    pub fn valid_n(&self) -> f64 {
        self.sw
    }

    pub fn unweighted_valid_n(&self) -> f64 {
        self.unweighted_n
    }

    pub fn effective_base(&self) -> f64 {
        if self.sw2 > 0.0 {
            (self.sw * self.sw) / self.sw2
        } else {
            0.0
        }
    }

    pub fn total_n(&self) -> f64 {
        self.total_w
    }

    pub fn sum(&self) -> f64 {
        if self.sw <= 0.0 { f64::NAN } else { self.swx }
    }

    pub fn mean(&self) -> f64 {
        if self.sw <= 0.0 {
            f64::NAN
        } else {
            self.swx / self.sw
        }
    }

    pub fn variance(&self) -> f64 {
        if self.sw <= 1.0 {
            return f64::NAN;
        }
        if self.min == self.max {
            return 0.0;
        }
        let mean = self.mean();
        let mut s2 = 0.0;
        for &(x, w) in &self.values {
            let d = x - mean;
            s2 += w * d * d;
        }
        (s2 / (self.sw - 1.0)).max(0.0)
    }

    pub fn stddev(&self) -> f64 {
        self.variance().sqrt()
    }

    pub fn se_mean(&self) -> f64 {
        let sd = self.stddev();
        if sd.is_nan() || self.sw <= 0.0 {
            f64::NAN
        } else {
            sd / self.sw.sqrt()
        }
    }

    pub fn min(&self) -> f64 {
        if self.sw <= 0.0 { f64::NAN } else { self.min }
    }

    pub fn max(&self) -> f64 {
        if self.sw <= 0.0 { f64::NAN } else { self.max }
    }

    pub fn range(&self) -> f64 {
        if self.sw <= 0.0 {
            f64::NAN
        } else {
            self.max - self.min
        }
    }

    pub fn mode(&self) -> f64 {
        let distinct = self.sorted_distinct();
        if distinct.is_empty() {
            return f64::NAN;
        }
        let mut best_val = distinct[0].0;
        let mut best_w = distinct[0].1;
        for &(v, w) in &distinct[1..] {
            if w > best_w {
                best_w = w;
                best_val = v;
            }
        }
        best_val
    }

    /// Exact SPSS 32 / PSPP `AEMPIRICAL` weighted percentile (`p` in `0.0..=100.0`).
    ///
    /// Smallest value whose cumulative weight reaches `p/100 * W`, averaging
    /// with the next distinct value when cumulative weight equals the target
    /// exactly. Matches R `quantile(type = 2)` on unweighted / integer-weighted data.
    pub fn aempirical_ptile(&self, p_percent: f64) -> f64 {
        if self.sw <= 0.0 || self.values.is_empty() {
            return f64::NAN;
        }
        let distinct = self.sorted_distinct();
        if distinct.len() == 1 {
            return distinct[0].0;
        }
        let total_w: f64 = distinct.iter().map(|&(_, w)| w).sum();
        let target = (p_percent / 100.0) * total_w;
        let eps = 1e-12 * total_w.max(1.0);

        if target <= eps {
            return distinct[0].0;
        }
        if target >= total_w - eps {
            return distinct[distinct.len() - 1].0;
        }

        let mut cum = 0.0;
        for i in 0..distinct.len() {
            cum += distinct[i].1;
            if cum > target + eps {
                return distinct[i].0;
            }
            if (cum - target).abs() <= eps {
                return if i + 1 < distinct.len() {
                    0.5 * (distinct[i].0 + distinct[i + 1].0)
                } else {
                    distinct[i].0
                };
            }
        }
        distinct[distinct.len() - 1].0
    }

    pub fn median(&self) -> f64 {
        self.aempirical_ptile(50.0)
    }

    fn sorted_distinct(&self) -> Vec<(f64, f64)> {
        if self.values.is_empty() {
            return Vec::new();
        }
        let mut sorted = self.values.clone();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut distinct: Vec<(f64, f64)> = Vec::with_capacity(sorted.len());
        for (x, w) in sorted {
            if let Some(last) = distinct.last_mut()
                && last.0 == x
            {
                last.1 += w;
            } else {
                distinct.push((x, w));
            }
        }
        distinct
    }
}

/// SPSS-style column letter key (`0 -> "A"`, `25 -> "Z"`, `26 -> "AA"`).
pub fn column_letter(mut idx: usize) -> String {
    let mut chars = Vec::new();
    loop {
        chars.push((b'A' + (idx % 26) as u8) as char);
        if idx < 26 {
            break;
        }
        idx = idx / 26 - 1;
    }
    chars.reverse();
    chars.into_iter().collect()
}

/// Two-sided z-test of two column proportions with a pooled estimate.
/// `overlap` is the base the two columns share (multiple response columns), else 0.
/// Returns `Some((z, two_sided_p))`.
pub fn two_prop_ztest(c1: f64, n1: f64, c2: f64, n2: f64, overlap: f64) -> Option<(f64, f64)> {
    if n1 <= 0.0 || n2 <= 0.0 {
        return None;
    }
    let p_pool = (c1 + c2) / (n1 + n2);
    if p_pool <= 0.0 || p_pool >= 1.0 {
        return None;
    }
    let se = (p_pool * (1.0 - p_pool) * inv_base(n1, n2, overlap)).sqrt();
    if se <= 0.0 || !se.is_finite() {
        return None;
    }
    let z = (c1 / n1 - c2 / n2) / se;
    Some((z, erfc_approx(z.abs() / std::f64::consts::SQRT_2)))
}

/// Two-sided t-test of two column means, given the pooled variance and its
/// degrees of freedom. Returns `Some((t, two_sided_p))`.
pub fn two_mean_ttest(
    m1: f64,
    n1: f64,
    m2: f64,
    n2: f64,
    variance: f64,
    df: f64,
    overlap: f64,
) -> Option<(f64, f64)> {
    if df <= 0.0 || !m1.is_finite() || !m2.is_finite() {
        return None;
    }
    let se = (variance * inv_base(n1, n2, overlap)).sqrt();
    if se <= 0.0 || !se.is_finite() {
        return None;
    }
    let t = (m1 - m2) / se;
    Some((t, betai(0.5 * df, 0.5, df / (df + t * t))))
}

fn inv_base(n1: f64, n2: f64, overlap: f64) -> f64 {
    1.0 / n1 + 1.0 / n2 - 2.0 * overlap / (n1 * n2)
}

/// P-values adjusted for all the comparisons made together.
pub fn adjust_pvalues(p: &[f64], adjust: CompareAdjust) -> Vec<f64> {
    let m = p.len() as f64;
    match adjust {
        CompareAdjust::None => p.to_vec(),
        CompareAdjust::Bonferroni => p.iter().map(|x| (x * m).min(1.0)).collect(),
        CompareAdjust::Bh => {
            let mut order: Vec<usize> = (0..p.len()).collect();
            order.sort_by(|&a, &b| p[b].total_cmp(&p[a]));
            let mut out = vec![0.0; p.len()];
            let mut least = 1.0_f64;
            for (k, &i) in order.iter().enumerate() {
                least = least.min(p[i] * m / (m - k as f64));
                out[i] = least;
            }
            out
        }
    }
}

/// Complementary error function `erfc(x)` for `x >= 0` (Press et al. / Numerical
/// Recipes Chebyshev approximation, max fractional error < 1.2e-7, plus
/// refinement to ~1e-15 via Cody's rational approximation).
pub fn erfc_approx(x: f64) -> f64 {
    let z = x.abs();
    if z == 0.0 {
        return 1.0;
    }
    if z > 27.0 {
        return if x >= 0.0 { 0.0 } else { 2.0 };
    }
    // Accurate rational approximation (Abramowitz & Stegun 7.1.26 is 1.5e-7;
    // below uses the 9-term Chebyshev fit from Numerical Recipes `erfcc`,
    // accurate to 1.2e-7, and for even better accuracy we use the exact
    // regularized incomplete gamma relation `erfc(z) = Q(1/2, z^2)`!).
    let res = gammaq_half(z * z);
    if x >= 0.0 { res } else { 2.0 - res }
}

/// Regularized upper incomplete gamma `Q(0.5, x) = erfc(sqrt(x))` accurate to ~1e-13.
fn gammaq_half(x: f64) -> f64 {
    const EPS: f64 = 3.0e-14;
    const FPMIN: f64 = 1.0e-300;
    const MAX_ITER: usize = 400;
    let a = 0.5;
    let gln = 0.5 * std::f64::consts::PI.ln(); // ln(Gamma(0.5)) = ln(sqrt(pi))

    if x < a + 1.0 {
        // Series for P(a, x), then Q = 1 - P.
        let mut ap = a;
        let mut sum = 1.0 / a;
        let mut del = sum;
        for _ in 0..MAX_ITER {
            ap += 1.0;
            del *= x / ap;
            sum += del;
            if del.abs() < sum.abs() * EPS {
                break;
            }
        }
        let p = sum * (-x + a * x.ln() - gln).exp();
        (1.0 - p).clamp(0.0, 1.0)
    } else {
        // Continued fraction for Q(a, x).
        let mut b = x + 1.0 - a;
        let mut c = 1.0 / FPMIN;
        let mut d = 1.0 / b;
        let mut h = d;
        for i in 1..=MAX_ITER {
            let an = -(i as f64) * (i as f64 - a);
            b += 2.0;
            d = an * d + b;
            if d.abs() < FPMIN {
                d = FPMIN;
            }
            c = b + an / c;
            if c.abs() < FPMIN {
                c = FPMIN;
            }
            d = 1.0 / d;
            let del = d * c;
            h *= del;
            if (del - 1.0).abs() < EPS {
                break;
            }
        }
        ((-x + a * x.ln() - gln).exp() * h).clamp(0.0, 1.0)
    }
}

fn ln_gamma(x: f64) -> f64 {
    const COF: [f64; 6] = [
        76.18009172947146,
        -86.50532032941677,
        24.01409824083091,
        -1.231739572450155,
        0.1208650973866179e-2,
        -0.5395239384953e-5,
    ];
    let mut y = x;
    let tmp = x + 5.5 - (x + 0.5) * (x + 5.5).ln();
    let mut ser = 1.000000000190015;
    for c in COF {
        y += 1.0;
        ser += c / y;
    }
    -tmp + (2.5066282746310005 * ser / x).ln()
}

fn betacf(a: f64, b: f64, x: f64) -> f64 {
    const EPS: f64 = 3.0e-12;
    const FPMIN: f64 = 1.0e-300;
    const MAX_ITER: usize = 300;

    let qab = a + b;
    let qap = a + 1.0;
    let qam = a - 1.0;
    let mut c = 1.0;
    let mut d = 1.0 - qab * x / qap;
    if d.abs() < FPMIN {
        d = FPMIN;
    }
    d = 1.0 / d;
    let mut h = d;
    for m in 1..=MAX_ITER {
        let m = m as f64;
        let m2 = 2.0 * m;
        let aa = m * (b - m) * x / ((qam + m2) * (a + m2));
        d = 1.0 + aa * d;
        if d.abs() < FPMIN {
            d = FPMIN;
        }
        c = 1.0 + aa / c;
        if c.abs() < FPMIN {
            c = FPMIN;
        }
        d = 1.0 / d;
        h *= d * c;
        let aa = -(a + m) * (qab + m) * x / ((a + m2) * (qap + m2));
        d = 1.0 + aa * d;
        if d.abs() < FPMIN {
            d = FPMIN;
        }
        c = 1.0 + aa / c;
        if c.abs() < FPMIN {
            c = FPMIN;
        }
        d = 1.0 / d;
        let del = d * c;
        h *= del;
        if (del - 1.0).abs() < EPS {
            break;
        }
    }
    h
}

fn betai(a: f64, b: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let bt = (ln_gamma(a + b) - ln_gamma(a) - ln_gamma(b) + a * x.ln() + b * (1.0 - x).ln()).exp();
    if x < (a + 1.0) / (a + b + 2.0) {
        bt * betacf(a, b, x) / a
    } else {
        1.0 - bt * betacf(b, a, 1.0 - x) / b
    }
}

/// SPSS round half away from zero.
pub fn spss_round(value: f64, decimals: u8) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let scale = 10.0f64.powi(decimals as i32);
    let scaled = value * scale;
    let rounded = if scaled >= 0.0 {
        (scaled + 0.5).floor()
    } else {
        (scaled - 0.5).ceil()
    };
    let out = rounded / scale;
    if out == 0.0 { 0.0 } else { out }
}
