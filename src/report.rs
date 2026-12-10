//! The verdict table, the evidence under it, and the JSON record of every run.

use crate::factors::{Capabilities, Factor, ALL};
use crate::runner;
use crate::trial::{self, ArmResult, Config, Reproduce, TrialResult};
use crate::verdict::{self, Counts, Repetition, Verdict};
use std::fmt::Write as _;

/// Why a factor that `--factors` or `--skip` leaves out is not tried.
pub const LEFT_OUT: &str = "left out with --factors or --skip";

/// One row of the verdict table.
#[derive(Clone, Debug)]
pub struct Row {
    pub name: String,
    pub change: String,
    pub verdict: Verdict,
    pub counts: Option<Counts>,
    pub arm: Option<usize>,
    /// For a guilty factor: the first failing run's number and how to repeat
    /// that run by hand.
    pub reproduce: Option<(u64, Reproduce)>,
}

#[derive(Clone, Debug)]
pub struct Judgement {
    pub alpha: f64,
    pub comparisons: usize,
    pub threshold: f64,
    pub repetition: Option<Repetition>,
    pub rows: Vec<Row>,
    pub stopped_early: bool,
}

pub fn judge_trial(
    cfg: &Config,
    caps: &Capabilities,
    result: &TrialResult,
    alpha: f64,
) -> Judgement {
    let base = &result.arms[0];
    let comparisons = (result.arms.len() - 1).max(1);
    let threshold = alpha / comparisons as f64;
    let counts = |a: &ArmResult| Counts {
        base_fail: base.failed(),
        base_runs: base.total(),
        arm_fail: a.failed(),
        arm_runs: a.total(),
    };
    let mut rows = Vec::new();
    for f in ALL {
        let arm = result
            .arms
            .iter()
            .position(|a| a.arm.factors == [f] && a.arm.name == f.name());
        let row = match (arm, caps.availability(f)) {
            (Some(i), _) => {
                let c = counts(&result.arms[i]);
                let verdict = if result.stopped_early {
                    Verdict::NotJudged
                } else {
                    verdict::judge(c, threshold)
                };
                let reproduce = (verdict == Verdict::Guilty)
                    .then(|| result.arms[i].runs.iter().find(|r| !r.exit.passed()))
                    .flatten()
                    .map(|r| (r.index + 1, trial::reproduce(cfg, caps, f, &r.settings)));
                Row {
                    name: f.name().into(),
                    change: f.change().into(),
                    verdict,
                    counts: Some(c),
                    arm: Some(i),
                    reproduce,
                }
            }
            (None, Err(reason)) => Row {
                name: f.name().into(),
                change: f.change().into(),
                verdict: Verdict::NotTried(reason),
                counts: None,
                arm: None,
                reproduce: None,
            },
            (None, Ok(())) if !cfg.factors.contains(&f) => Row {
                name: f.name().into(),
                change: f.change().into(),
                verdict: Verdict::NotTried(LEFT_OUT.into()),
                counts: None,
                arm: None,
                reproduce: None,
            },
            (None, Ok(())) => continue,
        };
        rows.push(row);
    }
    if let Some(i) = result.arms.iter().position(|a| a.arm.name == "all at once") {
        let c = counts(&result.arms[i]);
        rows.push(Row {
            name: "all at once".into(),
            change: "every factor tried above, together".into(),
            verdict: if result.stopped_early {
                Verdict::NotJudged
            } else {
                verdict::judge(c, threshold)
            },
            counts: Some(c),
            arm: Some(i),
            reproduce: None,
        });
    }
    Judgement {
        alpha,
        comparisons,
        threshold,
        repetition: verdict::repetition(base.failed(), base.total()),
        rows,
        stopped_early: result.stopped_early,
    }
}

pub fn fmt_p(p: f64) -> String {
    if p < 0.0001 {
        "<0.0001".into()
    } else if p >= 0.9995 {
        "1".into()
    } else {
        format!("{p:.4}")
    }
}

fn pct(x: f64) -> String {
    format!("{:.1}%", x * 100.0)
}

