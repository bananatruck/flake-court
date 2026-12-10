//! End-to-end trials of the sample tests: each sample is flaky for one known
//! reason, and the trial must convict that factor and no other.
//!
//! Factor values are fixed with --trial-seed, so these tests do not depend on
//! luck for the deterministic samples. The port and deadline samples depend on
//! real scheduling; their parameters leave a wide margin (see the comments).

mod common;

use common::{example, exe, root, scratch, trial};
use std::process::Command;

#[test]
fn seed_sample_convicts_the_seed() {
    let t = trial(
        "seed",
        &["--runs", "30"],
        &["python3", "samples/python/seed_dependent.py", "{seed}"],
    );
    t.assert_only_guilty("seed");
    assert!(t.text.contains("failing seeds: "), "{}", t.text);
}

#[test]
fn order_sample_convicts_the_order() {
    let t = trial(
        "order",
        &["--runs", "20"],
        &["python3", "samples/python/order_dependent.py", "{order}"],
    );
    t.assert_only_guilty("order");
    assert!(t.text.contains("did test_create run first?"), "{}", t.text);
}

#[test]
fn tz_sample_convicts_the_time_zone() {
    let t = trial(
        "tz",
        &["--runs", "20"],
        &["python3", "samples/python/tz_snapshot.py"],
    );
    t.assert_only_guilty("tz");
    assert!(t.text.contains("by TZ: <+14>-14: 5/5 failed"), "{}", t.text);
}

#[test]
fn locale_sample_convicts_the_locale_when_one_is_available() {
    let t = trial(
        "locale",
        &["--runs", "20"],
        &["bash", "samples/shell/locale_decimal.sh"],
    );
    // The sample breaks only where the decimal separator is a comma.
    let comma_locale = [
        "\"locale\": \"de_DE",
        "\"locale\": \"tr_TR",
        "\"locale\": \"fr_FR",
    ]
    .iter()
    .any(|k| t.json.contains(k));
    if !comma_locale {
        eprintln!("no decimal-comma locale available here; skipping the conviction check");
        return;
    }
    t.assert_only_guilty("locale");
    assert!(t.text.contains("1999,00 EUR"), "{}", t.text);
}

#[test]
fn tmp_sample_convicts_the_shared_temp_dir() {
    let t = trial(
        "tmp",
        &["--runs", "20"],
        &["sh", "samples/shell/tmp_leftover.sh"],
    );
    t.assert_only_guilty("tmp");
    assert!(
        t.text
            .contains("first failure at run 2 in the shared TMPDIR"),
        "{}",
        t.text
    );
}

#[test]
fn port_sample_convicts_parallel_copies() {
    // Each copy holds the port for at least 400 ms and the observed copy starts
    // 50 ms after its siblings, so a collision is all but certain.
    let t = trial(
        "port",
        &["--runs", "12", "--factors", "parallel,cpu,tmp,network,tz"],
        &[&example("port_clash")],
    );
    t.assert_only_guilty("parallel");
    // With every factor at once, each copy sits in its own network namespace
    // and so has its own ports: the combined arm should not fail, and the
    // report should say why that does not contradict the verdict.
    if t.verdict("network") != "NOT TRIED" {
        assert_eq!(t.verdict("all at once"), "NOT GUILTY", "{}", t.text);
        assert!(
            t.text.contains("Factors can cancel each other"),
            "{}",
            t.text
        );
    }
}

