# Flake Court - specification

## Idea

Flake Court is a Rust command-line tool that puts one flaky test on trial: it reruns the test under controlled changes, one factor at a time and then all together, and reports a verdict per factor with the run counts and an exact significance test behind it.

## Who it is for

Developers who own a test that "sometimes fails" and want to know why before they touch the code.
The test can be in any language: Flake Court only needs a shell command that runs the test and exits 0 on pass and non-zero on fail.

## User flow

1. `cargo build --release`
2. `flake-court trial -- <command that runs one test>`
   The command may contain `{seed}` and `{order}` placeholders, which Flake Court fills per run.
3. Flake Court probes what it can vary on this machine without privileges, prints which factors it will try and why the others are not tried.
4. It runs a baseline arm (nothing varied) and one arm per factor, interleaved run by run so that drift in machine load hits every arm alike, then one arm with every available factor at once.
5. It prints a table: for each factor, failures without it (the baseline) and with it, the two-sided Fisher exact p-value, and a verdict.
   Under each guilty factor it prints the evidence: the values that failed (seeds, time zones, locales, fake times) and the tail of the first failing run's output.
   It also prints the first failing run as one copy-ready shell command (environment and command line) to run once by hand outside Flake Court, or, for a factor that is not an environment variable (cpu, parallel, tmp, network), one line on what that run needs.
6. `--json report.json` writes every run with its settings, exit status and duration.

## Factors

| Name | Baseline | With the factor | Available when |
|---|---|---|---|
| repetition | the baseline arm itself | - | always |
| seed | `{seed}` = fixed value (default 1) | a new seed per run from the trial seed | the command contains `{seed}` or `--seed-env NAME` is given |
| order | `{order}` = `forward` | `{order}` = `reverse` | the command contains `{order}` |
| tz | `TZ=UTC` | POSIX TZ strings at +14:00, -03:30, +05:45, -11:00 (no zone database needed) | always |
| locale | `LC_ALL=C` | de_DE.UTF-8 and tr_TR.UTF-8 (installed, or compiled with `localedef` into a cache directory and selected with `LOCPATH`), plus installed locales up to three | a non-C locale is installed or can be compiled without privileges |
| clock | real time | `LD_PRELOAD` of a libfaketime-compatible library with `FAKETIME` set to month ends, a leap day, a year end and the 2038 edge | a libfaketime library is found in the usual paths or given with `--faketime-lib` |
| cpu | no extra load | busy threads (4 per core) running while the test runs | always |
| parallel | one copy | other copies of the same command already running when the observed run starts | always |
| tmp | a fresh empty `TMPDIR` per run | one `TMPDIR` shared by every run of the arm | always |
| network | normal network | a new network namespace with only loopback, created through an unprivileged user namespace | the kernel allows unprivileged user namespaces |

The baseline also fixes `TZ=UTC`, `LC_ALL=C`, `LANG=C` and a fresh `TMPDIR`, so each arm differs from it in one thing only.

## Verdict rules

- Every factor arm is compared with the baseline arm by a two-sided Fisher exact test.
- The significance level is `--alpha` (default 0.05) divided by the number of comparisons (Bonferroni), so trying more factors does not make a false conviction more likely.
- GUILTY: significant, and the test fails more often with the factor.
- FAILS LESS WITH IT: significant, and the test fails less often with the factor.
- NOT GUILTY: not significant, the failure rates are equal (or differ by less than 5000 runs per arm could settle), and the arms were large enough to convict; the report states the smallest failure count with the factor that would have convicted.
- NOT ENOUGH RUNS TO TELL: either even the most lopsided possible result with these arm sizes could not reach the significance level, or the rates differ but within chance; in the second case the report estimates the runs per arm that would settle it if the rates held.
- NOT TRIED: the factor is not available here, or was left out, with the reason.
- NOT JUDGED: the trial stopped early because the test looks broken (see below); more runs would not change that.
- Repetition: if the baseline arm fails at all, the test is flaky with nothing varied; the report gives the failure count and an exact (Clopper-Pearson) 95% interval for the failure rate.
- If the first 10 runs of every arm all fail, the test is broken, not flaky, and the trial stops early with the first failure's output.
  If some arm passes while the baseline fails, the trial goes on: the factor that makes the test pass is the finding (FAILS LESS WITH IT).
- A run whose command could not be started is not evidence: the trial stops with an error naming the arm and run, and no verdict is given.

## Out of scope

- Anything needing root, containers or a download: no `tc`, no cgroups, no Docker.
- Parsing test-runner output: pass or fail is the exit status only.
- Finding which test in a suite is flaky: Flake Court tries one command.
- Shuffling a runner's test order by itself: order is varied only through `{order}` or through a runner's seed (`{seed}`).
- Statically linked binaries and runtimes that bypass libc for the clock (Go, for example) are not affected by the fake-time library.

## Test plan

- Unit tests for the statistics against hand-computed values: log factorials, the Fisher exact p-value on textbook tables, Clopper-Pearson bounds, the detection floor.
- Unit tests for verdict rules on constructed arm counts, including every verdict kind.
- Unit tests for placeholder filling, argument parsing and JSON escaping.
- Integration tests run the built binary on each sample test and check that the trial convicts the planted factor and acquits the others.
- The deadline sample runs in its own test binary, so other tests do not load the machine while it measures contention.
- The clock factor is tested with a minimal fake-clock library compiled from `tests/fixtures/fake_clock.c` when a C compiler is present, since libfaketime is not installed on the build machine.
- CI runs `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` and `cargo build --release`.

## Samples

Each sample is flaky for one known reason.

| Sample | Language | Planted cause |
|---|---|---|
| `samples/python/seed_dependent.py` | Python 3 | fails for about half of all random seeds |
| `samples/python/order_dependent.py` | Python 3 | the second test relies on state the first test leaves behind |
| `samples/python/tz_snapshot.py` | Python 3 | compares a rendered local time with a snapshot recorded in UTC |
| `samples/shell/locale_decimal.sh` | shell | expects `printf` to write a decimal point |
| `samples/shell/tmp_leftover.sh` | shell | refuses to start when a previous run left a lock file in `TMPDIR` |
| `examples/port_clash.rs` | Rust | binds a fixed local port |
| `examples/deadline.rs` | Rust | asserts a wall-clock deadline relative to its own CPU time |
| `examples/month_end.rs` | Rust | computes "tomorrow" by adding one to the day of the month |

## Demo script

`submission/demo.sh` builds the tool and the Rust samples, then puts three samples on trial with the full factor set and shows one JSON evidence record.
The first video was a terminal capture of that script, rendered with captions; the current one shows the script's seed trial with a narrated scenario, and in both nothing in the output is typed by hand.
