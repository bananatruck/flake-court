//! The factors a trial can vary, and what this machine allows of them.
//!
//! Nothing here assumes: every factor that depends on the machine is probed, and
//! a factor that cannot be tried says why.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Factor {
    Seed,
    Order,
    Tz,
    Locale,
    Clock,
    Cpu,
    Parallel,
    Tmp,
    Network,
}

pub const ALL: [Factor; 9] = [
    Factor::Seed,
    Factor::Order,
    Factor::Tz,
    Factor::Locale,
    Factor::Clock,
    Factor::Cpu,
    Factor::Parallel,
    Factor::Tmp,
    Factor::Network,
];

impl Factor {
    pub fn name(self) -> &'static str {
        match self {
            Factor::Seed => "seed",
            Factor::Order => "order",
            Factor::Tz => "tz",
            Factor::Locale => "locale",
            Factor::Clock => "clock",
            Factor::Cpu => "cpu",
            Factor::Parallel => "parallel",
            Factor::Tmp => "tmp",
            Factor::Network => "network",
        }
    }

    pub fn parse(s: &str) -> Option<Factor> {
        ALL.into_iter().find(|f| f.name() == s)
    }

    /// What the factor arm changes, for the report.
    pub fn change(self) -> &'static str {
        match self {
            Factor::Seed => "a new random seed per run instead of a fixed one",
            Factor::Order => "{order} = reverse instead of forward",
            Factor::Tz => "time zones far from UTC instead of TZ=UTC",
            Factor::Locale => "non-C locales instead of LC_ALL=C",
            Factor::Clock => "a fake wall clock at calendar edges instead of real time",
            Factor::Cpu => "busy threads on every core while the test runs",
            Factor::Parallel => "other copies of the test already running",
            Factor::Tmp => "one TMPDIR shared by every run instead of a fresh one",
            Factor::Network => "no network: a namespace with only loopback",
        }
    }
}

/// Time zones as POSIX TZ strings, so they work without a zone database. The
/// sign in a POSIX TZ string is inverted: `<+14>-14` is fourteen hours ahead.
pub const TIME_ZONES: [&str; 4] = ["<+14>-14", "<-0330>3:30", "<+0545>-5:45", "<-11>11"];

/// Start times for the fake clock, in libfaketime's "@" format (start at this
/// time, then run normally). Each sits ten seconds before a calendar edge, or
/// before 2038-01-19 03:14:08 UTC, where a signed 32-bit time_t overflows.
pub const FAKE_TIMES: [&str; 4] = [
    "@2027-01-31 23:59:50",
    "@2028-02-29 23:59:50",
    "@2026-12-31 23:59:50",
    "@2038-01-19 03:13:58",
];

/// Locales worth trying, in order of preference: decimal comma, dotless i,
/// non-ASCII grouping.
pub const PREFERRED_LOCALES: [&str; 3] = ["de_DE.UTF-8", "tr_TR.UTF-8", "fr_FR.UTF-8"];

/// Usual install locations of libfaketime.
pub const FAKETIME_PATHS: [&str; 5] = [
    "/usr/lib/x86_64-linux-gnu/faketime/libfaketime.so.1",
    "/usr/lib/aarch64-linux-gnu/faketime/libfaketime.so.1",
    "/usr/lib/faketime/libfaketime.so.1",
    "/usr/lib64/faketime/libfaketime.so.1",
    "/usr/local/lib/faketime/libfaketime.so.1",
];

/// What this machine and command allow, decided once before the trial.
#[derive(Clone, Debug)]
pub struct Capabilities {
    pub seed: Result<(), String>,
    pub order: Result<(), String>,
    pub locale: Result<LocaleSet, String>,
    pub clock: Result<PathBuf, String>,
    pub network: Result<(), String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocaleSet {
    pub names: Vec<String>,
    /// Where compiled locales live; set as LOCPATH only for those, because a
    /// LOCPATH hides the system's installed locales.
    pub locpath: Option<PathBuf>,
    pub compiled: Vec<String>,
}

impl Capabilities {
    pub fn availability(&self, f: Factor) -> Result<(), String> {
        let unit = |r: &Result<(), String>| r.clone();
        match f {
            Factor::Seed => unit(&self.seed),
            Factor::Order => unit(&self.order),
            Factor::Locale => self.locale.as_ref().map(|_| ()).map_err(Clone::clone),
            Factor::Clock => self.clock.as_ref().map(|_| ()).map_err(Clone::clone),
            Factor::Network => unit(&self.network),
            Factor::Tz | Factor::Cpu | Factor::Parallel | Factor::Tmp => Ok(()),
        }
    }
}

/// Whether the command gives Flake Court somewhere to put a seed.
pub fn seed_capability(argv: &[String], seed_env: Option<&str>) -> Result<(), String> {
    if seed_env.is_some() || argv.iter().any(|a| a.contains("{seed}")) {
        Ok(())
    } else {
        Err("the command has no {seed} placeholder and no --seed-env was given".into())
    }
}

pub fn order_capability(argv: &[String]) -> Result<(), String> {
    if argv.iter().any(|a| a.contains("{order}")) {
        Ok(())
    } else {
        Err("the command has no {order} placeholder".into())
    }
}

/// Find a libfaketime-compatible library: the explicit path if given, otherwise
/// the usual install locations.
pub fn find_faketime(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return if p.is_file() {
            Ok(p.to_path_buf())
        } else {
            Err(format!("--faketime-lib {} does not exist", p.display()))
        };
    }
    FAKETIME_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .ok_or_else(|| {
            "no fake-time library found (install libfaketime, or pass --faketime-lib)".into()
        })
}

