//! Running the trial: one baseline arm, one arm per factor, and one arm with
//! every factor at once, interleaved run by run.

use crate::factors::{self, Capabilities, Factor};
use crate::runner::{self, Exit, RunSpec};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Config {
    pub argv: Vec<String>,
    pub runs: u64,
    pub factors: Vec<Factor>,
    pub timeout: Duration,
    pub trial_seed: u64,
    pub baseline_seed: u64,
    pub seed_env: Option<String>,
    pub copies: u32,
    pub stagger: Duration,
    pub hogs_per_core: u32,
    pub work_dir: PathBuf,
    pub progress: bool,
    /// Keep each run's temporary directories (`--keep`); otherwise they are
    /// removed as soon as the run ends.
    pub keep: bool,
}

/// An arm is a set of factors switched on; the baseline has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arm {
    pub name: String,
    pub factors: Vec<Factor>,
}

/// The values one run was given, kept as evidence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub seed: u64,
    pub order: String,
    pub tz: String,
    pub locale: String,
    pub faketime: Option<String>,
    pub cpu_load: bool,
    pub copies: u32,
    pub shared_tmp: bool,
    pub network_off: bool,
}

#[derive(Clone, Debug)]
pub struct RunRecord {
    pub index: u64,
    pub settings: Settings,
    pub exit: Exit,
    pub millis: u128,
    pub log: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ArmResult {
    pub arm: Arm,
    pub runs: Vec<RunRecord>,
}

impl ArmResult {
    pub fn failed(&self) -> u64 {
        self.runs.iter().filter(|r| !r.exit.passed()).count() as u64
    }
    pub fn total(&self) -> u64 {
        self.runs.len() as u64
    }
}

#[derive(Clone, Debug)]
pub struct TrialResult {
    pub arms: Vec<ArmResult>,
    /// Set when the trial stopped because the baseline failed every early run.
    pub stopped_early: bool,
}

/// How many runs of every arm must all fail before the trial gives up on a
/// test that looks broken rather than flaky.
pub const BROKEN_AFTER: u64 = 10;

pub fn plan_arms(factors: &[Factor], combined: bool) -> Vec<Arm> {
    let mut arms = vec![Arm {
        name: "baseline".into(),
        factors: vec![],
    }];
    for &f in factors {
        arms.push(Arm {
            name: f.name().into(),
            factors: vec![f],
        });
    }
    if combined && factors.len() > 1 {
        arms.push(Arm {
            name: "all at once".into(),
            factors: factors.to_vec(),
        });
    }
    arms
}

/// The settings for run `index` of an arm. Values that cycle (time zones,
/// locales, fake times) cycle by run index, so every value gets used.
pub fn settings_for(
    cfg: &Config,
    caps: &Capabilities,
    arm: &Arm,
    arm_index: usize,
    index: u64,
) -> Settings {
    let on = |f: Factor| arm.factors.contains(&f);
    let i = index as usize;
    let seed = if on(Factor::Seed) {
        let mut s = cfg.trial_seed ^ ((arm_index as u64) << 48) ^ index;
        factors::splitmix64(&mut s) % (1 << 32)
    } else {
        cfg.baseline_seed
    };
    let locale = match (&caps.locale, on(Factor::Locale)) {
        (Ok(set), true) => set.names[i % set.names.len()].clone(),
        _ => "C".to_string(),
    };
    Settings {
        seed,
        order: if on(Factor::Order) {
            "reverse"
        } else {
            "forward"
        }
        .into(),
        tz: if on(Factor::Tz) {
            factors::TIME_ZONES[i % factors::TIME_ZONES.len()]
        } else {
            "UTC"
        }
        .into(),
        locale,
        faketime: on(Factor::Clock)
            .then(|| factors::FAKE_TIMES[i % factors::FAKE_TIMES.len()].to_string()),
        cpu_load: on(Factor::Cpu),
        copies: if on(Factor::Parallel) { cfg.copies } else { 1 },
        shared_tmp: on(Factor::Tmp),
        network_off: on(Factor::Network),
    }
}

/// Variables Flake Court sets in every run for its own purposes, which the
/// seed variable must not be: setting the seed there would replace the run mark
/// that cleanup looks for, or a factor's setting, so a run would differ from
/// the settings recorded for it. `FLAKE_COURT_SEED` is not here: it holds the
/// seed anyway.
pub const RESERVED_ENV: [&str; 12] = [
    runner::RUN_MARK,
    "FLAKE_COURT_ORDER",
    "TZ",
    "LC_ALL",
    "LANG",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LOCPATH",
    "LD_PRELOAD",
    "FAKETIME",
    "DONT_FAKE_MONOTONIC",
];

/// Turn settings into the command and environment of one copy.
pub fn spec_for(
    cfg: &Config,
    caps: &Capabilities,
    s: &Settings,
    tmpdir: &Path,
    log: PathBuf,
) -> RunSpec {
    let mut set_env = vec![
        ("TZ".to_string(), s.tz.clone()),
        ("LC_ALL".to_string(), s.locale.clone()),
        ("LANG".to_string(), s.locale.clone()),
        ("FLAKE_COURT_SEED".to_string(), s.seed.to_string()),
        ("FLAKE_COURT_ORDER".to_string(), s.order.clone()),
    ];
    for k in ["TMPDIR", "TMP", "TEMP"] {
        set_env.push((k.to_string(), tmpdir.display().to_string()));
    }
    let mut remove_env = vec!["LANGUAGE".to_string()];
    if let Some(name) = &cfg.seed_env {
        set_env.push((name.clone(), s.seed.to_string()));
    }
    match &caps.locale {
        Ok(set) if set.compiled.contains(&s.locale) => {
            if let Some(p) = &set.locpath {
                set_env.push(("LOCPATH".into(), p.display().to_string()));
            }
        }
        _ => remove_env.push("LOCPATH".into()),
    }
    if let (Some(ft), Ok(lib)) = (&s.faketime, &caps.clock) {
        let mut preload = lib.display().to_string();
        if let Ok(old) = std::env::var("LD_PRELOAD") {
            if !old.is_empty() {
                preload = format!("{preload}:{old}");
            }
        }
        set_env.push(("LD_PRELOAD".into(), preload));
        set_env.push(("FAKETIME".into(), ft.clone()));
        // Keep monotonic clocks real, so timeouts inside the test still work.
        set_env.push(("DONT_FAKE_MONOTONIC".into(), "1".into()));
    } else {
        remove_env.push("FAKETIME".into());
    }
    RunSpec {
        argv: factors::fill_placeholders(&cfg.argv, s.seed, &s.order),
        set_env,
        remove_env,
        timeout: cfg.timeout,
        log,
        isolate_network: s.network_off,
    }
}

/// How to run the test once by hand, outside Flake Court, the way a failing
/// run of a convicted factor ran it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reproduce {
    /// A shell command line, ready to copy: the run's environment and command.
    Command(String),
    /// The factor is not an environment (load, copies, a shared directory, a
    /// namespace), so there is no single command line; what it needs instead.
    Note(String),
}

