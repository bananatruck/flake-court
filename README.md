# Flake Court

Put a flaky test on trial.
Flake Court reruns one test under controlled changes, one factor at a time and then all together, and convicts the factor that makes it fail, with the run counts and an exact significance test as evidence.
When the runs cannot settle a question, the verdict says "not enough runs to tell".

It works with a test in any language: all it needs is a command that exits 0 when the test passes.
It needs no root, no containers and no network access, and it has one dependency (`libc`).

## Try it in two minutes

On Linux with Rust and Python 3:

```sh
git clone https://github.com/bananatruck/flake-court
cd flake-court
cargo build --release
./target/release/flake-court trial -- bash samples/shell/locale_decimal.sh
```

The trial takes about 7 to 15 seconds on a two-core machine (8 arms of 30 runs each) and ends like this (real output, abridged):

```text
FACTOR        BASELINE   WITH IT        p  VERDICT
tz                0/30      0/30        1  NOT GUILTY
locale            0/30     30/30  <0.0001  GUILTY
cpu               0/30      0/30        1  NOT GUILTY
parallel          0/30      0/30        1  NOT GUILTY
tmp               0/30      0/30        1  NOT GUILTY
network           0/30      0/30        1  NOT GUILTY

EVIDENCE
locale - GUILTY: non-C locales instead of LC_ALL=C
  by locale: de_DE.UTF-8: 15/15 failed; tr_TR.UTF-8: 15/15 failed
  first failing run: run 1, exit 1, output ends:
    | expected '1999.00 EUR', got '1999,00 EUR' (LC_ALL=de_DE.UTF-8)
  to repeat run 1 by hand, outside Flake Court:
    env -u LANGUAGE -u FAKETIME TZ=UTC LC_ALL=de_DE.UTF-8 LANG=de_DE.UTF-8 FLAKE_COURT_SEED=1 FLAKE_COURT_ORDER=forward LOCPATH=/root/.cache/flake-court/locales bash samples/shell/locale_decimal.sh

VERDICT: guilty: locale.
```

`bash submission/demo.sh` runs the whole demo: the probe, three trials and one JSON evidence record.
The video shows the first of those trials, the seed sample.

## What it varies

| Factor | Baseline | With the factor | Needs |
|---|---|---|---|
| repetition | the baseline arm itself: nothing varied | - | - |
| `seed` | `{seed}` in the command is a fixed value (1) | a new seed per run | `{seed}` in the command, or `--seed-env NAME` |
| `order` | `{order}` is `forward` | `{order}` is `reverse` | `{order}` in the command |
| `tz` | `TZ=UTC` | +14:00, -03:30, +05:45 and -11:00, as POSIX TZ strings that need no zone database | - |
| `locale` | `LC_ALL=C` | de_DE.UTF-8 and tr_TR.UTF-8, installed or compiled with `localedef` into `~/.cache/flake-court`, plus other installed locales up to three in all | a locale that is installed or can be compiled |
| `clock` | real time | a libfaketime-compatible library in `LD_PRELOAD`, starting ten seconds before a month end, a leap day, a year end and the 2038 edge | libfaketime, found in the usual paths or given with `--faketime-lib` |
| `cpu` | no extra load | four busy threads per core while the test runs | - |
| `parallel` | one copy | three other copies of the command started 50 ms before the observed one | - |
| `tmp` | a fresh empty `TMPDIR` per run | one `TMPDIR` shared by every run of the arm | - |
| `network` | the machine's network | a new network namespace with only loopback, entered through an unprivileged user namespace | the kernel allows unprivileged user namespaces |

`flake-court probe` prints which factors this machine allows and why the others are not tried.
A factor that is not available is reported as NOT TRIED with the reason, never as innocent.

## How it decides

- Every arm runs the same number of times (`--runs`, default 30), and the arms are interleaved run by run, so a change in machine load during the trial hits every arm alike.
- Each factor arm is compared with the baseline by a two-sided Fisher exact test on the pass and fail counts.
- The significance level is `--alpha` (default 0.05) divided by the number of comparisons (Bonferroni), so trying more factors does not make a false conviction more likely.
- GUILTY means significantly more failures with the factor; FAILS LESS WITH IT means significantly fewer.
  The closing VERDICT line names both kinds: a factor that makes the test pass points at the baseline's own setting of it (a fixed seed, `forward` order, `LC_ALL=C`) as the cause.
