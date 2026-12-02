//! Turning run counts into verdicts. Every rule here is stated in SPEC.md.

use crate::stats;

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Significantly more failures with the factor.
    Guilty,
    /// Significantly fewer failures with the factor.
    FailsLess,
    /// Not significant, and the trial could have convicted: `floor` is the
    /// smallest failure count with the factor that would have.
    NotGuilty {
        floor: Option<u64>,
    },
    /// Not significant, and either no outcome could have been, or the rates
    /// differ but within chance. `runs_needed` estimates the arm size that would
    /// settle it if the observed rates held.
    CannotTell {
        runs_needed: Option<u64>,
    },
    NotTried(String),
    /// The trial stopped early because nothing passed anywhere: the test looks
    /// broken, and more runs would not change that.
    NotJudged,
}

impl Verdict {
    pub fn label(&self) -> &'static str {
        match self {
            Verdict::Guilty => "GUILTY",
            Verdict::FailsLess => "FAILS LESS WITH IT",
            Verdict::NotGuilty { .. } => "NOT GUILTY",
            Verdict::CannotTell { .. } => "NOT ENOUGH RUNS TO TELL",
            Verdict::NotTried(_) => "NOT TRIED",
            Verdict::NotJudged => "NOT JUDGED",
        }
    }

    pub fn is_significant(&self) -> bool {
        matches!(self, Verdict::Guilty | Verdict::FailsLess)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Counts {
    pub base_fail: u64,
    pub base_runs: u64,
    pub arm_fail: u64,
    pub arm_runs: u64,
}

impl Counts {
    pub fn p_value(&self) -> f64 {
        stats::fisher_two_sided(
            self.base_fail,
            self.base_runs - self.base_fail,
            self.arm_fail,
            self.arm_runs - self.arm_fail,
        )
    }
}

/// Largest arm size `runs_needed` will suggest.
pub const RUNS_NEEDED_CAP: u64 = 5000;

pub fn judge(c: Counts, threshold: f64) -> Verdict {
    if c.base_runs == 0 || c.arm_runs == 0 {
        return Verdict::CannotTell { runs_needed: None };
    }
    let p = c.p_value();
    // Compare rates without division: arm_fail/arm_runs vs base_fail/base_runs.
    let arm_side = c.arm_fail * c.base_runs;
    let base_side = c.base_fail * c.arm_runs;
    if p < threshold {
        return if arm_side > base_side {
            Verdict::Guilty
        } else {
            Verdict::FailsLess
        };
    }
    if stats::best_possible_p(c.base_fail, c.base_runs, c.arm_runs) >= threshold {
        return Verdict::CannotTell { runs_needed: None };
    }
    if arm_side != base_side {
        let needed = stats::runs_needed(
            c.base_fail,
            c.base_runs,
            c.arm_fail,
            c.arm_runs,
            threshold,
            RUNS_NEEDED_CAP,
        );
        // A difference so small that even the cap would not settle it is, for any
        // practical purpose, no difference.
        if needed.is_some() {
            return Verdict::CannotTell {
                runs_needed: needed,
            };
        }
    }
    Verdict::NotGuilty {
        floor: stats::conviction_floor(c.base_fail, c.base_runs, c.arm_runs, threshold),
    }
}

/// What the baseline arm alone says about the test.
#[derive(Clone, Debug, PartialEq)]
pub struct Repetition {
    pub failed: u64,
    pub runs: u64,
    pub low: f64,
    pub high: f64,
}

pub fn repetition(failed: u64, runs: u64) -> Option<Repetition> {
    (runs > 0).then(|| {
        let (low, high) = stats::clopper_pearson(failed, runs, 0.95);
        Repetition {
            failed,
            runs,
            low,
            high,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(base_fail: u64, base_runs: u64, arm_fail: u64, arm_runs: u64) -> Counts {
        Counts {
            base_fail,
            base_runs,
            arm_fail,
            arm_runs,
        }
    }

    const T: f64 = 0.005;

    #[test]
    fn lopsided_counts_convict() {
        assert_eq!(judge(c(0, 30, 15, 30), T), Verdict::Guilty);
        assert_eq!(judge(c(20, 30, 0, 30), T), Verdict::FailsLess);
    }

    #[test]
    fn no_failures_anywhere_acquits_with_a_floor() {
        match judge(c(0, 30, 0, 30), T) {
            Verdict::NotGuilty { floor: Some(k) } => {
                assert!(k > 0 && k < 30);
                assert!(stats::fisher_two_sided(0, 30, k, 30 - k) < T);
            }
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn equal_rates_acquit() {
        assert!(matches!(
            judge(c(6, 30, 6, 30), T),
            Verdict::NotGuilty { .. }
        ));
    }

    #[test]
    fn a_lean_within_chance_cannot_tell_and_says_how_many_runs() {
        match judge(c(0, 30, 3, 30), T) {
            Verdict::CannotTell {
                runs_needed: Some(m),
            } => assert!(m > 30),
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn tiny_trials_cannot_tell() {
        assert_eq!(
            judge(c(0, 3, 3, 3), T),
            Verdict::CannotTell { runs_needed: None }
        );
    }

    #[test]
    fn large_arms_are_judged_in_reasonable_time() {
        // The report suggests run counts in the thousands ("--runs 3903"), so a
        // trial of that size must be judgeable. Judging once took about 100 s per
        // factor at 2000 runs per arm in a release build, because every log
        // factorial was summed from scratch. The bound is loose on purpose: it
        // catches that cost, not normal variation on a busy machine.
        let started = std::time::Instant::now();
        let v = judge(c(1000, 2000, 1030, 2000), 0.05 / 8.0);
        assert!(matches!(v, Verdict::NotGuilty { .. }), "{v:?}");
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(20), "took {took:?}");
    }

    #[test]
    fn repetition_interval_covers_the_rate() {
        let r = repetition(3, 30).unwrap();
        assert!(r.low < 0.1 && r.high > 0.1);
        assert!(repetition(0, 0).is_none());
    }

    #[test]
    fn labels_are_distinct() {
        let all = [
            Verdict::Guilty,
            Verdict::FailsLess,
            Verdict::NotGuilty { floor: None },
            Verdict::CannotTell { runs_needed: None },
            Verdict::NotTried(String::new()),
            Verdict::NotJudged,
        ];
        let mut labels: Vec<&str> = all.iter().map(Verdict::label).collect();
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), 6);
    }
}