/// The way to repeat one run with settings `s` by hand, for a convicted factor.
/// The per-run temporary directory is left out: it is deleted when the run ends.
pub fn reproduce(cfg: &Config, caps: &Capabilities, f: Factor, s: &Settings) -> Reproduce {
    let note = |what: String| {
        Reproduce::Note(format!(
            "{} cannot be set by an environment variable: {what}",
            f.name()
        ))
    };
    match f {
        Factor::Cpu => {
            return note("run the test by hand while other work keeps every core busy.".into())
        }
        Factor::Parallel => {
            return note(format!(
                "start {} copies of the test at the same moment.",
                s.copies
            ))
        }
        Factor::Tmp => {
            return note(
                "point TMPDIR at one directory and run the test there again and again.".into(),
            )
        }
        Factor::Network => {
            return note("run the test in a network namespace that has only loopback.".into())
        }
        _ => {}
    }
    let spec = spec_for(cfg, caps, s, Path::new("."), PathBuf::new());
    let mut words = vec!["env".to_string()];
    for k in &spec.remove_env {
        words.push("-u".into());
        words.push(shell_quote(k));
    }
    for (k, v) in &spec.set_env {
        if !matches!(k.as_str(), "TMPDIR" | "TMP" | "TEMP") {
            // Quote the whole assignment: a name may need quoting too.
            words.push(shell_quote(&format!("{k}={v}")));
        }
    }
    words.extend(spec.argv.iter().map(|a| shell_quote(a)));
    Reproduce::Command(words.join(" "))
}