#[test]
fn month_end_sample_convicts_the_clock_with_a_fake_clock_library() {
    let dir = scratch("clock-lib");
    let lib = dir.join("fake_clock.so");
    let built = Command::new("cc")
        .args(["-shared", "-fPIC", "-O2", "-o"])
        .arg(&lib)
        .arg(root().join("tests/fixtures/fake_clock.c"))
        .arg("-ldl")
        .status();
    match built {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("no C compiler; skipping the clock factor test");
            return;
        }
        // A compiler that rejects the fixture is a broken test, not a skip.
        Err(e) => panic!("could not run cc: {e}"),
        Ok(s) => assert!(
            s.success(),
            "cc could not build the fake clock fixture: {s}"
        ),
    }
    // The baseline runs on the real clock. On the last day of a month (UTC) the
    // sample fails there too, and the clock factor cannot be told apart from
    // the date itself, so there is nothing to check today.
    let today = Command::new(example("month_end")).output().unwrap();
    if !today.status.success() {
        eprintln!("today is the last day of a month; skipping the clock factor test");
        return;
    }
    let lib = lib.display().to_string();
    let t = trial(
        "clock",
        &[
            "--runs",
            "12",
            "--faketime-lib",
            &lib,
            "--factors",
            "clock,tz,tmp,cpu",
        ],
        &[&example("month_end")],
    );
    t.assert_only_guilty("clock");
    assert!(
        t.text.contains("@2038-01-19 03:13:58: 0/3 failed"),
        "{}",
        t.text
    );
    assert!(
        t.text.contains("@2027-01-31 23:59:50: 3/3 failed"),
        "{}",
        t.text
    );
}

#[test]
fn a_broken_test_stops_the_trial() {
    let t = trial("broken", &["--runs", "30", "--factors", "tz"], &["false"]);
    assert!(
        t.text
            .contains("STOPPED: the first 10 runs of every arm failed"),
        "{}",
        t.text
    );
    assert!(t.json.contains("\"stopped_early\": true"));
    // More runs would not help a test that never passes: the rows say the
    // trial stopped, not that there were too few runs.
    assert_eq!(t.verdict("tz"), "NOT JUDGED", "{}", t.text);
    assert!(!t.text.contains("NOT ENOUGH RUNS"), "{}", t.text);
    assert!(
        t.text.contains("first failing run: run 1, exit 1"),
        "{}",
        t.text
    );
}

#[test]
fn a_command_that_cannot_start_is_an_error_not_evidence() {
    // A run that never started says nothing about the test, so it must not be
    // counted as a failure: the trial stops with an error and exit status 1.
    let dir = scratch("missing");
    let json = dir.join("report.json");
    let out = Command::new(exe())
        .args([
            "trial",
            "--quiet",
            "--runs",
            "10",
            "--factors",
            "tz",
            "--json",
        ])
        .arg(&json)
        .args(["--", "/nonexistent/flake-court-sample"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("could not start the test command (baseline arm, run 1)"),
        "{err}"
    );
    assert!(err.contains("No such file or directory"), "{err}");
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("VERDICT"),
        "no verdict may be given"
    );
    assert!(!json.exists(), "no evidence file may be written");
}

#[test]
fn a_stable_test_is_acquitted_on_every_count() {
    let t = trial(
        "stable",
        &["--runs", "15", "--factors", "tz,tmp,cpu"],
        &["true"],
    );
    for f in ["tz", "tmp", "cpu", "all at once"] {
        assert_eq!(t.verdict(f), "NOT GUILTY", "{}", t.text);
    }
    assert!(t
        .text
        .contains("VERDICT: no factor convicted and no failure with nothing varied"));
}

#[test]
fn too_few_runs_cannot_tell() {
    let t = trial(
        "few",
        &["--runs", "3", "--factors", "tz,tmp"],
        &["python3", "samples/python/tz_snapshot.py"],
    );
    assert_eq!(t.verdict("tz"), "NOT ENOUGH RUNS TO TELL", "{}", t.text);
    assert!(t.text.contains("use more --runs"), "{}", t.text);
}

#[test]
fn the_network_factor_really_cuts_the_network() {
    // Passes only when the run sees no interface but loopback, so with the
    // factor it should fail less, never more.
    let script = "test \"$(tail -n +3 /proc/net/dev | wc -l)\" -le 1";
    let t = trial(
        "network",
        &["--runs", "10", "--factors", "network"],
        &["sh", "-c", script],
    );
    match t.verdict("network").as_str() {
        "NOT TRIED" => eprintln!("network factor unavailable here; nothing to check"),
        // A machine with only loopback passes either way.
        "NOT GUILTY" => assert!(t.json.contains("\"failed\": 0")),
        v => assert_eq!(v, "FAILS LESS WITH IT", "{}", t.text),
    }
}

