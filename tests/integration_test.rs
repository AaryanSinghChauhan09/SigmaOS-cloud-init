//! Integration tests for SigmaOS-cloud-init — public API end-to-end.

use sigmaos_cloud_init_lib::{plan_text, probe_datasource, CloudInit, FakeRunner, SysRunner};
use std::fs;
use std::path::PathBuf;

fn seed_dir(tag: &str, user_data: &str, meta: Option<&str>) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ci-it-{}-{}", std::process::id(), tag));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("user-data"), user_data).unwrap();
    if let Some(m) = meta {
        fs::write(d.join("meta-data"), m).unwrap();
    }
    d
}

#[test]
fn dry_run_produces_plan_without_side_effects() {
    // Arrange
    let seed = seed_dir(
        "dry",
        "#cloud-config\nhostname: it-vm\nusers:\n  - name: bob\n",
        Some("instance-id: it-iid-1\n"),
    );
    let mut runner = FakeRunner::new();
    let state = seed.join("state");
    let mut ci = CloudInit::new(&mut runner, state.clone());

    // Act
    let reports = ci.run_seed(&seed, false).unwrap();

    // Assert
    let text = plan_text(&reports);
    assert!(text.contains("cc_set_hostname"));
    assert!(text.contains("cc_users"));
    assert!(runner.commands.is_empty());
    assert!(!runner
        .files
        .contains_key(std::path::Path::new("/etc/hostname")));
    assert!(!state.join("instances").exists());

    let _ = fs::remove_dir_all(&seed);
}

#[test]
fn apply_is_idempotent_per_instance() {
    // Arrange
    let seed = seed_dir(
        "idem",
        "#cloud-config\nhostname: it-once\nbootcmd: [echo, every-boot]\n",
        Some("instance-id: it-iid-2\n"),
    );
    let mut runner = FakeRunner::new();
    let state = seed.join("state");

    // Act — two full applies with the same instance id
    {
        let mut ci = CloudInit::new(&mut runner, state.clone());
        ci.run_seed(&seed, true).unwrap();
    }
    {
        let mut ci = CloudInit::new(&mut runner, state.clone());
        ci.run_seed(&seed, true).unwrap();
    }

    // Assert — hostname written once (per-instance), bootcmd ran twice (per-boot)
    let hostname_writes = runner
        .commands
        .iter()
        .filter(|c| c.first().map(|s| s.as_str()) == Some("hostnamectl"))
        .count();
    assert_eq!(hostname_writes, 1);
    let boot_echoes = runner
        .commands
        .iter()
        .filter(|c| c.first().map(|s| s.as_str()) == Some("echo"))
        .count();
    assert_eq!(boot_echoes, 2);

    let _ = fs::remove_dir_all(&seed);
}

#[test]
fn different_instance_id_reruns_modules() {
    // Arrange — same user-data, new instance-id
    let seed = seed_dir("reinst", "#cloud-config\nhostname: it-re\n", None);
    let mut runner = FakeRunner::new();
    let state = seed.join("state");

    // Act — first run uses seed-path-derived instance id; write a meta-data
    // with a different id and run again.
    {
        let mut ci = CloudInit::new(&mut runner, state.clone());
        ci.run_seed(&seed, true).unwrap();
    }
    fs::write(seed.join("meta-data"), "instance-id: brand-new\n").unwrap();
    {
        let mut ci = CloudInit::new(&mut runner, state.clone());
        ci.run_seed(&seed, true).unwrap();
    }

    // Assert — hostnamectl ran twice (once per instance id)
    let hostname_writes = runner
        .commands
        .iter()
        .filter(|c| c.first().map(|s| s.as_str()) == Some("hostnamectl"))
        .count();
    assert_eq!(hostname_writes, 2);

    let _ = fs::remove_dir_all(&seed);
}

#[test]
fn probe_reports_instance_metadata() {
    // Arrange
    let seed = seed_dir(
        "meta",
        "#cloud-config\n",
        Some("instance-id: iid-9\nlocal-hostname: vm9\n"),
    );

    // Act
    let ds = probe_datasource(&seed).unwrap();

    // Assert
    assert_eq!(ds.instance_id.as_deref(), Some("iid-9"));
    assert_eq!(ds.local_hostname.as_deref(), Some("vm9"));

    let _ = fs::remove_dir_all(&seed);
}

#[test]
fn sys_runner_is_object_safe() {
    // Arrange — smoke check that SysRunner satisfies the trait object bound.
    let r: Box<dyn sigmaos_cloud_init_lib::Runner> = Box::new(SysRunner);

    // Act + Assert — /etc/hostname is readable on any Linux host.
    let content = r.read_file(std::path::Path::new("/etc/hostname")).unwrap();
    assert!(content.is_some());
}