/// For a guilty factor: which values failed, so the report shows the cause and
/// not only the count. For a factor that makes the test pass (`passes_against`
/// is the baseline arm), the values that passed and the baseline's own failure,
/// which is the failure to explain.
fn evidence(f: Option<Factor>, arm: &ArmResult, passes_against: Option<&ArmResult>) -> Vec<String> {
    let mut out = Vec::new();
    let tally = |key: &dyn Fn(&crate::trial::RunRecord) -> String| {
        let mut keys: Vec<(String, u64, u64)> = Vec::new();
        for r in &arm.runs {
            let k = key(r);
            let failed = !r.exit.passed() as u64;
            match keys.iter_mut().find(|(n, _, _)| *n == k) {
                Some(e) => {
                    e.1 += failed;
                    e.2 += 1;
                }
                None => keys.push((k, failed, 1)),
            }
        }
        keys.iter()
            .map(|(k, f, n)| format!("{k}: {f}/{n} failed"))
            .collect::<Vec<_>>()
            .join("; ")
    };
    match f {
        Some(Factor::Seed) => {
            let wanted = passes_against.is_some();
            let failing: Vec<String> = arm
                .runs
                .iter()
                .filter(|r| r.exit.passed() == wanted)
                .map(|r| r.settings.seed.to_string())
                .collect();
            let shown: Vec<&str> = failing.iter().take(6).map(String::as_str).collect();
            let more = if failing.len() > 6 {
                format!(" and {} more", failing.len() - 6)
            } else {
                String::new()
            };
            let which = if wanted { "passing" } else { "failing" };
            out.push(format!("{which} seeds: {}{more}", shown.join(", ")));
        }
        Some(Factor::Tz) => out.push(format!("by TZ: {}", tally(&|r| r.settings.tz.clone()))),
        Some(Factor::Locale) => out.push(format!(
            "by locale: {}",
            tally(&|r| r.settings.locale.clone())
        )),
        Some(Factor::Clock) => out.push(format!(
            "by fake start time: {}",
            tally(&|r| r.settings.faketime.clone().unwrap_or_default())
        )),
        Some(Factor::Tmp) if passes_against.is_none() => {
            let first_fail = arm.runs.iter().position(|r| !r.exit.passed());
            if let Some(i) = first_fail {
                out.push(format!(
                    "first failure at run {} in the shared TMPDIR; every run before it passed",
                    i + 1
                ));
            }
        }
        _ => {}
    }
    let (quoted, which) = match passes_against {
        Some(base) => (base, "first failing baseline run"),
        None => (arm, "first failing run"),
    };
    if let Some(r) = quoted.runs.iter().find(|r| !r.exit.passed()) {
        out.push(format!(
            "{which}: run {}, {}, output ends:",
            r.index + 1,
            r.exit.describe()
        ));
        let t = runner::tail(&r.log, 3);
        if t.is_empty() {
            out.push("  | (no output)".into());
        }
        for line in t.lines() {
            out.push(format!("  | {}", printable(&truncate(line, 110))));
        }
    }
    out
}

/// Quoted test output with control characters (other than tab) shown as `\xNN`,
/// so a test cannot recolour, clear or retitle the terminal through the report.
fn printable(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch != '\t' && ch.is_control() {
            let _ = write!(o, "\\x{:02x}", ch as u32);
        } else {
            o.push(ch);
        }
    }
    o
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n).collect();
        t.push_str("...");
        t
    }
}