- NOT GUILTY means no difference, from arms large enough to have convicted; the notes give the smallest failure count that would have convicted.
- NOT ENOUGH RUNS TO TELL means either that no outcome of this many runs could have been significant, or that the rates differ within chance; in that case the notes estimate how many runs per arm would settle it if the rates held.
- The baseline alone answers "is it flaky with nothing changed": its failure count comes with an exact (Clopper-Pearson) 95% interval.
- If the first 10 runs of every arm fail, the test is broken rather than flaky, and the trial stops with the first failure's output; every factor that was compared is then NOT JUDGED.
- A command that cannot be started (not found, not executable) is an error, not a failed run: the trial stops at once with exit status 1 and gives no verdict.
- Under each guilty factor the report shows which values failed (seeds, time zones, locales, fake start times) and the end of the first failing run's output.
- Under each guilty factor the report also prints the first failing run as one shell command, ready to copy: its environment (without the per-run `TMPDIR`, which is deleted when the run ends) and its command line, to run once by hand outside Flake Court; `--json` carries the same line as `reproduce`.
  Each word is quoted so that a paste gives the test exactly the same bytes; an argument with a control character other than a newline or tab is written as `$'...'` with octal escapes, which bash, zsh and ksh accept but older dash does not, so that nothing in it can drive the terminal.
  The cpu, parallel, tmp and network factors are not environment variables, so for them the report says in one line what the run needs instead.
- `--trial-seed N` repeats a trial with exactly the same factor values; `--json PATH` writes every run with its settings, exit status and duration.

## The samples

Each sample is flaky for one known reason, and the test suite checks that a trial convicts that factor and acquits the others.

| Sample | Language | Planted cause | Convicted factor |
|---|---|---|---|
| `samples/python/seed_dependent.py {seed}` | Python 3 | fails for about half of all seeds | `seed` |
| `samples/python/order_dependent.py {order}` | Python 3 | the second test needs state the first leaves behind | `order` |
| `samples/python/tz_snapshot.py` | Python 3 | compares local time with a snapshot recorded in UTC | `tz` |
| `samples/shell/locale_decimal.sh` | bash | expects `printf` to write a decimal point | `locale` |
| `samples/shell/tmp_leftover.sh` | sh | leaves a lock file in `TMPDIR` | `tmp` |
| `examples/port_clash.rs` | Rust | binds a fixed local port | `parallel` |
| `examples/deadline.rs` | Rust | asserts a deadline of 3 x its own CPU time | `cpu` |
| `examples/month_end.rs` | Rust | computes "tomorrow" as day + 1 | `clock` |

Build the Rust samples with `cargo build --release --examples`; they land in `target/release/examples/`.

## Usage

```text
flake-court trial [OPTIONS] -- <command that runs one test>
flake-court probe [OPTIONS] [-- <command>]

  --runs N            runs per arm (default 30)
  --factors a,b,...   only these factors (default: every available one)
  --skip a,b,...      leave these factors out
  --no-combined       no arm with every factor at once
  --alpha X           family-wide significance level (default 0.05)
  --timeout SECS      per-run time limit, counted as a failure (default 60)
  --trial-seed N      seed for the factor values, to repeat a trial exactly
  --baseline-seed N   the fixed seed of the baseline arm (default 1)
  --seed-env NAME     also pass the seed in this environment variable
  --copies N          copies running at once for the parallel factor (2 to 64, default 4)
  --faketime-lib PATH a libfaketime-compatible library for the clock factor
  --cache-dir PATH    where compiled locales are kept
  --json PATH         write every run and verdict as JSON
  --keep              keep the per-run directories and logs
  --quiet             no progress line
```

Exit status: 0 when the trial finished, whatever the verdict (read the verdict from the report or from `--json`); 1 for an error, such as a command that could not be started or a file that could not be written; 2 for a usage error; 130 when interrupted.

The command runs directly, not through a shell; use `sh -c '...'` for pipes or `&&`.
Each run also gets `FLAKE_COURT_SEED` and `FLAKE_COURT_ORDER` in its environment, and `FLAKE_COURT_RUN`, a mark that tells the run's processes apart when they are cleaned up.
`--seed-env` refuses the names Flake Court sets itself (`FLAKE_COURT_RUN`, `FLAKE_COURT_ORDER`, `TZ`, `LC_ALL`, `LANG`, `TMPDIR`, `TMP`, `TEMP`, `LOCPATH`, `LD_PRELOAD`, `FAKETIME`, `DONT_FAKE_MONOTONIC`), since the seed would replace that setting and a run would differ from what the report records for it.
For a runner that shuffles by seed, pass the seed through: for example `-- cargo test my_test -- -Z unstable-options --shuffle-seed {seed}` on nightly, or `--seed-env PYTHONHASHSEED` for hash-order effects in Python.

