mod factors;
mod report;
mod runner;
mod stats;
mod trial;
mod verdict;

use factors::{Capabilities, Factor};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const USAGE: &str = "\
flake-court: put a flaky test on trial

USAGE:
  flake-court trial [OPTIONS] -- <command that runs one test>
  flake-court probe [OPTIONS] [-- <command>]
  flake-court --help | --version

The command passes when it exits 0. It may contain {seed} and {order}, which
are filled per run (baseline: seed fixed, order \"forward\").

OPTIONS:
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

FACTORS: seed, order, tz, locale, clock, cpu, parallel, tmp, network

EXIT STATUS:
  0    the trial finished; the verdict is in the report, whatever it is
  1    an error: the command could not be started, or a file could not be written
  2    a usage error
  130  interrupted (Ctrl-C, SIGTERM or SIGHUP); the running test was stopped
";

/// Most copies the parallel factor will run at once. More is a typo, not a
/// trial: every run of the arm would start that many processes.
const MAX_COPIES: u32 = 64;

#[derive(Debug)]
struct Cli {
    command: String,
    argv: Vec<String>,
    runs: u64,
    only: Option<Vec<Factor>>,
    skip: Vec<Factor>,
    combined: bool,
    alpha: f64,
    timeout: Duration,
    trial_seed: Option<u64>,
    baseline_seed: u64,
    seed_env: Option<String>,
    copies: u32,
    faketime_lib: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    json: Option<PathBuf>,
    keep: bool,
    quiet: bool,
}

fn parse_factors(s: &str) -> Result<Vec<Factor>, String> {
    s.split(',')
        .filter(|x| !x.is_empty())
        .map(|x| Factor::parse(x.trim()).ok_or_else(|| format!("unknown factor {x:?}")))
        .collect()
}

/// A per-run time limit in seconds: finite, positive, small enough to be a
/// `Duration`, and not so small that it converts to a zero one.
fn parse_timeout(s: &str) -> Result<Duration, String> {
    let bad = || format!("--timeout must be a positive number of seconds, not {s:?}");
    let secs: f64 = s.parse().map_err(|_| bad())?;
    if secs.is_nan() || secs <= 0.0 {
        return Err(bad());
    }
    let limit = Duration::try_from_secs_f64(secs).map_err(|_| bad())?;
    if limit.is_zero() {
        return Err(bad());
    }
    Ok(limit)
}

fn parse_cli(args: &[String]) -> Result<Cli, String> {
    let mut it = args.iter();
    let command = it.next().cloned().ok_or("no command given")?;
    let mut cli = Cli {
        command,
        argv: Vec::new(),
        runs: 30,
        only: None,
        skip: Vec::new(),
        combined: true,
        alpha: 0.05,
        timeout: Duration::from_secs(60),
        trial_seed: None,
        baseline_seed: 1,
        seed_env: None,
        copies: 4,
        faketime_lib: None,
        cache_dir: None,
        json: None,
        keep: false,
        quiet: false,
    };
    fn value<'a>(it: &mut std::slice::Iter<'a, String>, flag: &str) -> Result<&'a str, String> {
        it.next()
            .map(String::as_str)
            .ok_or_else(|| format!("{flag} needs a value"))
    }
    fn num<T: std::str::FromStr>(s: &str, flag: &str) -> Result<T, String> {
        s.parse()
            .map_err(|_| format!("{flag}: not a valid number: {s:?}"))
    }
    while let Some(a) = it.next() {
        match a.as_str() {
            "--" => {
                cli.argv = it.by_ref().cloned().collect();
                break;
            }
            "--runs" => cli.runs = num(value(&mut it, a)?, a)?,
            "--factors" => cli.only = Some(parse_factors(value(&mut it, a)?)?),
            "--skip" => cli.skip = parse_factors(value(&mut it, a)?)?,
            "--no-combined" => cli.combined = false,
            "--alpha" => cli.alpha = num(value(&mut it, a)?, a)?,
            "--timeout" => cli.timeout = parse_timeout(value(&mut it, a)?)?,
            "--trial-seed" => cli.trial_seed = Some(num(value(&mut it, a)?, a)?),
            "--baseline-seed" => cli.baseline_seed = num(value(&mut it, a)?, a)?,
            "--seed-env" => cli.seed_env = Some(value(&mut it, a)?.to_string()),
            "--copies" => cli.copies = num(value(&mut it, a)?, a)?,
            "--faketime-lib" => cli.faketime_lib = Some(PathBuf::from(value(&mut it, a)?)),
            "--cache-dir" => cli.cache_dir = Some(PathBuf::from(value(&mut it, a)?)),
            "--json" => cli.json = Some(PathBuf::from(value(&mut it, a)?)),
            "--keep" => cli.keep = true,
            "--quiet" => cli.quiet = true,
            other => return Err(format!("unknown option {other:?}")),
        }
    }
    if cli.runs < 1 {
        return Err("--runs must be at least 1".into());
    }
    if !(cli.alpha > 0.0 && cli.alpha < 1.0) {
        return Err("--alpha must be between 0 and 1".into());
    }
    if let Some(name) = &cli.seed_env {
        if name.is_empty() || name.contains(['=', '\0']) {
            return Err(format!(
                "--seed-env needs an environment variable name without '=', not {name:?}"
            ));
        }
        if trial::RESERVED_ENV.contains(&name.as_str()) {
            return Err(format!(
                "--seed-env cannot be {name}: Flake Court sets that variable itself"
            ));
        }
    }
    if let Some(only) = &cli.only {
        if only.iter().all(|f| cli.skip.contains(f)) {
            return Err("--factors and --skip leave no factor left to try".into());
        }
    }
    if !(2..=MAX_COPIES).contains(&cli.copies) {
        return Err(format!("--copies must be between 2 and {MAX_COPIES}"));
    }
    Ok(cli)
}