pub fn render_text(cfg: &Config, j: &Judgement, result: &TrialResult) -> String {
    let mut o = String::new();
    let _ = writeln!(
        o,
        "FLAKE COURT - trial of: {}",
        printable(&cfg.argv.join(" "))
    );
    let _ = writeln!(
        o,
        "{} runs per arm, arms interleaved run by run; trial seed {} (repeat with --trial-seed {})",
        cfg.runs, cfg.trial_seed, cfg.trial_seed
    );
    let _ = writeln!(o, "{}", significance_line(j));
    let _ = writeln!(o);
    if let Some(r) = &j.repetition {
        if j.stopped_early {
            let _ = writeln!(
                o,
                "STOPPED: the first {} runs of every arm failed. Nothing tried makes the test pass, so it looks broken rather than flaky.",
                r.runs
            );
            for line in evidence(None, &result.arms[0], None) {
                let _ = writeln!(o, "  {line}");
            }
        } else if r.failed == 0 {
            let _ = writeln!(
                o,
                "Repetition alone: 0 of {} baseline runs failed (failure rate at most {}, 95% exact).",
                r.runs,
                pct(r.high)
            );
        } else if r.failed == r.runs {
            let _ = writeln!(
                o,
                "Repetition alone: all {} baseline runs failed. The test fails as configured; look below for what makes it pass.",
                r.runs
            );
        } else {
            let _ = writeln!(
                o,
                "Repetition alone: {} of {} baseline runs failed with nothing varied (failure rate {} to {}, 95% exact).",
                r.failed,
                r.runs,
                pct(r.low),
                pct(r.high)
            );
            let _ = writeln!(
                o,
                "  The test is flaky even here: part of the cause is inside the test or in something this trial does not vary."
            );
        }
    }
    let _ = writeln!(o);
    let _ = writeln!(
        o,
        "{:<12} {:>9} {:>9} {:>8}  VERDICT",
        "FACTOR", "BASELINE", "WITH IT", "p"
    );
    for row in &j.rows {
        let (b, w, p) = match &row.counts {
            Some(c) => (
                format!("{}/{}", c.base_fail, c.base_runs),
                format!("{}/{}", c.arm_fail, c.arm_runs),
                fmt_p(c.p_value()),
            ),
            None => ("-".into(), "-".into(), "-".into()),
        };
        let detail = match &row.verdict {
            Verdict::NotTried(why) => format!(": {why}"),
            _ => String::new(),
        };
        let _ = writeln!(
            o,
            "{:<12} {:>9} {:>9} {:>8}  {}{}",
            row.name,
            b,
            w,
            p,
            row.verdict.label(),
            detail
        );
    }
    let _ = writeln!(o, "(BASELINE and WITH IT are failed/total runs.)");

    let single_guilty = j
        .rows
        .iter()
        .any(|r| r.name != "all at once" && r.verdict.is_significant());
    let guilty: Vec<&Row> = j
        .rows
        .iter()
        .filter(|r| r.verdict.is_significant())
        .filter(|r| !(single_guilty && r.name == "all at once"))
        .collect();
    if !guilty.is_empty() {
        let _ = writeln!(o);
        let _ = writeln!(o, "EVIDENCE");
        for row in &guilty {
            let _ = writeln!(o, "{} - {}: {}", row.name, row.verdict.label(), row.change);
            if let Some(i) = row.arm {
                let base = (row.verdict == Verdict::FailsLess).then(|| &result.arms[0]);
                for line in evidence(Factor::parse(&row.name), &result.arms[i], base) {
                    let _ = writeln!(o, "  {line}");
                }
            }
            match &row.reproduce {
                Some((run, Reproduce::Command(cmd))) => {
                    let _ = writeln!(o, "  to repeat run {run} by hand, outside Flake Court:");
                    // Already quoted by trial::shell_quote, which writes no
                    // control character but a newline or tab inside quotes;
                    // escaping it again would change what a paste runs.
                    let _ = writeln!(o, "    {cmd}");
                }
                Some((_, Reproduce::Note(note))) => {
                    let _ = writeln!(o, "  to repeat it by hand: {note}");
                }
                None => {}
            }
        }
    }
    // Group factors that share the same note, so the report stays short.
    let mut notes: Vec<(String, Vec<&str>)> = Vec::new();
    for r in &j.rows {
        let note = match &r.verdict {
            Verdict::NotGuilty { floor: Some(k) } => format!(
                "no difference shown; these runs would have convicted at {} or more failures of {}.",
                k,
                r.counts.map_or(0, |c| c.arm_runs)
            ),
            Verdict::NotGuilty { floor: None } => {
                "no difference shown, and no count of failures could have convicted in that direction.".into()
            }
            Verdict::CannotTell {
                runs_needed: Some(m),
            } => format!(
                "the failure rates differ, but within chance; about {m} runs per arm would settle it if the rates held (--runs {m})."
            ),
            Verdict::CannotTell { runs_needed: None } if !j.stopped_early => {
                "no outcome of this many runs could reach the significance level; use more --runs.".into()
            }
            _ => continue,
        };
        match notes.iter_mut().find(|(n, _)| *n == note) {
            Some((_, names)) => names.push(&r.name),
            None => notes.push((note, vec![&r.name])),
        }
    }
    let combined_quiet = j
        .rows
        .iter()
        .any(|r| r.name == "all at once" && !r.verdict.is_significant());
    if single_guilty && combined_quiet {
        let convicted = j
            .rows
            .iter()
            .any(|r| r.name != "all at once" && r.verdict == Verdict::Guilty);
        let which = if convicted {
            "the guilty factor"
        } else {
            "the factor that makes the test pass"
        };
        notes.push((
            format!("{which} did not show with every factor at once. Factors can cancel each other: for example, in its own network namespace each copy gets its own ports."),
            vec!["all at once"],
        ));
    }
    if !notes.is_empty() {
        let _ = writeln!(o);
        let _ = writeln!(o, "NOTES");
        for (note, names) in notes {
            let _ = writeln!(o, "  {}: {}", names.join(", "), note);
        }
    }
    let _ = writeln!(o);
    let _ = writeln!(o, "{}", summary(j));
    o
}