## How it works

- `src/runner.rs` starts each copy in its own process group and reads its output through a pipe, keeping the last 1 MiB in a log file (earlier output is dropped, so a test that floods its output cannot fill the disk); at the end of the run, or on timeout, the whole group is killed, so a test cannot leave a server running into the next run.
  Because each run has its own group, Ctrl-C at the terminal reaches only Flake Court: it then kills the running test's group, removes the run directories (unless `--keep`), and exits with status 130 without a verdict.
  SIGTERM and SIGHUP do the same.
- For the network factor the child calls `unshare(CLONE_NEWUSER | CLONE_NEWNET)` between fork and exec, maps its own user and group to themselves, and brings up loopback, so the test keeps its user id and loses every interface but `lo`.
  `probe` checks this by running a copy of itself in the namespace and confirming it sees only `lo` and can use it.
- `src/factors.rs` probes the machine: placeholders in the command, `locale -a` and `localedef`, the libfaketime paths.
- `src/trial.rs` builds the settings for each run, so that an arm differs from the baseline in its factor only, and runs the arms interleaved.
- `src/stats.rs` has the exact statistics: log factorials, the Fisher exact test, binomial tails, Clopper-Pearson bounds, the conviction floor.
- `src/verdict.rs` turns counts into verdicts and `src/report.rs` prints the table, the evidence and the JSON.

## Limits

- Linux only: process groups, namespaces, `LD_PRELOAD` and `/proc` are Linux mechanisms.
- Pass or fail is the exit status; Flake Court does not parse test-runner output.
- One test command per trial; finding which test in a suite is flaky is out of scope.
- Order is varied only through `{order}` (the runner must accept `forward` and `reverse`) or through a runner's own seed.
- The clock factor needs libfaketime, which is not installed on the machine this was built on.
  The clock path is tested end to end with a minimal fake-clock library compiled from `tests/fixtures/fake_clock.c`, which implements only libfaketime's `@YYYY-MM-DD HH:MM:SS` form; real libfaketime has not been tried.
  `LD_PRELOAD` does not reach statically linked binaries or runtimes that read the clock without libc (Go, for example).
- The network factor needs unprivileged user namespaces; some distributions restrict them (Ubuntu 24.04, for example, through AppArmor), and then the factor is NOT TRIED.
- The cpu and parallel factors are real contention, so on a machine that is already busy the baseline of a timing-sensitive test can fail too; the report then shows it under "Repetition alone".
  Four parallel copies on a two-core machine are also CPU pressure, so a timing test can be convicted by both.
- The baseline uses `LC_ALL=C` and `TZ=UTC`; a test that only passes in another locale or zone will show as broken or as FAILS LESS WITH IT.
- A test that hangs costs `--timeout` seconds per run, in every arm.
- A process that leaves the run's process group (for example a daemon started with `setsid`) is still killed at the end of the run: Flake Court is the child subreaper of everything it starts (`PR_SET_CHILD_SUBREAPER`), and kills the orphans that carry the run's `FLAKE_COURT_RUN` mark in their environment.
  Cleanup does not stop at a scan that finds none while a child of Flake Court is still exiting: that child's own children, which may carry the mark, are handed on only when it has finished exiting.
  One that also clears its environment (exec with an empty one) escapes, and if it keeps the test's output open, each run waits up to 2 seconds more for the output to end; then Flake Court stops reading and closes its end of the pipe, so nothing is left waiting on that process, and its next write to the output fails (`SIGPIPE` or `EPIPE`).
- Statistics: Bonferroni is conservative, and the "runs needed" estimate assumes the observed rates hold.
- Factors can cancel each other in the combined arm (for example, each copy in its own network namespace has its own ports); the report says so when a single factor is guilty and the combined arm is not.

## Tests

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

`cargo test` runs the unit tests (statistics against hand-computed and textbook values, verdict rules, settings, argument parsing), then `tests/samples.rs`, which puts every sample on trial and checks the verdicts, then `tests/timing.rs`, which runs the deadline sample alone so other tests do not load the machine while it measures contention.
The locale, clock and network checks skip themselves, with a message, where the machine cannot provide the factor.
CI runs the same four commands (`.github/workflows/ci.yml`).

### What the tests changed

Each item names the commit and the test that holds it in place.

