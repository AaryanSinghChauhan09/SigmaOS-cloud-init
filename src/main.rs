//! SigmaOS-cloud-init — thin CLI entry point.
//!
//! `sigmaos-cloud-init init <seed-dir> [--apply] [--json] [--state-dir DIR]`
//! Dry-run is the default: without `--apply` the engine only prints the plan.

use sigmaos_cloud_init_lib::{plan_json, plan_text, CloudInit, SysRunner};
use std::path::PathBuf;
use std::process::ExitCode;

const DEFAULT_STATE_DIR: &str = "/var/lib/sigmaos-cloud-init";

const USAGE: &str =
    "usage: sigmaos-cloud-init init <seed-dir> [--apply] [--json] [--state-dir DIR]\n\
     \n\
     Probes <seed-dir> as a NoCloud datasource (user-data/meta-data),\n\
     plans the cloud-config modules, and applies them only with --apply.";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-h") | Some("--help") | Some("help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some("-V") | Some("--version") => {
            println!("sigmaos-cloud-init {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    if args.first().map(|s| s.as_str()) != Some("init") {
        usage();
    }
    let mut seed: Option<PathBuf> = None;
    let mut apply = false;
    let mut json = false;
    let mut state_dir = PathBuf::from(DEFAULT_STATE_DIR);
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--apply" => apply = true,
            "--json" => json = true,
            "--state-dir" => {
                i += 1;
                state_dir = PathBuf::from(args.get(i).unwrap_or_else(|| usage()));
            }
            s if s.starts_with("--") => usage(),
            s => {
                if seed.is_some() {
                    usage();
                }
                seed = Some(PathBuf::from(s));
            }
        }
        i += 1;
    }
    let Some(seed) = seed else { usage() };

    let mut runner = SysRunner;
    let mut ci = CloudInit::new(&mut runner, state_dir);
    match ci.run_seed(&seed, apply) {
        Ok(reports) => {
            if json {
                match plan_json(&reports) {
                    Ok(j) => println!("{j}"),
                    Err(e) => {
                        eprintln!("sigmaos-cloud-init: json error: {e}");
                        return ExitCode::from(1);
                    }
                }
            } else {
                print!("{}", plan_text(&reports));
                if !apply {
                    eprintln!("dry-run: re-run with --apply to execute");
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("sigmaos-cloud-init: {e}");
            ExitCode::from(1)
        }
    }
}
