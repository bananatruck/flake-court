//! The deadline sample, in its own test binary: it measures CPU contention, so
//! it must not run while other tests load the machine. Cargo runs test binaries
//! one after another.

mod common;

use common::{example, trial};

#[test]
fn deadline_sample_convicts_cpu_pressure() {
    // The deadline is 3 x the CPU time of the work. Idle, wall time is close to
    // CPU time; under 4 busy threads per core the test gets at most a fifth of a
    // core, so wall time is about 5 x CPU time. Parallel copies are left out:
    // on a two-core machine four copies also stretch wall time.
    let t = trial(
        "deadline",
        &["--runs", "12", "--factors", "cpu,tmp,network,tz"],
        &[&example("deadline"), "10000000"],
    );
    t.assert_only_guilty("cpu");
    assert!(t.text.contains("deadline missed"), "{}", t.text);
}
