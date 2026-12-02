//! The deadline sample, in its own test binary: it measures CPU contention, so
//! it must not run while other tests load the machine. Cargo runs test binaries
//! one after another.

mod common;

use common::{example, trial};

#[test]
fn deadline_sample_convicts_cpu_pressure() {
    // The deadline is 3 x the CPU time of the work. Idle, wall time is close to
    // CPU time; under 4 busy threads per core the test gets about a fifth of a
    // core, so wall time is about 5 x CPU time. How fair the scheduler is over
    // a run of a few hundred milliseconds depends on the machine: a GitHub
    // runner once missed the deadline in only 5 of 12 loaded runs, which 12
    // runs cannot tell from chance. So the trial gets the power to convict a
    // partial effect instead of relying on timing. With three comparisons
    // (threshold 0.0167), a loaded miss rate of 0.42 and an idle one of 0.02
    // (other jobs on a shared two-core machine), the exact binomial chance
    // that this test fails is 5.6% with 30 runs and 0.025% with 60; with an
    // idle miss rate of 0.04 it is 12.5% and 0.35%.
    // Parallel copies are left out: on a two-core machine four copies also
    // stretch wall time.
    let t = trial(
        "deadline",
        &["--runs", "60", "--factors", "cpu,tmp"],
        &[&example("deadline"), "10000000"],
    );
    t.assert_only_guilty("cpu");
    assert!(t.text.contains("deadline missed"), "{}", t.text);
}