/// A word for a POSIX shell that gives back exactly `w` when pasted, and holds
/// no character that could drive a terminal: as it is when it has no special
/// characters, otherwise in single quotes. Inside single quotes a newline or a
/// tab is plain text, so a multiline script stays portable. Any other control
/// character cannot be written there without printing it raw, so such a word
/// is written in dollar-single-quotes with octal escapes instead (POSIX.1-2024
/// section 2.2.4; bash, zsh and ksh have them, older dash does not).
pub fn shell_quote(w: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:@%+,=".contains(c);
    let raw_ok = |c: char| !c.is_control() || c == '\n' || c == '\t';
    if !w.is_empty() && w.chars().all(plain) {
        w.to_string()
    } else if w.chars().all(raw_ok) {
        format!("'{}'", w.replace('\'', "'\\''"))
    } else {
        let mut o = String::from("$'");
        for c in w.chars() {
            match c {
                '\\' => o.push_str("\\\\"),
                '\'' => o.push_str("\\'"),
                '\n' => o.push_str("\\n"),
                '\t' => o.push_str("\\t"),
                // Three octal digits always: a following digit is never
                // taken into the escape.
                c if c.is_control() => {
                    for b in c.encode_utf8(&mut [0; 4]).bytes() {
                        o.push_str(&format!("\\{b:03o}"));
                    }
                }
                c => o.push(c),
            }
        }
        o.push('\'');
        o
    }
}

/// Busy threads that keep every core loaded until dropped.
struct CpuLoad {
    stop: Arc<AtomicBool>,
    threads: Vec<thread::JoinHandle<()>>,
}

impl CpuLoad {
    fn start(n: usize) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let threads = (0..n)
            .map(|_| {
                let stop = stop.clone();
                thread::spawn(move || {
                    let mut x: u64 = 1;
                    while !stop.load(Ordering::Relaxed) {
                        for _ in 0..10_000 {
                            x = std::hint::black_box(
                                x.wrapping_mul(6364136223846793005).wrapping_add(1),
                            );
                        }
                    }
                })
            })
            .collect();
        CpuLoad { stop, threads }
    }
}

