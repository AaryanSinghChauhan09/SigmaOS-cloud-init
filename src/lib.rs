//! SigmaOS-cloud-init — first-boot provisioning engine.
//!
//! Implements the cloud-init NoCloud and ConfigDrive subsets SigmaOS needs:
//! `#cloud-config` user-data parsing, seed-directory datasource discovery,
//! per-module action planning, per-instance/per-boot frequency semantics,
//! and idempotent apply through a [`runner::Runner`] abstraction.
//!
//! Design mirrors cloud-init's module pipeline (`cc_*` names) while staying
//! SigmaOS-native: no Python, no distro datasource zoo — NoCloud seed dirs,
//! an optional `ds=nocloud;s=` style path, and ConfigDrive v2 (OpenStack/
//! Proxmox block-device mounts) are the supported sources.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod configdrive;
pub mod datasource;
pub mod engine;
pub mod opennebula;
pub mod plan;
pub mod runner;
pub mod userdata;

pub use configdrive::{
    probe as probe_configdrive, ConfigDrive, ConfigDriveError, MetaData, SshKey,
};
pub use datasource::{probe as probe_datasource, DataSource, DataSourceError};
pub use engine::{Engine, EngineError};
pub use opennebula::{probe as probe_opennebula, OneContext, OneError};
pub use plan::{plan_json, plan_text, Action, ModuleReport};
pub use runner::{apply_action, FakeRunner, Runner, RunnerError, SysRunner};
pub use userdata::{
    load_user_data, parse_cloud_config, split_shell_words, BootconfigEntry, CloudConfig, Cmd,
    DiskSetupEntry, FsSetupEntry, GrowPartConfig, NetworkInterface, PartTableType, PartitionDef,
    ResizeFsConfig, UserConfig, UserDataError, WifiNetwork, WriteFile,
};

/// Top-level facade: probe a datasource and run the engine.
pub struct CloudInit<'a> {
    /// Borrowed runner.
    pub runner: &'a mut dyn Runner,
    /// State directory for per-instance markers.
    pub state_dir: std::path::PathBuf,
}

impl<'a> CloudInit<'a> {
    /// Create a facade.
    pub fn new(runner: &'a mut dyn Runner, state_dir: std::path::PathBuf) -> Self {
        Self { runner, state_dir }
    }

    /// Probe `seed_dir`, plan, and optionally apply.
    ///
    /// `apply == false` is a pure dry-run: nothing is written or executed.
    pub fn run_seed(
        &mut self,
        seed_dir: &std::path::Path,
        apply: bool,
    ) -> Result<Vec<ModuleReport>, CloudInitError> {
        let ds = probe_datasource(seed_dir)?;
        let mut engine = Engine::for_datasource(self.runner, &ds, self.state_dir.clone());
        let reports = if apply {
            engine.apply(&ds.config)?
        } else {
            engine.plan(&ds.config)?
        };
        Ok(reports)
    }
}

/// Errors from the facade.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CloudInitError {
    /// Datasource probe failure.
    #[error("datasource: {0}")]
    DataSource(#[from] DataSourceError),
    /// Engine failure.
    #[error("engine: {0}")]
    Engine(#[from] EngineError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facade_dry_run_writes_nothing() {
        // Arrange
        let dir = std::env::temp_dir().join(format!("ci-facade-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("user-data"), "#cloud-config\nhostname: dry\n").unwrap();
        let mut r = FakeRunner::new();
        let state = dir.join("state");
        let mut ci = CloudInit::new(&mut r, state.clone());
        // Act
        let reports = ci.run_seed(&dir, false).unwrap();
        // Assert — plan produced, nothing executed, no markers written
        assert!(!reports.is_empty());
        assert!(r.commands.is_empty());
        assert!(!state.join("instances").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn facade_apply_runs_modules() {
        // Arrange
        let dir = std::env::temp_dir().join(format!("ci-facade2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("user-data"),
            "#cloud-config\nhostname: applied\nwrite_files:\n  - path: /etc/motd\n    content: hi\n",
        )
        .unwrap();
        let mut r = FakeRunner::new();
        let mut ci = CloudInit::new(&mut r, dir.join("state"));
        // Act
        ci.run_seed(&dir, true).unwrap();
        // Assert
        assert!(r.files.contains_key(std::path::Path::new("/etc/hostname")));
        assert!(r.files.contains_key(std::path::Path::new("/etc/motd")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
