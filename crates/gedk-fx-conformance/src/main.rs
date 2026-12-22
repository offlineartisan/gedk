//! CLI runner for the `gedk` black-box conformance suite (`spec/conformance.md`).

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use gedk_fx_conformance::{RunOptions, default_suite_dir, run_all};

fn main() -> ExitCode {
    let mut suite_dir = env::var("GEDK_FX_SPEC_CONFORMANCE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_suite_dir());
    let mut opts = RunOptions::default();

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--suite" => {
                if let Some(p) = args.next() {
                    suite_dir = PathBuf::from(p);
                }
            }
            "--filter" => {
                opts.filter = args.next();
            }
            "--jobs" => {
                if let Some(j) = args.next()
                    && let Ok(n) = j.parse::<usize>()
                {
                    opts.jobs = n.max(1);
                }
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }

    match run_all(&suite_dir, &opts) {
        Ok(report) => {
            print!("{}", report.format_summary());
            println!("METRIC total_passed {}", report.total_passed());
            println!("METRIC total_failed {}", report.total_failed());
            println!("METRIC total_skipped {}", report.total_skipped());
            println!("METRIC diagnostics_passed {}", report.diagnostics.totals.passed);
            println!("METRIC diagnostics_failed {}", report.diagnostics.totals.failed);
            println!("METRIC diagnostics_skipped {}", report.diagnostics.totals.skipped);
            println!("METRIC descriptors_passed {}", report.descriptors.totals.passed);
            println!("METRIC descriptors_failed {}", report.descriptors.totals.failed);
            println!("METRIC descriptors_skipped {}", report.descriptors.totals.skipped);
            println!("METRIC behavioral_passed {}", report.behavioral.totals.passed);
            println!("METRIC behavioral_failed {}", report.behavioral.totals.failed);
            println!("METRIC behavioral_skipped {}", report.behavioral.totals.skipped);
            for (suite_name, suite) in [
                ("diagnostics", &report.diagnostics),
                ("descriptors", &report.descriptors),
                ("behavioral", &report.behavioral),
            ] {
                for (cap, c) in &suite.by_capability {
                    let cap_key = cap.replace('-', "_");
                    println!("METRIC {suite_name}_{cap_key}_passed {}", c.passed);
                    println!("METRIC {suite_name}_{cap_key}_failed {}", c.failed);
                    println!("METRIC {suite_name}_{cap_key}_skipped {}", c.skipped);
                }
            }
            if report.total_failed() == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("conformance runner error: {e}");
            ExitCode::FAILURE
        }
    }
}
