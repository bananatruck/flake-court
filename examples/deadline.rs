//! Sample flaky test, flaky for one known reason: a wall-clock deadline.
//!
//! The test does a fixed amount of work (an optional argument sets how much) and asserts that it finished within
//! three times the CPU time the work actually took. To be portable across fast
//! and slow machines the budget scales with CPU time, but it cannot scale with
//! load: when other threads compete for the cores, wall time stretches and the
//! deadline is missed.

use std::hint::black_box;
use std::time::Instant;

/// Nanoseconds this thread has spent on a CPU, from the kernel's scheduler
/// statistics.
fn thread_cpu_ns() -> u64 {
    let s = std::fs::read_to_string("/proc/thread-self/schedstat")
        .expect("this sample needs /proc/thread-self/schedstat (Linux)");
    s.split_whitespace()
        .next()
        .and_then(|x| x.parse().ok())
        .expect("schedstat format")
}

fn work(iterations: u64) -> u64 {
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    for i in 0..iterations {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x = black_box(x.wrapping_add(i));
    }
    x
}

fn main() {
    // Optional argument: the amount of work, so slow (debug) builds can do less.
    let iterations = std::env::args().nth(1).map_or(60_000_000, |a| {
        a.parse().expect("iterations must be a number")
    });
    let cpu0 = thread_cpu_ns();
    let t0 = Instant::now();
    black_box(work(iterations));
    let wall = t0.elapsed().as_nanos() as u64;
    let cpu = thread_cpu_ns() - cpu0;
    let budget = 3 * cpu;
    assert!(
        wall <= budget,
        "deadline missed: took {} ms, budget {} ms (3 x {} ms of CPU)",
        wall / 1_000_000,
        budget / 1_000_000,
        cpu / 1_000_000
    );
    println!(
        "ok: {} ms wall, {} ms cpu",
        wall / 1_000_000,
        cpu / 1_000_000
    );
}
