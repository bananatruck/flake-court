mod runner;
mod stats;

use std::path::PathBuf;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(sep) = args.iter().position(|a| a == "--") else {
        eprintln!("usage: flake-court trial [--runs N] -- <command>");
        std::process::exit(2);
    };
    let mut runs: u64 = 30;
    let mut i = 1;
    while i < sep {
        if args[i] == "--runs" {
            runs = args[i + 1].parse().expect("--runs takes a number");
            i += 1;
        }
        i += 1;
    }
    let argv = args[sep + 1..].to_vec();
    let dir = std::env::temp_dir().join(format!("flake-court-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch directory");
    let mut failed = 0;
    for r in 0..runs {
        let spec = runner::RunSpec {
            argv: argv.clone(),
            set_env: vec![],
            remove_env: vec![],
            timeout: Duration::from_secs(60),
            log: dir.join(format!("run-{r}.log")),
            isolate_network: false,
        };
        if !runner::run(&spec).exit.passed() {
            failed += 1;
        }
    }
    let (lo, hi) = stats::clopper_pearson(failed, runs, 0.95);
    println!(
        "{failed}/{runs} runs failed; failure rate {:.1}% to {:.1}% (95%, exact)",
        lo * 100.0,
        hi * 100.0
    );
    let _ = std::fs::remove_dir_all(PathBuf::from(&dir));
}