/// Pick non-C locales from `locale -a` output, preferred ones first, at most 3.
pub fn pick_installed_locales(locale_a: &str) -> Vec<String> {
    let installed: Vec<&str> = locale_a
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| {
            let base = l.split('.').next().unwrap_or("");
            base != "C" && base != "POSIX"
        })
        .collect();
    let mut picked: Vec<String> = Vec::new();
    for want in PREFERRED_LOCALES {
        if let Some(have) = installed.iter().find(|h| same_locale(h, want)) {
            picked.push(have.to_string());
        }
    }
    for have in &installed {
        if picked.len() >= 3 {
            break;
        }
        // Prefer UTF-8 locales that differ from English in number formatting
        // when possible, but any non-C locale is a real change.
        if !picked.iter().any(|p| p == have)
            && have.to_lowercase().replace('-', "").contains("utf8")
        {
            picked.push(have.to_string());
        }
    }
    picked.truncate(3);
    picked
}

fn same_locale(a: &str, b: &str) -> bool {
    let normal = |s: &str| s.to_lowercase().replace("utf-8", "utf8");
    normal(a) == normal(b)
}

/// The files of a compiled locale; glibc loads a locale for `LC_ALL` only
/// when it finds every one of them.
const LOCALE_FILES: [&str; 12] = [
    "LC_ADDRESS",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_IDENTIFICATION",
    "LC_MEASUREMENT",
    "LC_MESSAGES/SYS_LC_MESSAGES",
    "LC_MONETARY",
    "LC_NAME",
    "LC_NUMERIC",
    "LC_PAPER",
    "LC_TELEPHONE",
    "LC_TIME",
];

/// Whether `dir` holds a whole compiled locale.
fn locale_complete(dir: &Path) -> bool {
    LOCALE_FILES
        .iter()
        .all(|f| std::fs::metadata(dir.join(f)).is_ok_and(|m| m.is_file() && m.len() > 0))
}