fn default_cache_dir() -> PathBuf {
    if let Some(x) = std::env::var_os("XDG_CACHE_HOME").filter(|x| !x.is_empty()) {
        return PathBuf::from(x).join("flake-court");
    }
    if let Some(h) = std::env::var_os("HOME").filter(|x| !x.is_empty()) {
        return PathBuf::from(h).join(".cache").join("flake-court");
    }
    std::env::temp_dir().join("flake-court-cache")
}

/// Check that a run in a new network namespace starts, sees only loopback, and
/// can use loopback.
fn probe_network(work: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let spec = runner::RunSpec {
        argv: vec![exe.display().to_string(), "__netprobe".into()],
        set_env: vec![],
        remove_env: vec![],
        timeout: Duration::from_secs(10),
        log: work.join("netprobe.log"),
        isolate_network: true,
    };
    let out = runner::run(&spec);
    if out.exit.passed() {
        Ok(())
    } else {
        let why = runner::tail(&spec.log, 1);
        Err(format!(
            "could not cut the network without privileges ({}{})",
            out.exit.describe(),
            if why.is_empty() {
                String::new()
            } else {
                format!(": {why}")
            }
        ))
    }
}

/// Runs inside the namespace: only `lo` may exist, and it must work.
fn netprobe() -> ExitCode {
    let dev = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
    let names: Vec<&str> = dev
        .lines()
        .skip(2)
        .filter_map(|l| l.split(':').next())
        .map(str::trim)
        .collect();
    if names != ["lo"] {
        eprintln!("interfaces in the namespace: {names:?}");
        return ExitCode::from(1);
    }
    if let Err(e) = std::net::TcpListener::bind("127.0.0.1:0") {
        eprintln!("loopback unusable: {e}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// `p` as an absolute path. Paths that reach a run's environment (LOCPATH,
/// LD_PRELOAD, TMPDIR) must not depend on its working directory: a test that
/// changes directory would lose them and quietly run without the factor.
fn absolute(p: PathBuf) -> PathBuf {
    std::path::absolute(&p).unwrap_or(p)
}

/// What the machine allows of each factor `wanted` names. A factor left out
/// is not probed at all: the locale probe can compile locales with localedef,
/// which takes seconds and writes megabytes into the cache.
fn capabilities(cli: &Cli, work: &Path, wanted: impl Fn(Factor) -> bool) -> Capabilities {
    let probe = |f: Factor| -> Result<(), String> {
        if wanted(f) {
            Ok(())
        } else {
            Err(report::LEFT_OUT.into())
        }
    };
    let cache = absolute(cli.cache_dir.clone().unwrap_or_else(default_cache_dir));
    Capabilities {
        seed: probe(Factor::Seed)
            .and_then(|()| factors::seed_capability(&cli.argv, cli.seed_env.as_deref())),
        order: probe(Factor::Order).and_then(|()| factors::order_capability(&cli.argv)),
        locale: probe(Factor::Locale).and_then(|()| factors::find_locales(&cache)),
        clock: probe(Factor::Clock)
            .and_then(|()| factors::find_faketime(cli.faketime_lib.as_deref()).map(absolute)),
        network: probe(Factor::Network).and_then(|()| probe_network(work)),
    }
}

/// Whether the command line leaves factor `f` in the trial.
fn wanted(cli: &Cli, f: Factor) -> bool {
    cli.only.as_ref().is_none_or(|o| o.contains(&f)) && !cli.skip.contains(&f)
}

fn chosen_factors(cli: &Cli, caps: &Capabilities) -> Vec<Factor> {
    factors::ALL
        .into_iter()
        .filter(|&f| wanted(cli, f))
        .filter(|f| caps.availability(*f).is_ok())
        .collect()
}

fn print_probe(caps: &Capabilities) {
    println!("Factors on this machine:");
    for f in factors::ALL {
        match caps.availability(f) {
            Ok(()) => {
                let extra = match f {
                    Factor::Locale => caps.locale.as_ref().map_or(String::new(), |l| {
                        let compiled = if l.compiled.is_empty() {
                            String::new()
                        } else {
                            format!("; compiled with localedef: {}", l.compiled.join(", "))
                        };
                        format!(" ({}{})", l.names.join(", "), compiled)
                    }),
                    Factor::Clock => caps
                        .clock
                        .as_ref()
                        .map_or(String::new(), |p| format!(" ({})", p.display())),
                    _ => String::new(),
                };
                println!("  {:<9} yes{}: {}", f.name(), extra, f.change());
            }
            Err(why) => println!("  {:<9} no: {}", f.name(), why),
        }
    }
}

fn main() -> ExitCode {
    // The report and the JSON record every argument as text, so one that is
    // not UTF-8 is refused here rather than left to panic in std::env::args.
    let mut args: Vec<String> = Vec::new();
    for (i, a) in std::env::args_os().skip(1).enumerate() {
        match a.into_string() {
            Ok(a) => args.push(a),
            Err(a) => {
                eprintln!(
                    "flake-court: argument {} is not valid UTF-8 ({a:?}); the report records every argument as text",
                    i + 1
                );
                return ExitCode::from(2);
            }
        }
    }
    match args.first().map(String::as_str) {
        Some("__netprobe") => return netprobe(),
        Some("--help") | Some("-h") | Some("help") | None => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some("--version") | Some("-V") => {
            println!("flake-court {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    // `trial --help` asks about the options; after `--`, it is the test's own.
    if args
        .iter()
        .skip(1)
        .take_while(|a| *a != "--")
        .any(|a| a == "--help" || a == "-h")
    {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let cli = match parse_cli(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("flake-court: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let work =
        absolute(std::env::temp_dir().join(format!("flake-court-{}-{stamp}", std::process::id())));
    if let Err(e) = std::fs::create_dir_all(&work) {
        eprintln!("flake-court: cannot create {}: {e}", work.display());
        return ExitCode::from(1);
    }
    runner::catch_interrupts();
    let code = match cli.command.as_str() {
        "probe" => {
            let caps = capabilities(&cli, &work, |_| true);
            if runner::interrupted() {
                interrupted_exit(false)
            } else {
                print_probe(&caps);
                ExitCode::SUCCESS
            }
        }
        "trial" => run_trial(&cli, &work),
        other => {
            eprintln!("flake-court: unknown command {other:?}\n\n{USAGE}");
            ExitCode::from(2)
        }
    };
    if cli.keep {
        eprintln!("flake-court: run directories kept in {}", work.display());
    } else {
        let _ = std::fs::remove_dir_all(&work);
    }
    code
}

/// Exit status after SIGINT, SIGTERM or SIGHUP, as a shell reports Ctrl-C.
const EXIT_INTERRUPTED: u8 = 130;

fn interrupted_exit(progress: bool) -> ExitCode {
    print_interrupted(progress);
    ExitCode::from(EXIT_INTERRUPTED)
}

fn print_interrupted(progress: bool) {
    if progress {
        eprintln!();
    }
    eprintln!("flake-court: interrupted; the running test was stopped and no verdict is given");
}

fn run_trial(cli: &Cli, work: &Path) -> ExitCode {
    if cli.argv.is_empty() {
        eprintln!("flake-court: give the test command after --\n\n{USAGE}");
        return ExitCode::from(2);
    }
    // Open the JSON file before any run, so a mistyped path costs nothing. It is
    // not truncated yet: a trial that ends without a verdict must leave an
    // earlier report at that path as it was.
    let mut json_file = match &cli.json {
        Some(path) => {
            let existed = path.exists();
            match std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
            {
                Ok(f) => Some((path, f, existed)),
                Err(e) => {
                    eprintln!("flake-court: cannot write {}: {e}", path.display());
                    return ExitCode::from(1);
                }
            }
        }
        None => None,
    };
    let caps = capabilities(cli, work, |f| wanted(cli, f));
    if runner::interrupted() {
        discard_json(&mut json_file);
        return interrupted_exit(false);
    }
    let chosen = chosen_factors(cli, &caps);
    let trial_seed = cli.trial_seed.unwrap_or_else(|| {
        let mut s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        factors::splitmix64(&mut s) % 1_000_000
    });
    let progress = !cli.quiet && unsafe { libc::isatty(2) } == 1;
    let cfg = trial::Config {
        argv: cli.argv.clone(),
        runs: cli.runs,
        factors: chosen.clone(),
        timeout: cli.timeout,
        trial_seed,
        baseline_seed: cli.baseline_seed,
        seed_env: cli.seed_env.clone(),
        copies: cli.copies,
        stagger: Duration::from_millis(50),
        hogs_per_core: 4,
        work_dir: work.to_path_buf(),
        progress,
        keep: cli.keep,
    };
    let arms = trial::plan_arms(&chosen, cli.combined);
    let result = match trial::run_trial(&cfg, &caps, &arms) {
        Ok(r) => r,
        Err(trial::Aborted::CannotStart(e)) => {
            discard_json(&mut json_file);
            eprintln!("flake-court: {e}");
            return ExitCode::from(1);
        }
        Err(trial::Aborted::Interrupted) => {
            discard_json(&mut json_file);
            return interrupted_exit(cfg.progress);
        }
    };
    ExitCode::from(publish(
        &cfg,
        &caps,
        &result,
        cli.alpha,
        json_file,
        runner::interrupted,
    ))
}

/// The `--json` file opened before the trial: its path, the open file, and
/// whether a file was already there.
type JsonOut<'a> = (&'a PathBuf, std::fs::File, bool);

/// A trial that ends without a verdict leaves no empty evidence file behind,
/// and removes only a file it created itself.
fn discard_json(f: &mut Option<JsonOut>) {
    if let Some((path, _, false)) = f.take() {
        let _ = std::fs::remove_file(path);
    }
}

/// Judge the finished trial, then print the text report and write the JSON
/// one. An interrupt that arrives while the reports are prepared still means
/// no verdict: nothing is printed and an earlier JSON report is left as it was.
/// Returns the exit status.
fn publish(
    cfg: &trial::Config,
    caps: &Capabilities,
    result: &trial::TrialResult,
    alpha: f64,
    mut json_file: Option<JsonOut>,
    interrupted: impl Fn() -> bool,
) -> u8 {
    let judgement = report::judge_trial(cfg, caps, result, alpha);
    let text = report::render_text(cfg, &judgement, result);
    let json = json_file
        .as_ref()
        .map(|_| report::render_json(cfg, &judgement, result));
    if interrupted() {
        discard_json(&mut json_file);
        print_interrupted(false);
        return EXIT_INTERRUPTED;
    }
    print!("{text}");
    if let (Some((path, mut file, _)), Some(json)) = (json_file, json) {
        let written = file
            .set_len(0)
            .and_then(|()| std::io::Write::write_all(&mut file, json.as_bytes()));
        if let Err(e) = written {
            eprintln!("flake-court: cannot write {}: {e}", path.display());
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_a_full_command_line() {
        let cli = parse_cli(&args(&[
            "trial",
            "--runs",
            "12",
            "--factors",
            "seed,tz",
            "--skip",
            "tz",
            "--alpha",
            "0.01",
            "--timeout",
            "2.5",
            "--trial-seed",
            "7",
            "--seed-env",
            "PYTHONHASHSEED",
            "--json",
            "out.json",
            "--",
            "python3",
            "t.py",
            "{seed}",
        ]))
        .unwrap();
        assert_eq!(cli.runs, 12);
        assert_eq!(cli.only, Some(vec![Factor::Seed, Factor::Tz]));
        assert_eq!(cli.skip, vec![Factor::Tz]);
        assert_eq!(cli.alpha, 0.01);
        assert_eq!(cli.timeout, Duration::from_millis(2500));
        assert_eq!(cli.trial_seed, Some(7));
        assert_eq!(cli.seed_env.as_deref(), Some("PYTHONHASHSEED"));
        assert_eq!(cli.argv, args(&["python3", "t.py", "{seed}"]));
    }

    #[test]
    fn arguments_after_the_separator_are_left_alone() {
        let cli = parse_cli(&args(&["trial", "--", "t", "--runs", "x"])).unwrap();
        assert_eq!(cli.runs, 30);
        assert_eq!(cli.argv, args(&["t", "--runs", "x"]));
    }

    #[test]
    fn bad_input_is_refused() {
        assert!(parse_cli(&args(&["trial", "--runs", "x"])).is_err());
        assert!(parse_cli(&args(&["trial", "--runs", "0"])).is_err());
        assert!(parse_cli(&args(&["trial", "--alpha", "2"])).is_err());
        assert!(parse_cli(&args(&["trial", "--factors", "weather"])).is_err());
        assert!(parse_cli(&args(&["trial", "--copies", "1"])).is_err());
        assert!(parse_cli(&args(&["trial", "--frobnicate"])).is_err());
    }

    #[test]
    fn copies_are_bounded() {
        assert!(parse_cli(&args(&["trial", "--copies", "64"])).is_ok());
        let e = parse_cli(&args(&["trial", "--copies", "4000"])).unwrap_err();
        assert_eq!(e, "--copies must be between 2 and 64");
    }

    #[test]
    fn a_seed_variable_must_be_a_usable_name() {
        // An empty name or one with '=' would make the seed factor look
        // available while the seed reaches no variable the test can read.
        for bad in ["", "A=B", "A\0B"] {
            let e = parse_cli(&args(&["trial", "--seed-env", bad])).unwrap_err();
            assert!(e.contains("--seed-env"), "{bad:?}: {e}");
        }
        assert!(parse_cli(&args(&["trial", "--seed-env", "PYTHONHASHSEED"])).is_ok());
    }

    #[test]
    fn a_seed_variable_cannot_be_one_flake_court_sets_itself() {
        // The seed would overwrite the run mark that cleanup looks for, or a
        // factor's own setting, so a run would differ from its recorded settings.
        for name in trial::RESERVED_ENV {
            let e = parse_cli(&args(&["trial", "--seed-env", name])).unwrap_err();
            assert!(e.contains("Flake Court sets"), "{name}: {e}");
        }
        assert!(trial::RESERVED_ENV.contains(&"FLAKE_COURT_RUN"));
        // The seed variable Flake Court always sets holds the seed anyway.
        assert!(parse_cli(&args(&["trial", "--seed-env", "FLAKE_COURT_SEED"])).is_ok());
    }

    #[test]
    fn skipping_every_chosen_factor_is_refused() {
        let e = parse_cli(&args(&["trial", "--factors", "tz", "--skip", "tz"])).unwrap_err();
        assert!(e.contains("no factor left to try"), "{e}");
        assert!(parse_cli(&args(&["trial", "--factors", "tz,seed", "--skip", "tz"])).is_ok());
    }

    #[test]
    fn bad_timeouts_are_refused_not_a_panic() {
        for bad in ["0", "-1", "nan", "inf", "1e30", "soon"] {
            let e = parse_cli(&args(&["trial", "--timeout", bad])).unwrap_err();
            assert!(
                e.contains("--timeout must be a positive number"),
                "{bad}: {e}"
            );
        }
        let cli = parse_cli(&args(&["trial", "--timeout", "0.25"])).unwrap();
        assert_eq!(cli.timeout, Duration::from_millis(250));
    }

    fn finished_trial() -> (trial::Config, Capabilities, trial::TrialResult) {
        let cfg = trial::Config {
            argv: args(&["t", "{seed}"]),
            runs: 1,
            factors: vec![Factor::Seed],
            timeout: Duration::from_secs(1),
            trial_seed: 1,
            baseline_seed: 1,
            seed_env: None,
            copies: 2,
            stagger: Duration::ZERO,
            hogs_per_core: 1,
            work_dir: std::env::temp_dir(),
            progress: false,
            keep: false,
        };
        let caps = Capabilities {
            seed: Ok(()),
            order: Err("no".into()),
            locale: Err("no".into()),
            clock: Err("no".into()),
            network: Err("no".into()),
        };
        let arms = trial::plan_arms(&cfg.factors, false)
            .into_iter()
            .enumerate()
            .map(|(ai, arm)| trial::ArmResult {
                runs: vec![trial::RunRecord {
                    index: 0,
                    settings: trial::settings_for(&cfg, &caps, &arm, ai, 0),
                    exit: runner::Exit::Code(0),
                    millis: 1,
                    log: PathBuf::new(),
                }],
                arm,
            })
            .collect();
        let result = trial::TrialResult {
            arms,
            stopped_early: false,
        };
        (cfg, caps, result)
    }

    fn open_report(path: &PathBuf) -> JsonOut<'_> {
        let existed = path.exists();
        let f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap();
        (path, f, existed)
    }

    #[test]
    fn an_interrupt_while_the_report_is_prepared_gives_no_verdict() {
        let (cfg, caps, result) = finished_trial();
        let dir = std::env::temp_dir().join(format!("fc-publish-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.json");
        std::fs::write(&path, "earlier report").unwrap();
        let code = publish(&cfg, &caps, &result, 0.05, Some(open_report(&path)), || {
            true
        });
        assert_eq!(code, EXIT_INTERRUPTED);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "earlier report");
        // Without the interrupt the same trial publishes its report.
        let code = publish(&cfg, &caps, &result, 0.05, Some(open_report(&path)), || {
            false
        });
        assert_eq!(code, 0);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("\"tool\": \"flake-court\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_timeout_too_small_to_represent_is_refused() {
        // Positive, but below one nanosecond: it converts to a zero Duration,
        // which would count every run as timed out at once.
        for tiny in ["1e-20", "0.0000000001"] {
            let e = parse_cli(&args(&["trial", "--timeout", tiny])).unwrap_err();
            assert!(
                e.contains("--timeout must be a positive number"),
                "{tiny}: {e}"
            );
        }
        let cli = parse_cli(&args(&["trial", "--timeout", "0.000000001"])).unwrap();
        assert_eq!(cli.timeout, Duration::from_nanos(1));
    }
}
