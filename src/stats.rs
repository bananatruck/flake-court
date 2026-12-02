//! Exact statistics for small pass/fail counts.
//!
//! Everything here works on whole run counts, so the tests are exact rather than
//! normal approximations: the Fisher exact test for "does this factor change the
//! failure rate", and Clopper-Pearson bounds for "how often does it fail".

use std::cell::RefCell;

thread_local! {
    /// `LN_FACT[n]` is ln(n!), extended on demand. The verdict rules evaluate
    /// thousands of tables per factor, so recomputing each sum from scratch made
    /// judging large arms take minutes.
    static LN_FACT: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
}

/// Natural log of n!, as the running sum of ln(i). Counts in a trial are run
/// counts (thousands at most), so the sum is accurate to well within the
/// tolerance the tests need.
pub fn ln_factorial(n: u64) -> f64 {
    let n = usize::try_from(n).expect("run count fits in memory");
    LN_FACT.with(|t| {
        let mut t = t.borrow_mut();
        if t.is_empty() {
            t.push(0.0);
        }
        while t.len() <= n {
            let i = t.len();
            let next = t[i - 1] + (i as f64).ln();
            t.push(next);
        }
        t[n]
    })
}

fn ln_choose(n: u64, k: u64) -> f64 {
    ln_factorial(n) - ln_factorial(k) - ln_factorial(n - k)
}

/// Two-sided Fisher exact test on the 2x2 table
///
/// ```text
///            failed   passed
/// baseline     a        b
/// factor       c        d
/// ```
///
/// Returns the probability, with the margins fixed, of a table at least as
/// unlikely as the observed one. This is the "sum of small p" definition that R's
/// `fisher.test` and SciPy's `fisher_exact` use.
pub fn fisher_two_sided(a: u64, b: u64, c: u64, d: u64) -> f64 {
    let r1 = a + b;
    let r2 = c + d;
    let fails = a + c;
    let n = r1 + r2;
    if n == 0 {
        return 1.0;
    }
    let ln_denominator = ln_choose(n, fails);
    let ln_p = |x: u64| ln_choose(r1, x) + ln_choose(r2, fails - x) - ln_denominator;
    let lo = fails.saturating_sub(r2);
    let hi = r1.min(fails);
    let observed = ln_p(a);
    // Relative tolerance so that tables equal in probability up to rounding count
    // as "at least as extreme", as in R.
    let cutoff = observed + 1e-7_f64.ln_1p();
    let extreme: Vec<f64> = (lo..=hi).map(ln_p).filter(|&lp| lp <= cutoff).collect();
    // Every table counted: the probabilities of all tables sum to exactly 1.
    if extreme.len() as u64 == hi - lo + 1 {
        return 1.0;
    }
    let p: f64 = extreme.into_iter().map(f64::exp).sum();
    p.min(1.0)
}

/// P(X <= k) for X ~ Binomial(n, p).
pub fn binom_cdf(k: u64, n: u64, p: f64) -> f64 {
    if k >= n {
        return 1.0;
    }
    if p <= 0.0 {
        return 1.0;
    }
    if p >= 1.0 {
        return 0.0;
    }
    let (lp, lq) = (p.ln(), (1.0 - p).ln());
    let s: f64 = (0..=k)
        .map(|i| (ln_choose(n, i) + i as f64 * lp + (n - i) as f64 * lq).exp())
        .sum();
    s.min(1.0)
}

/// Exact (Clopper-Pearson) two-sided confidence interval for a failure rate,
/// given `k` failures in `n` runs. `confidence` is for example 0.95.
pub fn clopper_pearson(k: u64, n: u64, confidence: f64) -> (f64, f64) {
    assert!(n > 0 && k <= n);
    let tail = (1.0 - confidence) / 2.0;
    let lower = if k == 0 {
        0.0
    } else {
        // Smallest p with P(X >= k | p) >= tail, that is 1 - cdf(k - 1) = tail.
        bisect(|p| 1.0 - binom_cdf(k - 1, n, p) - tail)
    };
    let upper = if k == n {
        1.0
    } else {
        // Largest p with P(X <= k | p) >= tail.
        bisect(|p| tail - binom_cdf(k, n, p))
    };
    (lower, upper)
}