/// Compile one locale with `localedef` into `dir` (no privileges needed) unless
/// it is already there. True when the whole locale is there afterwards. It is
/// compiled beside its place and moved in only when complete, so an
/// interrupted compile, or another trial compiling at the same time, never
/// leaves a locale that glibc cannot load where the next trial would use it.
fn compile_locale(dir: &Path, name: &str) -> bool {
    let (lang, charset) = name.split_once('.').unwrap_or((name, "UTF-8"));
    let target = dir.join(name);
    if locale_complete(&target) {
        return true;
    }
    if !Path::new("/usr/share/i18n/locales").join(lang).is_file() {
        return false;
    }
    let _ = std::fs::create_dir_all(dir);
    let partial = dir.join(format!(".{name}.partial-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&partial);
    // localedef exits non-zero for some harmless warnings, so success is judged
    // by the files it wrote.
    let _ = Command::new("localedef")
        .args(["-i", lang, "-f", charset])
        .arg(&partial)
        .output();
    if locale_complete(&partial) && !locale_complete(&target) {
        let _ = std::fs::remove_dir_all(&target);
        let _ = std::fs::rename(&partial, &target);
    }
    let _ = std::fs::remove_dir_all(&partial);
    locale_complete(&target)
}

/// Locales for the locale factor. de_DE.UTF-8 and tr_TR.UTF-8 are wanted in
/// every trial, because they break the most assumptions (decimal comma, dotless
/// i); each is taken from the installed locales or, failing that, compiled into
/// `cache`. Other installed locales fill the set up to three.
pub fn find_locales(cache: &Path) -> Result<LocaleSet, String> {
    let listing = Command::new("locale")
        .arg("-a")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let installed = pick_installed_locales(&listing);
    let dir = cache.join("locales");
    let mut names = Vec::new();
    let mut compiled = Vec::new();
    for want in &PREFERRED_LOCALES[..2] {
        if let Some(have) = installed.iter().find(|h| same_locale(h, want)) {
            names.push(have.clone());
        } else if compile_locale(&dir, want) {
            names.push(want.to_string());
            compiled.push(want.to_string());
        }
    }
    for have in installed {
        if names.len() >= 3 {
            break;
        }
        if !names.iter().any(|n| same_locale(n, &have)) {
            names.push(have);
        }
    }
    if names.is_empty() {
        Err("no non-C locale is installed, and none could be compiled with localedef".into())
    } else {
        Ok(LocaleSet {
            names,
            locpath: (!compiled.is_empty()).then_some(dir),
            compiled,
        })
    }
}

/// Fill `{seed}` and `{order}` in every argument.
pub fn fill_placeholders(argv: &[String], seed: u64, order: &str) -> Vec<String> {
    argv.iter()
        .map(|a| {
            a.replace("{seed}", &seed.to_string())
                .replace("{order}", order)
        })
        .collect()
}

/// SplitMix64: a small, well-known generator, so a trial seed reproduces the
/// same factor values on any machine.
pub fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn names_round_trip() {
        for f in ALL {
            assert_eq!(Factor::parse(f.name()), Some(f));
        }
        assert_eq!(Factor::parse("weather"), None);
    }

    #[test]
    fn placeholders_are_filled_inside_arguments() {
        let out = fill_placeholders(&v(&["run", "--seed={seed}", "{order}", "x"]), 42, "reverse");
        assert_eq!(out, v(&["run", "--seed=42", "reverse", "x"]));
    }

    #[test]
    fn seed_needs_a_place_to_go() {
        assert!(seed_capability(&v(&["t", "{seed}"]), None).is_ok());
        assert!(seed_capability(&v(&["t"]), Some("PYTHONHASHSEED")).is_ok());
        assert!(seed_capability(&v(&["t"]), None).is_err());
        assert!(order_capability(&v(&["t", "--order={order}"])).is_ok());
        assert!(order_capability(&v(&["t"])).is_err());
    }

    #[test]
    fn locale_picking_skips_c_and_prefers_tricky_ones() {
        let listing = "C\nC.utf8\nPOSIX\nen_US.utf8\nde_DE.utf8\ntr_TR.utf8\nja_JP.utf8\n";
        assert_eq!(
            pick_installed_locales(listing),
            v(&["de_DE.utf8", "tr_TR.utf8", "en_US.utf8"])
        );
        assert!(pick_installed_locales("C\nC.utf8\nPOSIX\n").is_empty());
    }

    #[test]
    fn explicit_faketime_path_must_exist() {
        assert!(find_faketime(Some(Path::new("/nonexistent/libfaketime.so.1"))).is_err());
    }

    /// Seconds since the epoch of a UTC "@YYYY-MM-DD HH:MM:SS" time, after
    /// Howard Hinnant's days_from_civil.
    fn epoch(spec: &str) -> i64 {
        let n: Vec<i64> = spec
            .trim_start_matches('@')
            .split(['-', ' ', ':'])
            .map(|x| x.parse().unwrap())
            .collect();
        let (y, m, d) = (n[0] - i64::from(n[1] <= 2), n[1], n[2]);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        days * 86_400 + n[3] * 3600 + n[4] * 60 + n[5]
    }

    #[test]
    fn every_fake_start_time_is_ten_seconds_before_its_edge() {
        // The README promises ten seconds before a month end, a leap day, a
        // year end and the 2038 edge, where a signed 32-bit time_t overflows.
        assert_eq!(epoch("@1970-01-01 00:00:00"), 0);
        let edges = [
            epoch("@2027-02-01 00:00:00"),
            epoch("@2028-03-01 00:00:00"),
            epoch("@2027-01-01 00:00:00"),
            1 << 31,
        ];
        for (start, edge) in FAKE_TIMES.iter().zip(edges) {
            assert_eq!(epoch(start) + 10, edge, "{start}");
        }
    }

    #[test]
    fn splitmix_is_reproducible() {
        let (mut a, mut b) = (7u64, 7u64);
        let xs: Vec<u64> = (0..5).map(|_| splitmix64(&mut a)).collect();
        let ys: Vec<u64> = (0..5).map(|_| splitmix64(&mut b)).collect();
        assert_eq!(xs, ys);
        assert_ne!(xs[0], xs[1]);
    }
}