/// The threshold and how it was reached. With one comparison there is nothing
/// to correct for, so no Bonferroni division is claimed.
fn significance_line(j: &Judgement) -> String {
    if j.comparisons == 1 {
        format!(
            "Significance: {} (one comparison, so no correction), two-sided Fisher exact test",
            j.alpha
        )
    } else {
        format!(
            "Significance: {} / {} comparisons = {:.4} (Bonferroni), two-sided Fisher exact test",
            j.alpha, j.comparisons, j.threshold
        )
    }
}

pub fn summary(j: &Judgement) -> String {
    if j.stopped_early {
        return "VERDICT: no trial. Fix the test so that it can pass, then try again.".into();
    }
    let tried = j
        .rows
        .iter()
        .any(|r| !matches!(r.verdict, Verdict::NotTried(_)));
    if !tried {
        return "VERDICT: no factor was tried, so nothing was compared with the baseline; see NOT TRIED above for why.".into();
    }
    let single_with = |v: Verdict| -> Vec<&str> {
        j.rows
            .iter()
            .filter(|r| r.name != "all at once" && r.verdict == v)
            .map(|r| r.name.as_str())
            .collect()
    };
    let single = single_with(Verdict::Guilty);
    // A factor that makes the test pass is a finding too (SPEC.md): the
    // baseline's own setting of that factor is what makes the test fail.
    let passes_with = single_with(Verdict::FailsLess);
    if !passes_with.is_empty() {
        let names = passes_with.join(", ");
        return if single.is_empty() {
            format!(
                "VERDICT: fails less with: {names}. The baseline's setting of that factor is what makes the test fail."
            )
        } else {
            format!(
                "VERDICT: guilty: {}. The test also fails less with: {names}.",
                single.join(", ")
            )
        };
    }
    let combined = |v: Verdict| {
        j.rows
            .iter()
            .any(|r| r.name == "all at once" && r.verdict == v)
    };
    let combined_guilty = combined(Verdict::Guilty);
    let base_flaky = j.repetition.as_ref().is_some_and(|r| r.failed > 0);
    if single.is_empty() && combined(Verdict::FailsLess) {
        return "VERDICT: no single factor convicted, but the test fails less with all of them at once: the baseline's settings together make it fail, so try pairs with --factors.".into();
    }
    match (single.as_slice(), combined_guilty, base_flaky) {
        ([], true, _) => "VERDICT: no single factor convicted, but the test fails more with all of them at once: suspect an interaction, and try pairs with --factors.".into(),
        ([], false, true) => "VERDICT: no factor convicted. The test fails with nothing varied, so look inside the test (races, unseeded randomness, real time).".into(),
        ([], false, false) => "VERDICT: no factor convicted and no failure with nothing varied. If the test is flaky elsewhere, the cause is something this trial did not vary, or it needs more --runs.".into(),
        (names, _, _) => format!("VERDICT: guilty: {}.", names.join(", ")),
    }
}

pub fn json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn json_f64(x: f64) -> String {
    if x.is_finite() {
        format!("{x}")
    } else {
        "null".into()
    }
}