impl Drop for CpuLoad {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

pub fn cores() -> usize {
    thread::available_parallelism().map_or(1, |n| n.get())
}

fn fresh_dir(path: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_dir_all(path);
    std::fs::create_dir_all(path)
}

/// A run's own temporary directories, removed when the run ends however it
/// ends, unless `--keep`: what a test leaves there is not evidence, and kept
/// for the whole trial it would add up over every run of every arm.
struct RunTmp {
    dirs: Vec<PathBuf>,
    keep: bool,
}

impl RunTmp {
    fn add(&mut self, dir: PathBuf) -> PathBuf {
        let _ = std::fs::create_dir_all(&dir);
        self.dirs.push(dir.clone());
        dir
    }
}

impl Drop for RunTmp {
    fn drop(&mut self) {
        if !self.keep {
            for d in &self.dirs {
                let _ = std::fs::remove_dir_all(d);
            }
        }
    }
}

/// Run one observed copy (plus siblings for the parallel factor). Err when the
/// observed copy or a sibling could not be started: such a run is not evidence.
fn run_one(
    cfg: &Config,
    caps: &Capabilities,
    s: &Settings,
    arm_dir: &Path,
    index: u64,
) -> Result<(Exit, u128, PathBuf), String> {
    let run_dir = arm_dir.join(format!("run-{index}"));
    let _ = fresh_dir(&run_dir);
    // Declared before the copies, so it is dropped after they have stopped.
    let mut own_tmp = RunTmp {
        dirs: Vec::new(),
        keep: cfg.keep,
    };
    let tmpdir = if s.shared_tmp {
        let shared = arm_dir.join("shared-tmp");
        let _ = std::fs::create_dir_all(&shared);
        shared
    } else {
        own_tmp.add(run_dir.join("tmp"))
    };
    let _load = s
        .cpu_load
        .then(|| CpuLoad::start(cores() * cfg.hogs_per_core as usize));
    let mut siblings = Vec::new();
    for c in 1..s.copies {
        let sib_tmp = own_tmp.add(run_dir.join(format!("tmp-copy-{c}")));
        let spec = spec_for(
            cfg,
            caps,
            s,
            &sib_tmp,
            run_dir.join(format!("copy-{c}.log")),
        );
        match runner::start(&spec) {
            Ok(r) => siblings.push(r),
            Err(o) => {
                for sib in siblings {
                    sib.kill();
                }
                return Err(format!("parallel copy {c}: {}", o.exit.describe()));
            }
        }
    }
    if !siblings.is_empty() {
        thread::sleep(cfg.stagger);
    }
    let log = run_dir.join("output.log");
    // An observed copy that cannot start ends the run at once: its siblings
    // are stopped rather than waited for.
    let outcome = match runner::start(&spec_for(cfg, caps, s, &tmpdir, log.clone())) {
        Ok(r) => r.wait(),
        Err(o) => {
            for sib in siblings {
                sib.kill();
            }
            return Err(o.exit.describe());
        }
    };
    for sib in siblings {
        let _ = sib.wait();
    }
    if let Exit::SpawnError(_) = outcome.exit {
        return Err(outcome.exit.describe());
    }
    Ok((outcome.exit, outcome.duration.as_millis(), log))
}

/// Why a trial ended without a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Aborted {
    /// A run could not be started; names the arm, the run and the reason.
    CannotStart(String),
    /// Flake Court was interrupted; the running copies have been killed.
    Interrupted,
}