/// Root of a function that is increasing on (0, 1), by bisection.
fn bisect(f: impl Fn(f64) -> f64) -> f64 {
    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    for _ in 0..200 {
        let mid = (lo + hi) / 2.0;
        if f(mid) < 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (lo + hi) / 2.0
}

/// Smallest number of failures out of `arm_runs` with the factor that would be
/// significant against the baseline at `threshold`, in the direction of more
/// failures. `None` when no count would be.
pub fn conviction_floor(
    base_fail: u64,
    base_runs: u64,
    arm_runs: u64,
    threshold: f64,
) -> Option<u64> {
    (0..=arm_runs).find(|&k| {
        k * base_runs > base_fail * arm_runs
            && fisher_two_sided(base_fail, base_runs - base_fail, k, arm_runs - k) < threshold
    })
}

/// The smallest p-value any outcome of the factor arm could produce, given the
/// baseline. If even this is not below the threshold, the trial cannot tell.
pub fn best_possible_p(base_fail: u64, base_runs: u64, arm_runs: u64) -> f64 {
    (0..=arm_runs)
        .map(|k| fisher_two_sided(base_fail, base_runs - base_fail, k, arm_runs - k))
        .fold(1.0, f64::min)
}

/// Runs per arm that would make the observed failure rates significant, if they
/// held. `None` if they would not be within `cap` runs per arm.
pub fn runs_needed(
    base_fail: u64,
    base_runs: u64,
    arm_fail: u64,
    arm_runs: u64,
    threshold: f64,
    cap: u64,
) -> Option<u64> {
    let rb = base_fail as f64 / base_runs as f64;
    let ra = arm_fail as f64 / arm_runs as f64;
    if (rb - ra).abs() < f64::EPSILON {
        return None;
    }
    let start = base_runs.max(arm_runs);
    let mut m = start;
    while m <= cap {
        let a = (rb * m as f64).round() as u64;
        let c = (ra * m as f64).round() as u64;
        if fisher_two_sided(a, m - a, c, m - c) < threshold {
            return Some(m);
        }
        m = if m < 100 { m + 5 } else { m + m / 10 };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    #[test]
    fn ln_factorial_small_values() {
        assert_eq!(ln_factorial(0), 0.0);
        assert_eq!(ln_factorial(1), 0.0);
        assert!(close(ln_factorial(5), 120f64.ln(), 1e-12));
        assert!(close(ln_factorial(10), 3_628_800f64.ln(), 1e-10));
        // Out of order and large: ln(10000!) from Python's math.lgamma(10001).
        assert!(close(ln_factorial(10_000), 82_108.927_836_814_34, 1e-7));
        assert!(close(ln_factorial(5), 120f64.ln(), 1e-12));
    }

    /// The direct sum `ln_factorial` used before the table was cached.
    fn ln_factorial_uncached(n: u64) -> f64 {
        (2..=n).map(|i| (i as f64).ln()).sum()
    }

    /// `fisher_two_sided` as it was before the cache, on the direct sum.
    fn fisher_uncached(a: u64, b: u64, c: u64, d: u64) -> f64 {
        let ln_choose = |n: u64, k: u64| {
            ln_factorial_uncached(n) - ln_factorial_uncached(k) - ln_factorial_uncached(n - k)
        };
        let (r1, r2, fails) = (a + b, c + d, a + c);
        let ln_den = ln_choose(r1 + r2, fails);
        let ln_p = |x: u64| ln_choose(r1, x) + ln_choose(r2, fails - x) - ln_den;
        let (lo, hi) = (fails.saturating_sub(r2), r1.min(fails));
        let cutoff = ln_p(a) + 1e-7_f64.ln_1p();
        let extreme: Vec<f64> = (lo..=hi).map(ln_p).filter(|&lp| lp <= cutoff).collect();
        if extreme.len() as u64 == hi - lo + 1 {
            return 1.0;
        }
        extreme.into_iter().map(f64::exp).sum::<f64>().min(1.0)
    }

    #[test]
    fn the_cached_table_gives_the_same_bits_as_the_direct_sum() {
        // The cache adds ln(i) to ln((i-1)!) in the same order as the direct
        // sum, so every value is bit for bit the same, whatever order the
        // table is filled in; ln(0!) and ln(1!) differ at most in the sign of
        // zero, which no comparison or exp can see.
        for n in (0..=5000).rev().step_by(7).chain(0..=5000) {
            let (cached, direct) = (ln_factorial(n), ln_factorial_uncached(n));
            assert_eq!(cached, direct, "ln({n}!)");
            if n >= 2 {
                assert_eq!(cached.to_bits(), direct.to_bits(), "ln({n}!)");
            }
        }
        // Every table of the arm sizes a trial uses, and a spread of large ones.
        let mut tables = Vec::new();
        for n in [1, 5, 12, 30] {
            for a in 0..=n {
                for c in 0..=n {
                    tables.push((a, n - a, c, n - c));
                }
            }
        }
        for (r1, r2) in [(200, 200), (1000, 1000), (30, 1000)] {
            for a in (0..=r1).step_by(r1 as usize / 10) {
                for c in (0..=r2).step_by(r2 as usize / 10) {
                    tables.push((a, r1 - a, c, r2 - c));
                }
            }
        }
        for (a, b, c, d) in tables {
            let (new, old) = (fisher_two_sided(a, b, c, d), fisher_uncached(a, b, c, d));
            assert_eq!(new.to_bits(), old.to_bits(), "({a}, {b}, {c}, {d})");
        }
    }

    #[test]
    fn fisher_lady_tasting_tea() {
        // Fisher's own example: 3 of 4 right each way. Two-sided p = 34/70.
        let p = fisher_two_sided(3, 1, 1, 3);
        assert!(close(p, 34.0 / 70.0, 1e-12), "{p}");
    }

    #[test]
    fn fisher_matches_exact_fractions() {
        // Values computed exactly with Python's fractions module (see the test
        // plan in SPEC.md): two-sided p for (0, 30, 15, 15) is
        // 2 * C(30,15) * C(30,0) / C(60,15) = 2 * 155117520 / 53194089192720.
        let p = fisher_two_sided(0, 30, 15, 15);
        let expected = 2.0 * 155_117_520.0 / 53_194_089_192_720.0;
        assert!(close(p, expected, 1e-15), "{p} vs {expected}");
        // A symmetric table is the least extreme possible.
        assert!(close(fisher_two_sided(5, 5, 5, 5), 1.0, 1e-12));
        // All-zero failures: nothing to test.
        assert!(close(fisher_two_sided(0, 30, 0, 30), 1.0, 1e-12));
    }

    #[test]
    fn fisher_matches_exact_fractions_on_edge_tables() {
        // Each expected value is the exact two-sided p (sum of table
        // probabilities no larger than the observed one, with R's 1e-7 relative
        // tolerance), computed with Python's fractions and math.comb.
        let cases: [((u64, u64, u64, u64), f64); 8] = [
            // An empty baseline row: the margins fix the table, nothing to test.
            ((0, 0, 3, 5), 1.0),
            // No failures anywhere, and no passes anywhere.
            ((0, 10, 0, 10), 1.0),
            ((10, 0, 10, 0), 1.0),
            // Equal rates.
            ((7, 13, 7, 13), 1.0),
            // The most lopsided table with these margins: 2 / C(10, 5).
            ((0, 5, 5, 0), 0.007936507936507936),
            ((1, 9, 9, 1), 0.001093333910671372),
            ((2, 28, 11, 19), 0.010248938246969971),
            // Large arms with rare failures.
            ((3, 997, 20, 980), 0.0004552902785649925),
        ];
        for ((a, b, c, d), want) in cases {
            let p = fisher_two_sided(a, b, c, d);
            assert!(
                close(p, want, want * 1e-9),
                "({a}, {b}, {c}, {d}): {p} vs {want}"
            );
        }
    }

    #[test]
    fn fisher_does_not_overflow_where_factorials_would() {
        // 400! is far beyond f64; the test works in logs. The two most lopsided
        // tables are the only ones as extreme, so p = 2 / C(400, 200).
        let p = fisher_two_sided(0, 200, 200, 0);
        let want = 1.9426434495222363e-119;
        assert!(p > 0.0 && close(p, want, want * 1e-9), "{p} vs {want}");
    }

    #[test]
    fn fisher_is_exactly_one_when_every_table_counts() {
        // 15 of 40 against 16 of 40: the observed table is the most likely, so
        // every table is at least as extreme and p is exactly 1, not a sum that
        // rounds to 0.99999999999997.
        assert_eq!(fisher_two_sided(15, 25, 16, 24), 1.0);
        assert_eq!(fisher_two_sided(7, 13, 7, 13), 1.0);
    }

    #[test]
    fn fisher_is_symmetric_in_rows() {
        let p1 = fisher_two_sided(2, 28, 11, 19);
        let p2 = fisher_two_sided(11, 19, 2, 28);
        assert!(close(p1, p2, 1e-12));
    }

    #[test]
    fn binomial_cdf_known_values() {
        assert!(close(binom_cdf(0, 10, 0.5), 1.0 / 1024.0, 1e-15));
        assert!(close(binom_cdf(5, 10, 0.5), 638.0 / 1024.0, 1e-12));
        assert_eq!(binom_cdf(10, 10, 0.3), 1.0);
    }

    #[test]
    fn clopper_pearson_zero_failures_has_closed_form() {
        let (lo, hi) = clopper_pearson(0, 30, 0.95);
        assert_eq!(lo, 0.0);
        assert!(close(hi, 1.0 - 0.025f64.powf(1.0 / 30.0), 1e-9), "{hi}");
    }

    #[test]
    fn clopper_pearson_all_failures_mirrors_zero() {
        let (lo, hi) = clopper_pearson(30, 30, 0.95);
        assert_eq!(hi, 1.0);
        assert!(close(lo, 0.025f64.powf(1.0 / 30.0), 1e-9), "{lo}");
    }

    #[test]
    fn clopper_pearson_textbook_value() {
        // 5 of 20: the exact interval is 0.0866 to 0.4910 (standard tables).
        let (lo, hi) = clopper_pearson(5, 20, 0.95);
        assert!(close(lo, 0.0866, 5e-4), "{lo}");
        assert!(close(hi, 0.4910, 5e-4), "{hi}");
    }

    #[test]
    fn conviction_floor_is_the_first_significant_count() {
        let t = 0.005;
        let k = conviction_floor(0, 30, 30, t).unwrap();
        assert!(fisher_two_sided(0, 30, k, 30 - k) < t);
        assert!(fisher_two_sided(0, 30, k - 1, 31 - k) >= t);
    }

    #[test]
    fn tiny_arms_cannot_convict() {
        // Two runs each: the most lopsided result, 0 of 2 against 2 of 2, has
        // p = 1/3, so no outcome could be significant at 0.05.
        assert!(close(best_possible_p(0, 2, 2), 1.0 / 3.0, 1e-12));
        assert_eq!(conviction_floor(0, 2, 2, 0.05), None);
    }

    #[test]
    fn runs_needed_grows_for_small_differences() {
        let big = runs_needed(0, 30, 3, 30, 0.005, 5000).unwrap();
        assert!(big > 30);
        assert_eq!(runs_needed(3, 30, 3, 30, 0.005, 5000), None);
    }
}
