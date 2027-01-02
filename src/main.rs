#![forbid(unsafe_code)]

//! SigmaOS-cloud-init — thin CLI entry point.
//!
//! `sigmaos-cloud-init init <seed-dir> [--apply] [--json] [--state-dir DIR]`
//! `sigmaos-cloud-init one-context <context-dir> [--json]`
//! Dry-run is the default: without `--apply` the engine only prints the plan.

use sigmaos_cloud_init_lib::{
    plan_json, plan_text, probe_configdrive, probe_opennebula, CloudInit, Engine, SysRunner,
};
use std::path::PathBuf;
use std::process::ExitCode;

const DEFAULT_STATE_DIR: &str = "/var/lib/sigmaos-cloud-init";

const USAGE: &str = "usage: sigmaos-cloud-init <COMMAND> [OPTIONS]\n\
     \n\
     COMMANDS:\n\
     \tinit <seed-dir> [--apply] [--json] [--state-dir DIR]\n\
     \t    Probe <seed-dir> as a NoCloud datasource and apply cloud-config.\n\
     \tone-context <context-dir> [--json]\n\
     \t    Probe <context-dir> as an OpenNebula CONTEXT mount and print parsed keys.\n\
     \tconfigdrive <mount-dir> [--apply] [--json] [--state-dir DIR]\n\
     \t    Probe <mount-dir> as an OpenStack ConfigDrive v2 and apply cloud-config.\n\
     \n\
     OPTIONS:\n\
     \t--apply         Execute modules (default: dry-run)\n\
     \t--json          Emit machine-readable JSON output\n\
     \t--state-dir DIR Override state directory (default: /var/lib/sigmaos-cloud-init)\n\
     \t-h, --help      Print this help and exit 0\n\
     \t-V, --version   Print version and exit 0";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn run_one_context(args: &[String]) -> ExitCode {
    let mut dir: Option<PathBuf> = None;
    let mut json = false;
    for a in args {
        match a.as_str() {
            "--json" => json = true,
            s if s.starts_with("--") => {
                eprintln!("sigmaos-cloud-init one-context: unknown flag: {s}");
                return ExitCode::from(2);
            }
            s => {
                if dir.is_some() {
                    eprintln!("sigmaos-cloud-init one-context: unexpected argument: {s}");
                    return ExitCode::from(2);
                }
                dir = Some(PathBuf::from(s));
            }
        }
    }
    let Some(dir) = dir else {
        eprintln!("sigmaos-cloud-init one-context: missing <context-dir>");
        return ExitCode::from(2);
    };
    match probe_opennebula(&dir) {
        Ok(ctx) => {
            if json {
                let mut parts = Vec::new();
                if let Some(id) = &ctx.instance_id {
                    parts.push(format!("\"instance_id\":{}", json_str(id)));
                }
                if let Some(h) = &ctx.hostname {
                    parts.push(format!("\"hostname\":{}", json_str(h)));
                }
                if let Some(u) = &ctx.username {
                    parts.push(format!("\"username\":{}", json_str(u)));
                }
                let keys_json: String = ctx
                    .ssh_public_keys
                    .iter()
                    .map(|k| json_str(k))
                    .collect::<Vec<_>>()
                    .join(",");
                parts.push(format!("\"ssh_public_keys\":[{keys_json}]"));
                parts.push(format!("\"dhcp_all\":{}", ctx.dhcp_all));
                if let Some(ip) = &ctx.eth0_address {
                    parts.push(format!("\"eth0_address\":{}", json_str(ip)));
                }
                if let Some(gw) = &ctx.eth0_gateway {
                    parts.push(format!("\"eth0_gateway\":{}", json_str(gw)));
                }
                let ns_json: String = ctx
                    .nameservers
                    .iter()
                    .map(|n| json_str(n))
                    .collect::<Vec<_>>()
                    .join(",");
                parts.push(format!("\"nameservers\":[{ns_json}]"));
                parts.push(format!("\"has_cloud_config\":{}", ctx.config.is_some()));
                println!("{{{}}}", parts.join(","));
            } else {
                println!("instance-id: {}", ctx.instance_id());
                if let Some(h) = &ctx.hostname {
                    println!("hostname: {h}");
                }
                if let Some(u) = &ctx.username {
                    println!("username: {u}");
                }
                println!("ssh-keys: {}", ctx.ssh_public_keys.len());
                println!("dhcp-all: {}", ctx.dhcp_all);
                if let Some(ip) = &ctx.eth0_address {
                    println!("eth0: {ip}");
                    if let Some(m) = &ctx.eth0_mask {
                        println!("eth0-mask: {m}");
                    }
                    if let Some(gw) = &ctx.eth0_gateway {
                        println!("eth0-gateway: {gw}");
                    }
                }
                if !ctx.nameservers.is_empty() {
                    println!("dns: {}", ctx.nameservers.join(" "));
                }
                println!("cloud-config: {}", ctx.config.is_some());
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("sigmaos-cloud-init one-context: {e}");
            ExitCode::from(1)
        }
    }
}

fn json_str(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    )
}

fn run_configdrive(args: &[String]) -> ExitCode {
    let mut mount: Option<std::path::PathBuf> = None;
    let mut apply = false;
    let mut json = false;
    let mut state_dir = std::path::PathBuf::from(DEFAULT_STATE_DIR);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--apply" => apply = true,
            "--json" => json = true,
            "--state-dir" => {
                i += 1;
                match args.get(i) {
                    Some(p) => state_dir = std::path::PathBuf::from(p),
                    None => {
                        eprintln!("sigmaos-cloud-init configdrive: --state-dir requires a value");
                        return ExitCode::from(2);
                    }
                }
            }
            s if s.starts_with("--") => {
                eprintln!("sigmaos-cloud-init configdrive: unknown flag: {s}");
                return ExitCode::from(2);
            }
            s => {
                if mount.is_some() {
                    eprintln!("sigmaos-cloud-init configdrive: unexpected argument: {s}");
                    return ExitCode::from(2);
                }
                mount = Some(std::path::PathBuf::from(s));
            }
        }
        i += 1;
    }
    let Some(mount) = mount else {
        eprintln!("sigmaos-cloud-init configdrive: missing <mount-dir>");
        return ExitCode::from(2);
    };

    let cd = match probe_configdrive(&mount) {
        Ok(cd) => cd,
        Err(e) => {
            eprintln!("sigmaos-cloud-init configdrive: {e}");
            return ExitCode::from(1);
        }
    };

    let mut runner = SysRunner;
    let (mut engine, cfg) = Engine::for_configdrive(&mut runner, &cd, state_dir);

    let reports = if apply {
        match engine.apply(&cfg) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("sigmaos-cloud-init configdrive: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        match engine.plan(&cfg) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("sigmaos-cloud-init configdrive: {e}");
                return ExitCode::from(1);
            }
        }
    };

    if json {
        match plan_json(&reports) {
            Ok(j) => println!("{j}"),
            Err(e) => {
                eprintln!("sigmaos-cloud-init configdrive: json error: {e}");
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
    match args.first().map(String::as_str) {
        Some("one-context") => return run_one_context(&args[1..]),
        Some("configdrive") => return run_configdrive(&args[1..]),
        Some("init") => {}
        _ => usage(),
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
