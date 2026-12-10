//! Helpers shared by the integration tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_flake-court")
}

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn example(name: &str) -> String {
    let p = Path::new(exe())
        .parent()
        .unwrap()
        .join("examples")
        .join(name);
    assert!(p.is_file(), "example {name} not built at {}", p.display());
    p.display().to_string()
}

/// A scratch directory for one test. It is removed when dropped, unless the
/// test is failing, so that what it holds can be looked at; a passing suite
/// leaves nothing in the temporary directory (the compiled locales alone are
/// megabytes per trial).
pub struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

pub fn scratch(name: &str) -> Scratch {
    let d = std::env::temp_dir().join(format!("fc-it-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    Scratch(d)
}

pub struct Trial {
    pub text: String,
    pub json: String,
    /// Where the trial kept its cache and report; removed with the trial.
    pub dir: Scratch,
}

impl Trial {
    /// The verdict line of one factor in the JSON report.
    pub fn verdict(&self, factor: &str) -> String {
        let key = format!("{{\"factor\": \"{factor}\",");
        let line = self
            .json
            .lines()
            .find(|l| l.trim_start().starts_with(&key))
            .unwrap_or_else(|| panic!("no verdict for {factor}\n{}", self.text));
        let v = line.split("\"verdict\": \"").nth(1).unwrap();
        v[..v.find('"').unwrap()].to_string()
    }

    pub fn assert_only_guilty(&self, guilty: &str) {
        assert_eq!(self.verdict(guilty), "GUILTY", "\n{}", self.text);
        for f in [
            "seed", "order", "tz", "locale", "clock", "cpu", "parallel", "tmp", "network",
        ] {
            if f != guilty {
                let v = self.verdict(f);
                assert!(
                    v != "GUILTY" && v != "FAILS LESS WITH IT",
                    "{f} was {v}\n{}",
                    self.text
                );
            }
        }
        assert!(
            self.text.contains(&format!("VERDICT: guilty: {guilty}.")),
            "\n{}",
            self.text
        );
    }
}

pub fn trial(name: &str, opts: &[&str], cmd: &[&str]) -> Trial {
    let dir = scratch(name);
    let json_path = dir.join("report.json");
    let out = Command::new(exe())
        .arg("trial")
        .args(["--quiet", "--trial-seed", "42", "--cache-dir"])
        .arg(dir.join("cache"))
        .arg("--json")
        .arg(&json_path)
        .args(opts)
        .arg("--")
        .args(cmd)
        .current_dir(root())
        .output()
        .expect("run flake-court");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "exit {:?}\n{text}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let json = std::fs::read_to_string(&json_path).expect("json report");
    Trial { text, json, dir }
}