/// Run every arm, interleaved. A command that never ran is not a failure of the
/// test, and an interrupted run is not one either: both end the trial.
pub fn run_trial(cfg: &Config, caps: &Capabilities, arms: &[Arm]) -> Result<TrialResult, Aborted> {
    let mut results: Vec<ArmResult> = arms
        .iter()
        .map(|a| ArmResult {
            arm: a.clone(),
            runs: Vec::new(),
        })
        .collect();
    let mut stopped_early = false;
    for index in 0..cfg.runs {
        if cfg.progress {
            eprint!("\rrun {}/{} of {} arms", index + 1, cfg.runs, arms.len());
        }
        for (ai, arm) in arms.iter().enumerate() {
            let s = settings_for(cfg, caps, arm, ai, index);
            let arm_dir = cfg.work_dir.join(format!("arm-{ai}"));
            let _ = std::fs::create_dir_all(&arm_dir);
            let run = run_one(cfg, caps, &s, &arm_dir, index);
            if runner::interrupted() || matches!(run, Ok((Exit::Interrupted, _, _))) {
                return Err(Aborted::Interrupted);
            }
            let (exit, millis, log) = run.map_err(|why| {
                if cfg.progress {
                    eprintln!();
                }
                Aborted::CannotStart(format!(
                    "could not start the test command ({} arm, run {}): {why}",
                    arm.name,
                    index + 1
                ))
            })?;
            results[ai].runs.push(RunRecord {
                index,
                settings: s,
                exit,
                millis,
                log,
            });
        }
        // Stop only when nothing passes anywhere: if some arm passes, the factor
        // that makes the test pass is itself the finding.
        let base = &results[0];
        let nothing_passed = results.iter().all(|a| a.failed() == a.total());
        if base.total() == BROKEN_AFTER.min(cfg.runs) && nothing_passed {
            stopped_early = true;
            break;
        }
    }
    if cfg.progress {
        eprintln!();
    }
    Ok(TrialResult {
        arms: results,
        stopped_early,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::factors::LocaleSet;

    fn cfg() -> Config {
        Config {
            argv: vec!["t".into(), "{seed}".into(), "{order}".into()],
            runs: 4,
            factors: vec![Factor::Seed, Factor::Tz],
            timeout: Duration::from_secs(5),
            trial_seed: 9,
            baseline_seed: 1,
            seed_env: Some("PYTHONHASHSEED".into()),
            copies: 3,
            stagger: Duration::from_millis(1),
            hogs_per_core: 1,
            work_dir: std::env::temp_dir(),
            progress: false,
            keep: false,
        }
    }

    fn caps() -> Capabilities {
        Capabilities {
            seed: Ok(()),
            order: Ok(()),
            locale: Ok(LocaleSet {
                names: vec!["de_DE.UTF-8".into()],
                locpath: Some("/cache/locales".into()),
                compiled: vec!["de_DE.UTF-8".into()],
            }),
            clock: Err("none".into()),
            network: Ok(()),
        }
    }

    #[test]
    fn arms_are_baseline_then_each_factor_then_all() {
        let arms = plan_arms(&[Factor::Seed, Factor::Tz], true);
        let names: Vec<&str> = arms.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["baseline", "seed", "tz", "all at once"]);
        assert_eq!(plan_arms(&[Factor::Seed], true).len(), 2);
        assert_eq!(plan_arms(&[Factor::Seed, Factor::Tz], false).len(), 3);
    }

    #[test]
    fn baseline_holds_everything_fixed() {
        let c = cfg();
        let base = &plan_arms(&c.factors, true)[0];
        let a = settings_for(&c, &caps(), base, 0, 0);
        let b = settings_for(&c, &caps(), base, 0, 3);
        assert_eq!(a, b);
        assert_eq!(a.seed, 1);
        assert_eq!(a.tz, "UTC");
        assert_eq!(a.locale, "C");
        assert_eq!(a.order, "forward");
        assert_eq!(a.copies, 1);
    }

    #[test]
    fn a_factor_arm_changes_only_its_factor() {
        let c = cfg();
        let arms = plan_arms(&c.factors, true);
        let base = settings_for(&c, &caps(), &arms[0], 0, 2);
        let seed = settings_for(&c, &caps(), &arms[1], 1, 2);
        assert_ne!(seed.seed, base.seed);
        assert_eq!(
            Settings {
                seed: base.seed,
                ..seed.clone()
            },
            base
        );
        let tz = settings_for(&c, &caps(), &arms[2], 2, 2);
        assert_eq!(tz.tz, factors::TIME_ZONES[2]);
        assert_eq!(
            Settings {
                tz: base.tz.clone(),
                ..tz
            },
            base
        );
    }

    #[test]
    fn seeds_differ_by_run_and_reproduce_by_trial_seed() {
        let c = cfg();
        let arm = &plan_arms(&c.factors, true)[1];
        let s0 = settings_for(&c, &caps(), arm, 1, 0).seed;
        let s1 = settings_for(&c, &caps(), arm, 1, 1).seed;
        assert_ne!(s0, s1);
        assert_eq!(s0, settings_for(&c, &caps(), arm, 1, 0).seed);
    }

    #[test]
    fn words_are_quoted_for_the_shell() {
        assert_eq!(shell_quote("de_DE.UTF-8"), "de_DE.UTF-8");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("$HOME"), "'$HOME'");
    }

    #[test]
    fn reproduce_is_the_failing_run_s_environment_and_command() {
        let c = cfg();
        let arm = Arm {
            name: "tz".into(),
            factors: vec![Factor::Tz],
        };
        let s = settings_for(&c, &caps(), &arm, 2, 1);
        let Reproduce::Command(line) = reproduce(&c, &caps(), Factor::Tz, &s) else {
            panic!("tz is an environment variable");
        };
        assert!(line.starts_with("env -u LANGUAGE "), "{line}");
        assert!(
            line.contains(&format!(" {} ", shell_quote(&format!("TZ={}", s.tz)))),
            "{line}"
        );
        assert!(line.contains(" PYTHONHASHSEED=1 "), "{line}");
        assert!(line.ends_with(" t 1 forward"), "{line}");
        assert!(!line.contains("TMPDIR"), "{line}");
        assert!(!line.contains("FLAKE_COURT_RUN"), "{line}");
        let cpu = settings_for(&c, &caps(), &plan_arms(&[Factor::Cpu], false)[1], 1, 0);
        assert!(matches!(
            reproduce(&c, &caps(), Factor::Cpu, &cpu),
            Reproduce::Note(n) if n.starts_with("cpu cannot be set by an environment variable")
        ));
    }

    /// Run a printed command line in a shell and return what it wrote.
    fn run_line(shell: &str, line: &str) -> Vec<u8> {
        let out = std::process::Command::new(shell)
            .args(["-c", line])
            .output()
            .unwrap();
        assert!(out.status.success(), "{line}: {out:?}");
        out.stdout
    }

    #[test]
    fn a_printed_assignment_sets_exactly_the_variable_flake_court_set() {
        // A seed variable whose name has a space: the printed line must still
        // pass it to env as one assignment, not run a program called "MY".
        let mut c = cfg();
        c.seed_env = Some("MY SEED".into());
        c.argv = vec!["env".into()];
        let arm = Arm {
            name: "seed".into(),
            factors: vec![Factor::Seed],
        };
        let s = settings_for(&c, &caps(), &arm, 1, 0);
        let Reproduce::Command(line) = reproduce(&c, &caps(), Factor::Seed, &s) else {
            panic!("seed is an environment variable");
        };
        let env = String::from_utf8(run_line("sh", &line)).unwrap();
        assert!(
            env.lines().any(|l| l == format!("MY SEED={}", s.seed)),
            "{line}\n{env}"
        );
    }

    #[test]
    fn a_printed_word_gives_the_program_the_same_bytes_and_no_control_codes() {
        // Pasted into a shell, each quoted word must give back exactly the
        // argument, and the printed text must hold no control character that
        // could drive the terminal (a newline or tab inside quotes is text).
        let words = [
            "a multiline\nsh -c script\n",
            "tab\there",
            "red \x1b[31m text \x1b[0m",
            "bell\x07 and return\r",
            "c1 \u{9b}2J caf\u{e9}",
            "it's \\ $HOME \"q\" \x1b",
        ];
        for w in words {
            let q = shell_quote(w);
            assert!(
                !q.chars().any(|c| c.is_control() && c != '\n' && c != '\t'),
                "{q:?}"
            );
            let shells: &[&str] = if w.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
                &["bash"]
            } else {
                &["sh", "bash"]
            };
            for shell in shells {
                let got = run_line(shell, &format!("printf %s {q}"));
                assert_eq!(got, w.as_bytes(), "{shell}: {q}");
            }
        }
    }

    #[test]
    fn every_variable_flake_court_sets_is_reserved() {
        // With every factor on and a clock library, the names a run is given,
        // apart from the seed variable, are the reserved ones.
        let mut caps = caps();
        caps.clock = Ok("/lib/fake.so".into());
        let arm = Arm {
            name: "all at once".into(),
            factors: factors::ALL.to_vec(),
        };
        let c = cfg();
        let s = settings_for(&c, &caps, &arm, 1, 0);
        let spec = spec_for(&c, &caps, &s, Path::new("/tmp/x"), "/tmp/x/log".into());
        let mut set: Vec<&str> = spec.set_env.iter().map(|(k, _)| k.as_str()).collect();
        set.push(runner::RUN_MARK);
        set.retain(|k| *k != "FLAKE_COURT_SEED" && Some(*k) != c.seed_env.as_deref());
        for k in set {
            assert!(RESERVED_ENV.contains(&k), "{k} is set but not reserved");
        }
    }

    #[test]
    fn an_observed_copy_that_cannot_start_stops_the_run_at_once() {
        // The parallel sibling starts first, removes the script's execute bit
        // and keeps running; the observed copy then cannot start. That must end
        // the run at once, not after the sibling's timeout.
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("fc-trial-spawn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("t.sh");
        std::fs::write(&script, "#!/bin/sh\nchmod -x \"$0\"\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut c = cfg();
        c.argv = vec![script.display().to_string()];
        c.copies = 2;
        c.stagger = Duration::from_secs(1);
        c.timeout = Duration::from_secs(20);
        let arm = Arm {
            name: "parallel".into(),
            factors: vec![Factor::Parallel],
        };
        let s = settings_for(&c, &caps(), &arm, 1, 0);
        assert_eq!(s.copies, 2);
        let started = std::time::Instant::now();
        let run = run_one(&c, &caps(), &s, &dir, 0);
        assert!(
            matches!(&run, Err(e) if e.starts_with("could not start")),
            "{run:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "took {:?}",
            started.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_s_temporary_directories_are_removed_when_it_ends() {
        // A test that leaves files in TMPDIR would otherwise keep them on disk
        // until the trial ends: every run of every arm, and every parallel
        // copy. The log stays for the report.
        let dir = std::env::temp_dir().join(format!("fc-trial-tmp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut c = cfg();
        c.argv = vec![
            "sh".into(),
            "-c".into(),
            "echo left > \"$TMPDIR/left\"".into(),
        ];
        c.copies = 2;
        let arm = Arm {
            name: "parallel".into(),
            factors: vec![Factor::Parallel],
        };
        let s = settings_for(&c, &caps(), &arm, 1, 0);
        run_one(&c, &caps(), &s, &dir, 0).unwrap();
        assert!(!dir.join("run-0/tmp").exists());
        assert!(!dir.join("run-0/tmp-copy-1").exists());
        assert!(dir.join("run-0/output.log").is_file());
        // With --keep they stay, as the help says.
        c.keep = true;
        run_one(&c, &caps(), &s, &dir, 1).unwrap();
        assert!(dir.join("run-1/tmp/left").is_file());
        assert!(dir.join("run-1/tmp-copy-1/left").is_file());
        // The shared TMPDIR of the tmp factor is the point of that arm: it
        // stays for the next run.
        c.keep = false;
        let arm = Arm {
            name: "tmp".into(),
            factors: vec![Factor::Tmp],
        };
        let s = settings_for(&c, &caps(), &arm, 1, 2);
        run_one(&c, &caps(), &s, &dir, 2).unwrap();
        assert!(dir.join("shared-tmp/left").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spec_sets_the_environment_the_settings_name() {
        let c = cfg();
        let arm = Arm {
            name: "locale".into(),
            factors: vec![Factor::Locale],
        };
        let s = settings_for(&c, &caps(), &arm, 1, 0);
        let spec = spec_for(&c, &caps(), &s, Path::new("/tmp/x"), "/tmp/x/log".into());
        let get = |k: &str| {
            spec.set_env
                .iter()
                .rev()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("LC_ALL"), Some("de_DE.UTF-8"));
        assert_eq!(get("LOCPATH"), Some("/cache/locales"));
        assert_eq!(get("TMPDIR"), Some("/tmp/x"));
        assert_eq!(get("PYTHONHASHSEED"), Some("1"));
        assert_eq!(spec.argv, ["t", "1", "forward"]);
        assert!(!spec.isolate_network);
        assert!(spec.remove_env.contains(&"FAKETIME".to_string()));
    }
}