#[test]
fn json_report_is_valid_and_complete() {
    let t = trial(
        "json",
        &["--runs", "4", "--factors", "seed,tz"],
        &["python3", "samples/python/seed_dependent.py", "{seed}"],
    );
    let dir = scratch("json-check");
    let p = dir.join("r.json");
    std::fs::write(&p, &t.json).unwrap();
    let check = "import json,sys; r=json.load(open(sys.argv[1])); \
        assert r['runs_per_arm']==4; \
        assert [a['name'] for a in r['arms']]==['baseline','seed','tz','all at once']; \
        assert all(len(a['runs'])==4 for a in r['arms']); \
        assert len(r['verdicts'])==10";
    let ok = Command::new("python3")
        .args(["-I", "-c", check])
        .arg(&p)
        .status()
        .unwrap();
    assert!(ok.success(), "{}", t.json);
}

#[test]
fn probe_lists_every_factor() {
    let out = Command::new(exe())
        .args(["probe", "--", "t", "{seed}"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    for f in [
        "seed", "order", "tz", "locale", "clock", "cpu", "parallel", "tmp", "network",
    ] {
        assert!(text.contains(&format!("  {f:<9} ")), "{f} missing\n{text}");
    }
    assert!(text.contains("order     no: the command has no {order} placeholder"));
}

#[test]
fn usage_errors_exit_2() {
    let out = Command::new(exe())
        .args(["trial", "--runs", "zero", "--", "true"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = Command::new(exe()).args(["trial"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn help_after_a_command_prints_the_usage() {
    // `trial --help` is how one asks about the options of trial; it used to be
    // refused as an unknown option, with exit status 2.
    for args in [
        &["trial", "--help"][..],
        &["probe", "-h"],
        &["trial", "--runs", "5", "--help"],
    ] {
        let out = Command::new(exe()).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("USAGE:"),
            "{args:?}"
        );
        assert!(out.stderr.is_empty(), "{args:?}: {out:?}");
    }
    // After the separator, --help belongs to the test command.
    let out = Command::new(exe())
        .args([
            "trial",
            "--quiet",
            "--runs",
            "1",
            "--factors",
            "tz",
            "--",
            "true",
            "--help",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("VERDICT"),
        "{out:?}"
    );
}

/// True while `pid` is a live process (a zombie counts as gone).
fn alive(pid: &str) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|rest| !rest.trim_start().starts_with('Z')),
        Err(_) => false,
    }
}

#[test]
fn an_interrupt_stops_the_running_test_and_cleans_up() {
    // Each run sits in its own process group, so Ctrl-C at the terminal reaches
    // only flake-court; it must stop the test it started, remove its run
    // directories and exit with 130.
    let dir = scratch("interrupt");
    let tmp = dir.join("tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let pidfile = dir.join("test.pid");
    let _ = std::fs::remove_file(&pidfile);
    let script = format!("echo $$ > {}; exec sleep 30", pidfile.display());
    let fc = Command::new(exe())
        .args(["trial", "--quiet", "--runs", "5", "--factors", "tz", "--"])
        .args(["sh", "-c", &script])
        .env("TMPDIR", &tmp)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut pid = String::new();
    for _ in 0..1000 {
        pid = std::fs::read_to_string(&pidfile).unwrap_or_default();
        if pid.ends_with('\n') {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let pid = pid.trim().to_string();
    assert!(!pid.is_empty(), "the test never started");
    assert!(alive(&pid));
    let sent = Command::new("kill")
        .args(["-INT", &fc.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    let out = fc.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(130), "{:?} {err}", out.status);
    assert!(err.contains("interrupted"), "{err}");
    assert!(
        !alive(&pid),
        "the test process {pid} outlived the interrupt"
    );
    let left: Vec<_> = std::fs::read_dir(&tmp)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "left behind in TMPDIR: {left:?}");
}

#[test]
fn an_unwritable_json_path_is_refused_before_any_run() {
    let dir = scratch("json-path");
    let marker = dir.join("ran");
    let _ = std::fs::remove_file(&marker);
    let out = Command::new(exe())
        .args(["trial", "--quiet", "--runs", "3", "--factors", "tz"])
        .args(["--json", "/nonexistent/flake-court-dir/report.json", "--"])
        .args(["sh", "-c", &format!("touch {}", marker.display())])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("cannot write /nonexistent/flake-court-dir/report.json"),
        "{err}"
    );
    assert!(!marker.exists(), "the test ran before the path was checked");
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn the_readme_documents_every_option_and_exit_status() {
    // The option list in the README is the one --help prints, line for line.
    let help = Command::new(exe()).arg("--help").output().unwrap();
    let help = String::from_utf8_lossy(&help.stdout).to_string();
    let options = |text: &str, start: &str, end: &str| -> Vec<String> {
        text.lines()
            .skip_while(|l| !l.starts_with(start))
            .skip(1)
            .skip_while(|l| l.is_empty())
            .take_while(|l| !l.starts_with(end) && !l.is_empty())
            .map(str::to_string)
            .collect()
    };
    let readme = std::fs::read_to_string(root().join("README.md")).unwrap();
    let from_help = options(&help, "OPTIONS:", "FACTORS:");
    let from_readme = options(&readme, "flake-court probe [OPTIONS]", "```");
    assert!(from_help.len() > 10, "{help}");
    assert_eq!(
        from_readme, from_help,
        "README usage block differs from --help"
    );
    for code in ["0", "1", "2", "130"] {
        assert!(
            help.lines()
                .any(|l| l.trim_start().starts_with(&format!("{code} "))),
            "--help does not explain exit status {code}"
        );
    }
    assert!(readme.contains("Exit status: 0 when the trial finished"));
}

#[test]
fn text_and_json_report_the_same_counts_and_verdicts() {
    let t = trial(
        "agree",
        &["--runs", "6", "--factors", "seed,tz,tmp"],
        &["python3", "samples/python/seed_dependent.py", "{seed}"],
    );
    let dir = scratch("agree-check");
    let (json, text) = (dir.join("r.json"), dir.join("r.txt"));
    std::fs::write(&json, &t.json).unwrap();
    std::fs::write(&text, &t.text).unwrap();
    // Every row of the table matches its JSON verdict, and the closing line is
    // the JSON summary.
    let check = r#"
import json, re, sys
r = json.load(open(sys.argv[1]))
text = open(sys.argv[2]).read().splitlines()
row = re.compile(r'^(.+?)\s+(\d+/\d+|-)\s+(\d+/\d+|-)\s+(\S+)\s+([A-Z][A-Z ]+[A-Z])')
rows = {m[1]: m for m in map(row.match, text) if m}
assert len(rows) == len(r['verdicts']) == 10, sorted(rows)
for v in r['verdicts']:
    m = rows[v['factor']]
    if v['runs'] is None:
        assert m[2] == '-' and m[3] == '-', (v, m.groups())
    else:
        assert m[2] == '%d/%d' % (v['baseline_failed'], v['baseline_runs']), (v, m.groups())
        assert m[3] == '%d/%d' % (v['failed'], v['runs']), (v, m.groups())
    assert m[5] == v['verdict'], (v, m.groups())
arms = {a['name']: a for a in r['arms']}
for v in r['verdicts']:
    if v['runs'] is not None:
        runs = arms[v['factor']]['runs']
        assert v['failed'] == sum(not x['passed'] for x in runs), v
        assert v['baseline_failed'] == sum(not x['passed'] for x in arms['baseline']['runs'])
assert r['summary'] in text, r['summary']
"#;
    let ok = Command::new("python3")
        .args(["-I", "-c", check])
        .arg(&json)
        .arg(&text)
        .status()
        .unwrap();
    assert!(ok.success(), "{}\n{}", t.text, t.json);
}

#[test]
fn output_to_a_pipe_has_no_progress_line_or_escape_codes() {
    // Without --quiet, the progress line is for a terminal only: in a pipe
    // stderr stays empty and stdout is plain text.
    let out = Command::new(exe())
        .args(["trial", "--runs", "3", "--factors", "tz", "--", "true"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.stdout.contains(&0x1b), "escape code in piped output");
    assert!(
        !out.stdout.contains(&b'\r'),
        "carriage return in piped output"
    );
}

#[test]
fn evidence_for_a_factor_that_makes_the_test_pass_quotes_the_baseline() {
    // Odd seeds fail and the baseline seed is 1, so a new seed per run makes the
    // test pass more often. The evidence should show seeds that pass, and the
    // output of the baseline's failure, which is the failure to explain.
    let t = trial(
        "fails-less",
        &["--runs", "12", "--factors", "seed"],
        &[
            "sh",
            "-c",
            "echo \"seed {seed} is odd\"; exit $(( {seed} % 2 ))",
        ],
    );
    assert_eq!(t.verdict("seed"), "FAILS LESS WITH IT", "{}", t.text);
    assert!(t.text.contains("  passing seeds: "), "{}", t.text);
    assert!(
        t.text.contains(
            "first failing baseline run: run 1, exit 1, output ends:\n    | seed 1 is odd"
        ),
        "{}",
        t.text
    );
}

#[test]
fn the_printed_line_repeats_the_failure_outside_flake_court() {
    // For each convicted factor the report prints how to repeat the first
    // failing run by hand. Run that line in a plain shell: it must fail, and
    // the JSON must carry the same line.
    for (factor, cmd) in [
        (
            "seed",
            &["python3", "samples/python/seed_dependent.py", "{seed}"][..],
        ),
        (
            "order",
            &["python3", "samples/python/order_dependent.py", "{order}"][..],
        ),
        ("tz", &["python3", "samples/python/tz_snapshot.py"][..]),
    ] {
        let t = trial(
            &format!("repro-{factor}"),
            &["--runs", "20", "--factors", factor],
            cmd,
        );
        t.assert_only_guilty(factor);
        let mut lines = t.text.lines();
        lines
            .find(|l| l.trim_start().starts_with("to repeat run "))
            .unwrap_or_else(|| panic!("no line to repeat the run\n{}", t.text));
        let line = lines.next().unwrap().trim();
        assert!(line.starts_with("env "), "{line}");
        assert!(
            t.json.contains(&format!(
                "\"command\": \"{}\"",
                line.replace('\\', "\\\\").replace('"', "\\\"")
            )),
            "{}",
            t.json
        );
        let out = Command::new("sh")
            .args(["-c", line])
            .current_dir(root())
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{factor}: {line} passed\n{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

#[test]
fn a_trial_without_a_verdict_leaves_an_earlier_json_report_alone() {
    // The JSON path is checked before any run. A trial that then ends without
    // a verdict must not truncate or delete a report that was already there,
    // for example the one from the previous trial.
    let dir = scratch("json-keep");
    let json = dir.join("report.json");
    std::fs::write(&json, "{\"earlier\": true}\n").unwrap();
    let out = Command::new(exe())
        .args([
            "trial",
            "--quiet",
            "--runs",
            "3",
            "--factors",
            "tz",
            "--json",
        ])
        .arg(&json)
        .args(["--", "/nonexistent/flake-court-sample"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        std::fs::read_to_string(&json).ok().as_deref(),
        Some("{\"earlier\": true}\n")
    );
    // A trial that finishes replaces it with the new report, with nothing of
    // the old one left over.
    let out = Command::new(exe())
        .args([
            "trial",
            "--quiet",
            "--runs",
            "3",
            "--factors",
            "tz",
            "--json",
        ])
        .arg(&json)
        .args(["--", "true"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = std::fs::read_to_string(&json).unwrap();
    assert!(text.starts_with("{\n  \"tool\": \"flake-court\""), "{text}");
    assert!(!text.contains("earlier"), "{text}");
}

#[test]
fn the_demo_script_leaves_a_dangling_evidence_symlink_alone() {
    // demo.sh refuses to start when seed-trial.json is already there; a
    // symlink to nothing is there too, and its exit trap must not remove it.
    // A copy of the script in a scratch tree stops before any build.
    let d = scratch("demo-symlink");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("submission")).unwrap();
    std::fs::copy(
        root().join("submission/demo.sh"),
        d.join("submission/demo.sh"),
    )
    .unwrap();
    let link = d.join("seed-trial.json");
    std::os::unix::fs::symlink(d.join("nowhere.json"), &link).unwrap();
    let out = Command::new("bash")
        .arg(d.join("submission/demo.sh"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("seed-trial.json already exists"),
        "{out:?}"
    );
    assert!(
        std::fs::symlink_metadata(&link).is_ok(),
        "the dangling symlink was removed"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_relative_cache_dir_still_reaches_a_test_that_changes_directory() {
    // Compiled locales are found through LOCPATH. Given as a relative path, it
    // pointed nowhere once the test changed directory, so the locale factor
    // ran every run in the C locale and acquitted itself.
    let dir = scratch("relative-cache");
    let _ = std::fs::remove_dir_all(dir.join("cache"));
    let script = root().join("samples/shell/locale_decimal.sh");
    let out = Command::new(exe())
        .args(["trial", "--quiet", "--trial-seed", "42", "--runs", "10"])
        .args(["--factors", "locale", "--cache-dir", "cache", "--json"])
        .arg(dir.join("report.json"))
        .args(["--", "sh", "-c", "cd / && exec bash \"$0\""])
        .arg(&script)
        .current_dir(&dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    if !text.contains("compiled") && !dir.join("cache/locales").exists() {
        eprintln!("no locale was compiled here; nothing to check");
        return;
    }
    assert!(text.contains("VERDICT: guilty: locale."), "{text}");
    assert!(text.contains(" LOCPATH=/"), "{text}");
}

#[test]
fn a_relative_fake_clock_library_is_preloaded_by_its_absolute_path() {
    // LD_PRELOAD with a relative path is looked up from the working directory
    // of each program the test starts, so a test that changes directory would
    // run on the real clock.
    let dir = scratch("relative-lib");
    std::fs::write(dir.join("fake.so"), b"").unwrap();
    let out = Command::new(exe())
        .args(["probe", "--faketime-lib", "fake.so"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let want = format!("  clock     yes ({}): ", dir.join("fake.so").display());
    assert!(text.contains(&want), "{text}");
}

#[test]
fn an_argument_that_is_not_text_is_a_usage_error_not_a_crash() {
    // The report and the JSON record every argument as text, so a byte string
    // that is not UTF-8 cannot be put on trial; it used to panic (exit 101).
    use std::os::unix::ffi::OsStrExt;
    let out = Command::new(exe())
        .args(["trial", "--runs", "1", "--factors", "tz", "--", "echo"])
        .arg(std::ffi::OsStr::from_bytes(b"caf\xe9"))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("argument 8 is not valid UTF-8"), "{err}");
    assert!(!err.contains("panicked"), "{err}");
}

#[test]
fn a_factor_left_out_is_not_probed() {
    // Probing the locale factor can compile locales with localedef, which
    // takes seconds and writes megabytes into the cache; a trial that leaves
    // the factor out must not pay for it.
    let t = trial(
        "skip-probe",
        &["--runs", "2", "--factors", "tz", "--no-combined"],
        &["true"],
    );
    for f in ["locale", "clock", "network"] {
        assert_eq!(t.verdict(f), "NOT TRIED", "{}", t.text);
    }
    assert!(
        t.text
            .contains("locale               -         -        -  NOT TRIED: left out with --factors or --skip"),
        "{}",
        t.text
    );
    assert!(!t.dir.join("cache/locales").exists());
}

#[test]
fn a_locale_left_half_compiled_is_compiled_again() {
    // localedef interrupted (Ctrl-C, a full disk, a second trial compiling at
    // the same time) leaves some of a locale's files. Such a locale cannot be
    // loaded, so every run with it fell back to the C locale and the locale
    // factor was acquitted, in this trial and every later one with the cache.
    let dir = scratch("half-locale");
    for name in ["de_DE.UTF-8", "tr_TR.UTF-8"] {
        let d = dir.join("cache/locales").join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("LC_CTYPE"), b"").unwrap();
        std::fs::write(d.join("LC_NUMERIC"), b"").unwrap();
    }
    let out = Command::new(exe())
        .args(["trial", "--quiet", "--trial-seed", "42", "--runs", "10"])
        .args(["--factors", "locale", "--cache-dir"])
        .arg(dir.join("cache"))
        .args(["--", "bash", "samples/shell/locale_decimal.sh"])
        .current_dir(root())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    if text
        .lines()
        .any(|l| l.starts_with("locale ") && l.contains("NOT TRIED"))
    {
        eprintln!("no locale can be compiled here; nothing to check");
        return;
    }
    assert!(text.contains("VERDICT: guilty: locale."), "{text}");
}