- The locale sample breaks only under a decimal comma, so an installed `en_US` was no test of it: the locale factor now always tries `de_DE.UTF-8` and `tr_TR.UTF-8`, compiling them if needed (commit `f705c29`, `locale_sample_convicts_the_locale_when_one_is_available`).
- The trial of `port_clash` convicted `parallel` but acquitted the combined arm, because in its own network namespace each copy has its own ports; the report now says so instead of looking self-contradictory (commit `7955a53`, `port_sample_convicts_parallel_copies`).
- Judging arms of 2000 runs took about 100 seconds per factor in a release build, while the report itself suggests run counts in the thousands; log factorials are now cached (`large_arms_are_judged_in_reasonable_time`).
- A command that could not be started used to count as ten failed runs and a "broken" test; it is now an error with no verdict (`a_command_that_cannot_start_is_an_error_not_evidence`).
- Ctrl-C used to leave the running test behind, because each run has its own process group; Flake Court now kills it and cleans up (`an_interrupt_stops_the_running_test_and_cleans_up`).
- A baseline that always failed while one factor made the test pass ended with "no factor convicted"; the closing verdict now names that factor (`a_factor_that_makes_the_test_pass_is_named_in_the_verdict`).
- A test that started a daemon with `setsid` left it running after the run, outside the process group that is killed; Flake Court is now the child subreaper and kills such orphans (commit `c8844f6`, `a_process_that_leaves_the_group_is_killed_after_the_run`).
- A background job that the test left in its process group was killed with the group, but as the subreaper Flake Court inherited it and never reaped it, so every one stayed a zombie until the trial ended; such processes are now reaped (`a_process_killed_with_the_run_s_group_is_reaped`).
- A relative `--cache-dir` or `--faketime-lib` reached the run as a relative `LOCPATH` or `LD_PRELOAD`, so a test that changed directory ran in the C locale or on the real clock and the factor was acquitted; every path a run is given is now absolute (`a_relative_cache_dir_still_reaches_a_test_that_changes_directory`).
- Each run's own `TMPDIR`, and each parallel copy's, stayed on disk until the trial ended, so a test that leaves files there kept them for every run of every arm; they are now removed when the run ends, unless `--keep` (`a_run_s_temporary_directories_are_removed_when_it_ends`).
- An argument that was not valid UTF-8 made Flake Court panic with exit status 101; it is now a usage error, exit status 2, naming the argument (`an_argument_that_is_not_text_is_a_usage_error_not_a_crash`).
- A trial probed every factor, even one left out with `--factors` or `--skip`, so `--factors tz` still compiled locales with `localedef` into the cache and tried a network namespace (with an empty cache, a two-run trial of `true` took 2 seconds instead of 0.05 on the build machine); only the factors kept are probed now (`a_factor_left_out_is_not_probed`).
- A locale that `localedef` left half compiled in the cache (interrupted, or two trials compiling at once) counted as ready, but glibc cannot load it, so every later trial ran the locale arm in the C locale and acquitted the factor; a locale is now compiled beside its place, moved in only when every file is there, and compiled again when one is missing (`a_locale_left_half_compiled_is_compiled_again`).
- The deadline sample's test once failed on a GitHub runner that missed the deadline in only 5 of 12 loaded runs; with 30 runs the exact chance of such a failure was still several percent on a shared two-core machine, so the test now uses 60 (commit `80236dc`, `deadline_sample_convicts_cpu_pressure`).

## Third-party parts

| Part | Use | Licence |
|---|---|---|
| [`libc`](https://crates.io/crates/libc) crate | system calls (process groups, namespaces, `ioctl`, `prctl`) | MIT or Apache-2.0 |
| [`actions/checkout`](https://github.com/actions/checkout) | CI | MIT |
| [`dtolnay/rust-toolchain`](https://github.com/dtolnay/rust-toolchain) | CI | MIT or Apache-2.0 |

The Python and shell samples use only the standard library and coreutils.
The date conversion in `examples/month_end.rs` follows the `civil_from_days` algorithm from Howard Hinnant's "chrono-Compatible Low-Level Date Algorithms", written out in Rust.

## Status

Built from scratch for the Silicon Valley Buildathon (Devpost), December 2026.
It works on Linux for the factors listed above, and every factor has been run against its sample on the build machine; the clock factor only with the test fixture library, not with real libfaketime.
See `submission/DEVPOST.md` for the submission text, including how AI coding agents were used.

## Licence

MIT, see `LICENSE`.