fn json_opt_u64(x: Option<u64>) -> String {
    x.map_or("null".into(), |v| v.to_string())
}

pub fn render_json(cfg: &Config, j: &Judgement, result: &TrialResult) -> String {
    let mut o = String::new();
    o.push_str("{\n");
    let _ = writeln!(o, "  \"tool\": \"flake-court\",");
    let _ = writeln!(
        o,
        "  \"version\": {},",
        json_escape(env!("CARGO_PKG_VERSION"))
    );
    let argv: Vec<String> = cfg.argv.iter().map(|a| json_escape(a)).collect();
    let _ = writeln!(o, "  \"command\": [{}],", argv.join(", "));
    let _ = writeln!(o, "  \"runs_per_arm\": {},", cfg.runs);
    let _ = writeln!(o, "  \"trial_seed\": {},", cfg.trial_seed);
    let _ = writeln!(o, "  \"alpha\": {},", json_f64(j.alpha));
    let _ = writeln!(o, "  \"comparisons\": {},", j.comparisons);
    let _ = writeln!(o, "  \"threshold\": {},", json_f64(j.threshold));
    let _ = writeln!(o, "  \"stopped_early\": {},", j.stopped_early);
    match &j.repetition {
        Some(r) => {
            let _ = writeln!(
                o,
                "  \"repetition\": {{\"failed\": {}, \"runs\": {}, \"rate_low_95\": {}, \"rate_high_95\": {}}},",
                r.failed,
                r.runs,
                json_f64(r.low),
                json_f64(r.high)
            );
        }
        None => o.push_str("  \"repetition\": null,\n"),
    }
    let _ = writeln!(o, "  \"summary\": {},", json_escape(&summary(j)));
    o.push_str("  \"verdicts\": [\n");
    for (i, row) in j.rows.iter().enumerate() {
        let (floor, needed, reason) = match &row.verdict {
            Verdict::NotGuilty { floor } => (*floor, None, None),
            Verdict::CannotTell { runs_needed } => (None, *runs_needed, None),
            Verdict::NotTried(r) => (None, None, Some(r.clone())),
            _ => (None, None, None),
        };
        let counts = match &row.counts {
            Some(c) => format!(
                "\"baseline_failed\": {}, \"baseline_runs\": {}, \"failed\": {}, \"runs\": {}, \"p_value\": {}",
                c.base_fail,
                c.base_runs,
                c.arm_fail,
                c.arm_runs,
                json_f64(c.p_value())
            ),
            None => "\"baseline_failed\": null, \"baseline_runs\": null, \"failed\": null, \"runs\": null, \"p_value\": null".into(),
        };
        let reproduce = match &row.reproduce {
            Some((run, Reproduce::Command(cmd))) => format!(
                "{{\"run\": {run}, \"command\": {}, \"note\": null}}",
                json_escape(cmd)
            ),
            Some((run, Reproduce::Note(note))) => format!(
                "{{\"run\": {run}, \"command\": null, \"note\": {}}}",
                json_escape(note)
            ),
            None => "null".into(),
        };
        let _ = write!(
            o,
            "    {{\"factor\": {}, \"change\": {}, \"verdict\": {}, {}, \"conviction_floor\": {}, \"runs_needed\": {}, \"not_tried_because\": {}, \"reproduce\": {}}}",
            json_escape(&row.name),
            json_escape(&row.change),
            json_escape(row.verdict.label()),
            counts,
            json_opt_u64(floor),
            json_opt_u64(needed),
            reason.map_or("null".into(), |r| json_escape(&r)),
            reproduce
        );
        o.push_str(if i + 1 < j.rows.len() { ",\n" } else { "\n" });
    }
    o.push_str("  ],\n  \"arms\": [\n");
    for (ai, arm) in result.arms.iter().enumerate() {
        let fs: Vec<String> = arm
            .arm
            .factors
            .iter()
            .map(|f| json_escape(f.name()))
            .collect();
        let _ = writeln!(
            o,
            "    {{\"name\": {}, \"factors\": [{}], \"runs\": [",
            json_escape(&arm.arm.name),
            fs.join(", ")
        );
        for (ri, r) in arm.runs.iter().enumerate() {
            let s = &r.settings;
            let _ = write!(
                o,
                "      {{\"run\": {}, \"passed\": {}, \"exit\": {}, \"millis\": {}, \"seed\": {}, \"order\": {}, \"tz\": {}, \"locale\": {}, \"faketime\": {}, \"cpu_load\": {}, \"copies\": {}, \"shared_tmp\": {}, \"network_off\": {}}}",
                r.index + 1,
                r.exit.passed(),
                json_escape(&r.exit.describe()),
                r.millis,
                s.seed,
                json_escape(&s.order),
                json_escape(&s.tz),
                json_escape(&s.locale),
                s.faketime.as_deref().map_or("null".into(), json_escape),
                s.cpu_load,
                s.copies,
                s.shared_tmp,
                s.network_off
            );
            o.push_str(if ri + 1 < arm.runs.len() { ",\n" } else { "\n" });
        }
        o.push_str("    ]}");
        o.push_str(if ai + 1 < result.arms.len() {
            ",\n"
        } else {
            "\n"
        });
    }
    o.push_str("  ]\n}\n");
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(json_escape("a\"b\\c\nd\u{1}"), "\"a\\\"b\\\\c\\nd\\u0001\"");
        assert_eq!(json_escape("{seed}"), "\"{seed}\"");
    }

    #[test]
    fn p_values_are_printed_readably() {
        assert_eq!(fmt_p(0.00001), "<0.0001");
        assert_eq!(fmt_p(1.0), "1");
        assert_eq!(fmt_p(0.01234), "0.0123");
    }

    fn judgement(rows: &[(&str, Verdict)], base_failed: u64) -> Judgement {
        Judgement {
            alpha: 0.05,
            comparisons: rows.len(),
            threshold: 0.05 / rows.len() as f64,
            repetition: verdict::repetition(base_failed, 30),
            rows: rows
                .iter()
                .map(|(name, v)| Row {
                    name: name.to_string(),
                    change: String::new(),
                    verdict: v.clone(),
                    counts: None,
                    arm: None,
                    reproduce: None,
                })
                .collect(),
            stopped_early: false,
        }
    }

    #[test]
    fn a_factor_that_makes_the_test_pass_is_named_in_the_verdict() {
        let quiet = Verdict::NotGuilty { floor: Some(9) };
        let j = judgement(&[("tz", quiet.clone()), ("order", Verdict::FailsLess)], 30);
        let s = summary(&j);
        assert!(s.starts_with("VERDICT: fails less with: order."), "{s}");
        assert!(!s.contains("no factor convicted"), "{s}");
        let j = judgement(
            &[
                ("tz", Verdict::Guilty),
                ("order", Verdict::FailsLess),
                ("tmp", quiet),
            ],
            10,
        );
        assert_eq!(
            summary(&j),
            "VERDICT: guilty: tz. The test also fails less with: order."
        );
    }

    #[test]
    fn a_combined_arm_that_fails_less_is_named_in_the_verdict() {
        // Baseline and every single factor fail often, but all of them at once
        // fail significantly less: that is a finding, not "no factor convicted".
        let quiet = Verdict::NotGuilty { floor: Some(9) };
        let j = judgement(
            &[
                ("seed", quiet.clone()),
                ("tz", quiet.clone()),
                ("all at once", Verdict::FailsLess),
            ],
            20,
        );
        let s = summary(&j);
        assert_eq!(
            s,
            "VERDICT: no single factor convicted, but the test fails less with all of them at once: the baseline's settings together make it fail, so try pairs with --factors."
        );
        // The interaction message for a combined conviction stays as it was.
        let j = judgement(
            &[
                ("seed", quiet.clone()),
                ("tz", quiet),
                ("all at once", Verdict::Guilty),
            ],
            20,
        );
        assert!(
            summary(&j).starts_with("VERDICT: no single factor convicted, but the test fails more with all of them at once"),
            "{}",
            summary(&j)
        );
    }

    #[test]
    fn a_trial_with_no_factor_tried_does_not_claim_an_acquittal() {
        let why = Verdict::NotTried("not available here".into());
        let j = judgement(&[("clock", why.clone()), ("network", why)], 0);
        let s = summary(&j);
        assert!(s.starts_with("VERDICT: no factor was tried"), "{s}");
    }

    #[test]
    fn quoted_output_cannot_drive_the_terminal() {
        use crate::trial::{Arm, RunRecord, Settings};
        let dir = std::env::temp_dir().join(format!("fc-report-ctl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("output.log");
        std::fs::write(
            &log,
            "\x1b[31mred\x1b[0m\ttab \x07bell \u{9b}2J caf\u{e9}\n",
        )
        .unwrap();
        let arm = ArmResult {
            arm: Arm {
                name: "tz".into(),
                factors: vec![Factor::Tz],
            },
            runs: vec![RunRecord {
                index: 0,
                settings: Settings::default(),
                exit: runner::Exit::Code(1),
                millis: 1,
                log,
            }],
        };
        let lines = evidence(None, &arm, None);
        let quoted = lines.last().unwrap();
        assert_eq!(
            quoted,
            "  | \\x1b[31mred\\x1b[0m\ttab \\x07bell \\x9b2J caf\u{e9}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_significance_line_claims_a_correction_only_when_there_is_one() {
        let quiet = Verdict::NotGuilty { floor: None };
        let one = judgement(&[("tz", quiet.clone())], 0);
        assert_eq!(
            significance_line(&one),
            "Significance: 0.05 (one comparison, so no correction), two-sided Fisher exact test"
        );
        let two = judgement(&[("tz", quiet.clone()), ("tmp", quiet)], 0);
        assert_eq!(
            significance_line(&two),
            "Significance: 0.05 / 2 comparisons = 0.0250 (Bonferroni), two-sided Fisher exact test"
        );
    }

    #[test]
    fn the_cancelling_note_does_not_call_a_passing_factor_guilty() {
        let cfg = crate::trial::Config {
            argv: vec!["t".into()],
            runs: 30,
            factors: vec![Factor::Seed, Factor::Tz],
            timeout: std::time::Duration::from_secs(1),
            trial_seed: 1,
            baseline_seed: 1,
            seed_env: None,
            copies: 4,
            stagger: std::time::Duration::from_millis(1),
            hogs_per_core: 1,
            work_dir: std::env::temp_dir(),
            progress: false,
            keep: false,
        };
        let result = TrialResult {
            arms: vec![],
            stopped_early: false,
        };
        let quiet = Verdict::NotGuilty { floor: None };
        let j = judgement(&[("seed", Verdict::FailsLess), ("all at once", quiet)], 30);
        let text = render_text(&cfg, &j, &result);
        assert!(!text.contains("the guilty factor"), "{text}");
        assert!(
            text.contains("all at once: the factor that makes the test pass did not show"),
            "{text}"
        );
    }

    #[test]
    fn the_command_to_repeat_a_run_is_printed_as_it_must_be_pasted() {
        // The command is already quoted for the shell; escaping it again for
        // the terminal would turn a newline in an argument into the text \x0a.
        let cfg = crate::trial::Config {
            argv: vec!["sh".into(), "-c".into(), "a\nb\x1b".into()],
            runs: 30,
            factors: vec![Factor::Tz],
            timeout: std::time::Duration::from_secs(1),
            trial_seed: 1,
            baseline_seed: 1,
            seed_env: None,
            copies: 4,
            stagger: std::time::Duration::from_millis(1),
            hogs_per_core: 1,
            work_dir: std::env::temp_dir(),
            progress: false,
            keep: false,
        };
        let result = TrialResult {
            arms: vec![],
            stopped_early: false,
        };
        let mut j = judgement(&[("tz", Verdict::Guilty)], 0);
        let cmd = "env TZ=UTC sh -c 'a\nb'";
        j.rows[0].reproduce = Some((1, Reproduce::Command(cmd.into())));
        let text = render_text(&cfg, &j, &result);
        assert!(text.contains(&format!("    {cmd}\n")), "{text}");
        // Nothing raw from the arguments reaches the terminal elsewhere.
        assert!(!text.contains('\x1b'), "{text}");
    }

    #[test]
    fn long_lines_are_cut() {
        assert_eq!(truncate("abcdef", 3), "abc...");
        assert_eq!(truncate("abc", 3), "abc");
    }
}
