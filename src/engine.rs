//! cloud-init engine — turns a [`CloudConfig`] into per-module [`ModuleReport`]s
//! and applies them through a [`Runner`].
//!
//! Frequency semantics (cloud-init compatible):
//! - `bootcmd` runs **per boot** (every invocation).
//! - All other modules run **per instance** — once per `instance-id`, tracked
//!   by marker files under the state directory.

use crate::configdrive::ConfigDrive;
use crate::datasource::instance_id as ds_instance_id;
use crate::datasource::DataSource;
use crate::opennebula::OneContext;
use crate::plan::{Action, ModuleReport};
use crate::runner::{apply_action, Runner, RunnerError};
use crate::userdata::{CloudConfig, NetworkInterface, UserConfig};
use base64::Engine as _;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// Errors from the engine.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EngineError {
    /// Runner failure during apply.
    #[error("apply failed in module '{module}': {err}")]
    Apply {
        /// module being applied.
        module: String,
        /// underlying runner error.
        err: RunnerError,
    },
    /// State directory could not be written.
    #[error("state error: {0}")]
    State(String),
    /// base64 payload could not be decoded.
    #[error("bad base64 in write_files entry '{path}': {err}")]
    B64 {
        /// target path.
        path: String,
        /// decode error.
        err: String,
    },
}

/// The cloud-init engine.
pub struct Engine<'a> {
    runner: &'a mut dyn Runner,
    /// Per-instance state root (default `/var/lib/sigmaos-cloud-init`).
    pub state_dir: PathBuf,
    /// Instance id for per-instance semantics.
    pub instance_id: String,
    /// SSH public keys sourced from datasource meta-data (ConfigDrive/NoCloud).
    /// Injected into the first non-default user's `authorized_keys` on first boot.
    pub datasource_ssh_keys: Vec<String>,
}

impl<'a> Engine<'a> {
    /// New engine over `runner` with the given state dir + instance id.
    pub fn new(runner: &'a mut dyn Runner, state_dir: PathBuf, instance_id: String) -> Self {
        Self {
            runner,
            state_dir,
            instance_id,
            datasource_ssh_keys: Vec::new(),
        }
    }

    /// Convenience constructor from a datasource.
    pub fn for_datasource(runner: &'a mut dyn Runner, ds: &DataSource, state_dir: PathBuf) -> Self {
        Self {
            runner,
            state_dir,
            instance_id: ds_instance_id(ds),
            datasource_ssh_keys: ds.ssh_public_keys.clone(),
        }
    }

    /// Convenience constructor from an OpenNebula [`OneContext`].
    ///
    /// Wires the parsed `eth0_address`/`eth0_mask`/`eth0_gateway`/`dhcp_all`
    /// fields from the context into the engine so that `cc_network_config`
    /// produces the correct [`Action::ConfigureNetworkInterface`] actions for
    /// the VM's eth0 interface.
    ///
    /// If the context carries a `CloudConfig` (from inline `USERDATA` or a
    /// `user-data` file), that config is merged with the synthesised network
    /// interface entry: the network entry takes precedence over any
    /// `network_interfaces:` entries already present in the user-data.
    pub fn for_one_context(
        runner: &'a mut dyn Runner,
        ctx: &OneContext,
        state_dir: PathBuf,
    ) -> (Self, CloudConfig) {
        let instance_id = ctx.instance_id();

        // Build a base CloudConfig — either from the inline cloud-config or empty.
        let mut cfg = ctx.config.clone().unwrap_or_else(|| CloudConfig {
            hostname: ctx.hostname.clone(),
            ..Default::default()
        });

        // Set hostname from context if not already in the cloud-config.
        if cfg.hostname.is_none() {
            if let Some(h) = &ctx.hostname {
                cfg.hostname = Some(h.clone());
            }
        }

        // Synthesise the eth0 network_interfaces entry from OpenNebula context vars.
        let eth0_iface = one_context_network_interface(ctx);

        // Prepend the synthesised eth0 entry; drop any prior eth0 entry from
        // user-data so the OpenNebula context is authoritative for eth0.
        cfg.network_interfaces.retain(|i| i.interface != "eth0");
        cfg.network_interfaces.insert(0, eth0_iface);

        let engine = Self {
            runner,
            state_dir,
            instance_id,
            datasource_ssh_keys: ctx.ssh_public_keys.clone(),
        };
        (engine, cfg)
    }

    /// Convenience constructor from a ConfigDrive v2 datasource.
    ///
    /// Wires `meta.ssh_keys` from the ConfigDrive `meta_data.json` into
    /// `datasource_ssh_keys` so that `cc_ssh_inject_keys` injects them into
    /// the first non-default user's `authorized_keys` on first boot.
    ///
    /// Returns the engine and the effective `CloudConfig` (from `user_data`
    /// if present, else an empty config with the hostname set from meta-data).
    pub fn for_configdrive(
        runner: &'a mut dyn Runner,
        cd: &ConfigDrive,
        state_dir: PathBuf,
    ) -> (Self, CloudConfig) {
        let instance_id = cd.meta.instance_id.clone().unwrap_or_else(|| {
            // Stable fallback: FNV-1a of the root path.
            let mut h: u64 = 0xcbf29ce484222325u64;
            for b in cd.root.to_string_lossy().as_bytes() {
                h ^= *b as u64;
                h = h.wrapping_mul(0x100000001b3u64);
            }
            format!("configdrive-{h:016x}")
        });

        // Build the effective CloudConfig from user_data if present,
        // else an empty config carrying the hostname hint.
        let mut cfg = cd.config.clone().unwrap_or_else(|| CloudConfig {
            hostname: cd.meta.hostname.clone(),
            ..Default::default()
        });

        // Fill in hostname from meta-data if the cloud-config left it blank.
        if cfg.hostname.is_none() {
            if let Some(h) = &cd.meta.hostname {
                cfg.hostname = Some(h.clone());
            }
        }

        // Extract SSH public keys from meta_data.json public_keys map.
        let datasource_ssh_keys: Vec<String> = cd
            .meta
            .ssh_keys
            .iter()
            .map(|k| k.public_key.clone())
            .filter(|k| !k.is_empty())
            .collect();

        let engine = Self {
            runner,
            state_dir,
            instance_id,
            datasource_ssh_keys,
        };
        (engine, cfg)
    }

    fn module_marker(&self, module: &str) -> PathBuf {
        self.state_dir
            .join("instances")
            .join(&self.instance_id)
            .join(module)
    }

    fn already_ran(&self, module: &str) -> bool {
        self.module_marker(module).exists()
    }

    fn mark_ran(&self, module: &str) -> Result<(), EngineError> {
        let p = self.module_marker(module);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| EngineError::State(e.to_string()))?;
        }
        std::fs::write(&p, b"").map_err(|e| EngineError::State(e.to_string()))
    }

    /// Build the module plan without executing anything.
    pub fn plan(&mut self, cfg: &CloudConfig) -> Result<Vec<ModuleReport>, EngineError> {
        let mut reports = Vec::new();
        // Per-boot module first.
        reports.push(self.bootcmd_report(cfg));
        for (name, actions, note) in self.instance_modules(cfg)? {
            let ran = self.already_ran(name);
            reports.push(ModuleReport {
                module: name.to_string(),
                actions: if ran { Vec::new() } else { actions },
                skipped_per_instance: ran,
                note,
            });
        }
        Ok(reports)
    }

    /// Apply the plan. Per-instance modules already marked are skipped;
    /// each module is marked only after all its actions succeed.
    pub fn apply(&mut self, cfg: &CloudConfig) -> Result<Vec<ModuleReport>, EngineError> {
        let mut reports = self.plan(cfg)?;
        // bootcmd always runs.
        let boot = &mut reports[0];
        if !boot.actions.is_empty() {
            self.exec_actions("cc_bootcmd", &boot.actions.clone())?;
        }
        for report in reports.iter_mut().skip(1) {
            if report.skipped_per_instance {
                continue;
            }
            let module = report.module.clone();
            let actions = report.actions.clone();
            self.exec_actions(&module, &actions)?;
            self.mark_ran(&module)?;
            report.note = Some("applied".into());
        }
        Ok(reports)
    }

    fn exec_actions(&mut self, module: &str, actions: &[Action]) -> Result<(), EngineError> {
        for a in actions {
            apply_action(self.runner, a).map_err(|err| EngineError::Apply {
                module: module.to_string(),
                err,
            })?;
        }
        Ok(())
    }

    fn bootcmd_report(&mut self, cfg: &CloudConfig) -> ModuleReport {
        ModuleReport {
            module: "cc_bootcmd".into(),
            actions: cfg
                .bootcmd
                .iter()
                .map(|c| Action::Run {
                    argv: c.argv.clone(),
                })
                .collect(),
            skipped_per_instance: false,
            note: Some("per-boot frequency".into()),
        }
    }

    /// Ordered per-instance modules: (name, actions, note).
    fn instance_modules(&mut self, cfg: &CloudConfig) -> Result<Vec<ModulePlan>, EngineError> {
        let mut out: Vec<ModulePlan> = Vec::new();

        // cc_set_hostname + hosts management
        let mut host_actions = Vec::new();
        if !cfg.preserve_hostname {
            let name = cfg
                .fqdn
                .as_deref()
                .or(cfg.hostname.as_deref())
                .map(short_hostname);
            if let Some(h) = name {
                host_actions.push(Action::SetHostname {
                    hostname: h.clone(),
                });
                if cfg.manage_etc_hosts.unwrap_or(true) {
                    host_actions.push(Action::ManageHosts {
                        name: cfg.fqdn.clone().unwrap_or_else(|| h.clone()),
                    });
                }
            }
        } else {
            host_actions.push(Action::Skipped {
                reason: "preserve_hostname is set".into(),
            });
        }
        out.push(("cc_set_hostname", host_actions, None));

        // cc_locale + timezone
        let mut locale_actions = Vec::new();
        if let Some(l) = &cfg.locale {
            locale_actions.push(Action::SetLocale { locale: l.clone() });
        }
        if let Some(tz) = &cfg.timezone {
            locale_actions.push(Action::SetTimezone {
                timezone: tz.clone(),
            });
        }
        out.push(("cc_locale", locale_actions, None));

        // cc_users
        out.push(("cc_users", self.user_actions(cfg), None));

        // cc_ssh
        let mut ssh_actions = Vec::new();
        if cfg.ssh_deletekeys {
            ssh_actions.push(Action::RegenerateSshHostKeys);
        }
        if let Some(pw) = cfg.ssh_pwauth {
            ssh_actions.push(Action::SetSshPasswordAuth { enabled: pw });
        }
        out.push(("cc_ssh", ssh_actions, None));

        // cc_ssh_inject_keys — inject datasource SSH public keys into the first
        // user's authorized_keys.  Runs when the datasource provided keys that
        // weren't already included in cc_users ssh_authorized_keys.
        let inject_keys_actions: Vec<Action> = if !self.datasource_ssh_keys.is_empty() {
            // Find the first non-default user from the cloud-config; fall back
            // to "ubuntu" (Debian/Ubuntu cloud images default user).
            let target_user = cfg
                .users
                .iter()
                .find(|u| u.active && u.name != "default")
                .map(|u| u.name.clone())
                .unwrap_or_else(|| "ubuntu".to_string());
            vec![Action::InjectSshKeys {
                username: target_user,
                public_keys: self.datasource_ssh_keys.clone(),
            }]
        } else {
            Vec::new()
        };
        out.push(("cc_ssh_inject_keys", inject_keys_actions, None));

        // cc_package_update / cc_package_upgrade
        let mut pkg_actions = Vec::new();
        if cfg.package_update {
            pkg_actions.push(Action::Run {
                argv: vec!["apt-get".into(), "update".into()],
            });
        }
        if cfg.package_upgrade {
            pkg_actions.push(Action::Run {
                argv: vec!["apt-get".into(), "-y".into(), "upgrade".into()],
            });
        }
        let note = if cfg.package_reboot_if_required {
            Some("package_reboot_if_required set — reboot decision left to caller".to_string())
        } else {
            None
        };
        out.push(("cc_package_update", pkg_actions, note));

        // cc_write_files
        out.push(("cc_write_files", self.write_file_actions(cfg)?, None));

        // cc_runcmd
        out.push((
            "cc_runcmd",
            cfg.runcmd
                .iter()
                .map(|c| Action::Run {
                    argv: c.argv.clone(),
                })
                .collect(),
            None,
        ));

        // cc_packages — install packages at first boot (after update/upgrade).
        let pkg_install_actions: Vec<Action> = if cfg.packages.is_empty() {
            Vec::new()
        } else {
            vec![Action::InstallPackages {
                packages: cfg.packages.clone(),
            }]
        };
        out.push(("cc_packages", pkg_install_actions, None));

        // cc_ntp — configure NTP servers.
        let ntp_actions: Vec<Action> = if cfg.ntp_servers.is_empty() {
            Vec::new()
        } else {
            vec![Action::ConfigureNtp {
                servers: cfg.ntp_servers.clone(),
            }]
        };
        out.push(("cc_ntp", ntp_actions, None));

        // cc_network_config — configure network interfaces.
        let net_actions: Vec<Action> = cfg
            .network_interfaces
            .iter()
            .map(|iface| Action::ConfigureNetworkInterface {
                interface: iface.interface.clone(),
                address: iface.address.clone(),
                gateway: iface.gateway.clone(),
                nameservers: iface.nameservers.clone(),
            })
            .collect();
        out.push(("cc_network_config", net_actions, None));

        // cc_disk_setup — partition block devices at first boot.
        //
        // Runs before growpart/resizefs so storage is ready for subsequent
        // modules (filesystem format, mount, package install).
        let disk_setup_actions: Vec<Action> = cfg
            .disk_setup
            .iter()
            .map(|ds| {
                use crate::userdata::PartTableType;
                Action::DiskSetup {
                    device: ds.device.clone(),
                    table_type: match ds.table_type {
                        PartTableType::Gpt => "gpt".to_string(),
                        PartTableType::Mbr => "mbr".to_string(),
                    },
                    overwrite: ds.overwrite,
                    partitions: ds
                        .partitions
                        .iter()
                        .map(|p| (p.num, p.part_type.clone(), p.size.clone(), p.flags.clone()))
                        .collect(),
                }
            })
            .collect();
        out.push(("cc_disk_setup", disk_setup_actions, None));

        // cc_fs_setup — format partitions at first boot.
        //
        // Runs after cc_disk_setup so the target partitions exist.
        let fs_setup_actions: Vec<Action> = cfg
            .fs_setup
            .iter()
            .map(|fs| Action::FsSetup {
                label: fs.label.clone(),
                device: fs.device.clone(),
                filesystem: fs.filesystem.clone(),
                overwrite: fs.overwrite,
                extra_opts: fs.extra_opts.clone(),
            })
            .collect();
        out.push(("cc_fs_setup", fs_setup_actions, None));

        // cc_growpart — expand partition to fill device (e.g. after flash to SD card).
        let growpart_actions: Vec<Action> = match &cfg.growpart {
            Some(gp) => vec![Action::GrowPart {
                device: gp.device.clone(),
                partition: gp.partition,
            }],
            None => Vec::new(),
        };
        out.push(("cc_growpart", growpart_actions, None));

        // cc_resizefs — resize filesystem after growpart.
        let resizefs_actions: Vec<Action> = match &cfg.resizefs {
            Some(rf) => vec![Action::ResizeFs {
                device: rf.device.clone(),
            }],
            None => Vec::new(),
        };
        out.push(("cc_resizefs", resizefs_actions, None));

        // cc_final_message — log completion banner.
        let final_actions: Vec<Action> = match &cfg.final_message {
            Some(msg) => vec![Action::FinalMessage {
                message: msg.clone(),
            }],
            None => Vec::new(),
        };
        out.push(("cc_final_message", final_actions, None));

        // cc_wifi — configure Wi-Fi networks via wpa_supplicant.
        let wifi_actions: Vec<Action> = cfg
            .wifi_networks
            .iter()
            .map(|net| Action::ConfigureWifi {
                ssid: net.ssid.clone(),
                password: net.password.clone(),
                hidden: net.hidden,
                priority: net.priority,
            })
            .collect();
        out.push(("cc_wifi", wifi_actions, None));

        // cc_bootconfig — ARM SBC boot parameters and device-tree overlays.
        let bootconfig_actions: Vec<Action> = cfg
            .bootconfig
            .iter()
            .map(|bc| Action::ConfigureBootConfig {
                target: bc.target.clone(),
                extra_args: bc.extra_args.clone(),
                dt_overlays: bc.dt_overlays.clone(),
                rpi_config: bc.rpi_config.clone(),
            })
            .collect();
        out.push(("cc_bootconfig", bootconfig_actions, None));

        Ok(out)
    }

    fn user_actions(&mut self, cfg: &CloudConfig) -> Vec<Action> {
        let mut actions = Vec::new();
        let mut seen = BTreeSet::new();
        for u in &cfg.users {
            if !u.active || u.name == "default" {
                // cloud-init's implicit `default` user is handled by the
                // distro; skip unless explicitly configured otherwise.
                continue;
            }
            if !seen.insert(u.name.clone()) {
                continue;
            }
            actions.extend(user_module_actions(u));
        }
        actions
    }

    fn write_file_actions(&mut self, cfg: &CloudConfig) -> Result<Vec<Action>, EngineError> {
        let mut actions = Vec::new();
        for f in &cfg.write_files {
            if !f.path.starts_with('/') {
                // cloud-init requires absolute paths; skip unsafe entries.
                actions.push(Action::Skipped {
                    reason: format!("write_files path '{}' is not absolute", f.path),
                });
                continue;
            }
            // Block path traversal: /etc/../../root/.ssh/authorized_keys is
            // absolute but resolves outside /etc. Reject any path containing "..".
            if std::path::Path::new(&f.path)
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            {
                actions.push(Action::Skipped {
                    reason: format!("write_files path '{}' contains '..' traversal", f.path),
                });
                continue;
            }
            let content = match f.encoding.as_deref() {
                Some("b64") | Some("base64") => base64::engine::general_purpose::STANDARD
                    .decode(f.content.trim())
                    .map(|b| String::from_utf8_lossy(&b).to_string())
                    .map_err(|e| EngineError::B64 {
                        path: f.path.clone(),
                        err: e.to_string(),
                    })?,
                _ => f.content.clone(),
            };
            actions.push(Action::WriteFile {
                path: f.path.clone(),
                content,
                mode: f.permissions.clone(),
                owner: f.owner.clone(),
            });
        }
        Ok(actions)
    }
}

/// One planned per-instance module: name, actions, optional note.
type ModulePlan = (&'static str, Vec<Action>, Option<String>);

/// Reduce an fqdn/hostname to its short form for `/etc/hostname`.
fn short_hostname(name: &str) -> String {
    name.split('.').next().unwrap_or(name).to_string()
}

/// Build a [`NetworkInterface`] for `eth0` from an OpenNebula [`OneContext`].
///
/// When `ctx.dhcp_all` is true, the address is `"dhcp"` regardless of any
/// static IP fields.  When `ctx.eth0_address` is set, the address is the
/// CIDR/static IP value.  When neither is present, the address defaults to
/// `"dhcp"`.
///
/// The subnet mask is appended to the address as a CIDR prefix when the
/// address is a bare dotted-decimal and `eth0_mask` is also set (e.g.
/// `"192.168.1.10"` + `"255.255.255.0"` becomes `"192.168.1.10/24"`).
fn one_context_network_interface(ctx: &OneContext) -> NetworkInterface {
    let address = if ctx.dhcp_all {
        "dhcp".to_string()
    } else if let Some(ref ip) = ctx.eth0_address {
        // If the address is already CIDR (contains '/') leave it alone;
        // otherwise try to compute the prefix length from the mask.
        if ip.contains('/') {
            ip.clone()
        } else if let Some(ref mask) = ctx.eth0_mask {
            let prefix = mask_to_prefix(mask);
            format!("{ip}/{prefix}")
        } else {
            ip.clone()
        }
    } else {
        "dhcp".to_string()
    };

    NetworkInterface {
        interface: "eth0".to_string(),
        address,
        gateway: ctx.eth0_gateway.clone(),
        nameservers: ctx.nameservers.clone(),
    }
}

/// Convert a dotted-decimal subnet mask or CIDR prefix string to a prefix length.
///
/// `"255.255.255.0"` → `"24"`, `"24"` → `"24"`, invalid → `"0"`.
fn mask_to_prefix(mask: &str) -> String {
    // If already numeric (CIDR prefix), return as-is.
    if let Ok(n) = mask.parse::<u8>() {
        return n.to_string();
    }
    // Otherwise treat as dotted-decimal.
    let parts: Vec<u8> = mask
        .split('.')
        .filter_map(|p| p.parse::<u8>().ok())
        .collect();
    if parts.len() != 4 {
        return "0".to_string();
    }
    let bits: u32 = parts.iter().fold(0u32, |acc, &b| (acc << 8) | b as u32);
    bits.count_ones().to_string()
}

/// Build the action list for one user entry (cloud-init `cc_users_groups`
/// semantics, Debian useradd/usermod backend).
fn user_module_actions(u: &UserConfig) -> Vec<Action> {
    let mut a = Vec::new();
    let mut argv = vec!["useradd".into()];
    argv.push("--create-home".into());
    if let Some(sh) = &u.shell {
        argv.push("--shell".into());
        argv.push(sh.clone());
    }
    if let Some(g) = &u.group {
        argv.push("--gid".into());
        argv.push(g.clone());
    }
    if let Some(uid) = u.uid {
        argv.push("--uid".into());
        argv.push(uid.to_string());
    }
    if let Some(gecos) = &u.gecos {
        argv.push("--comment".into());
        argv.push(gecos.clone());
    }
    if let Some(home) = &u.homedir {
        argv.push("--home-dir".into());
        argv.push(home.clone());
    }
    argv.push(u.name.clone());
    a.push(Action::Run { argv });

    if !u.groups.is_empty() {
        let mut gargv = vec!["usermod".into(), "--append".into(), "--groups".into()];
        gargv.push(u.groups.join(","));
        gargv.push(u.name.clone());
        a.push(Action::Run { argv: gargv });
    }
    if u.lock_passwd {
        a.push(Action::Run {
            argv: vec!["usermod".into(), "--lock".into(), u.name.clone()],
        });
    }
    if let Some(rule) = &u.sudo {
        let home = u
            .homedir
            .clone()
            .unwrap_or_else(|| format!("/home/{}", u.name));
        let _ = home;
        a.push(Action::WriteFile {
            path: format!("/etc/sudoers.d/90-cloud-init-{name}", name = u.name),
            content: format!("{} {}\n", u.name, rule),
            mode: Some("0440".into()),
            owner: Some("root:root".into()),
        });
    }
    if !u.ssh_authorized_keys.is_empty() {
        let home = u
            .homedir
            .clone()
            .unwrap_or_else(|| format!("/home/{}", u.name));
        a.push(Action::Run {
            argv: vec![
                "install".into(),
                "-d".into(),
                "-m".into(),
                "0700".into(),
                "-o".into(),
                u.name.clone(),
                "-g".into(),
                u.group.clone().unwrap_or_else(|| u.name.clone()),
                format!("{home}/.ssh"),
            ],
        });
        a.push(Action::WriteFile {
            path: format!("{home}/.ssh/authorized_keys"),
            content: format!("{}\n", u.ssh_authorized_keys.join("\n")),
            mode: Some("0600".into()),
            owner: Some(format!(
                "{}:{}",
                u.name,
                u.group.clone().unwrap_or_else(|| u.name.clone())
            )),
        });
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::FakeRunner;
    use crate::userdata::parse_cloud_config;
    use std::path::Path;

    fn engine_with(tag: &str, files: &[(&str, &str)]) -> (FakeRunner, PathBuf, String) {
        let mut r = crate::runner::FakeRunner::new();
        for (p, c) in files {
            r.seed(p, c);
        }
        let state = std::env::temp_dir().join(format!(
            "ci-state-{}-{}-{}",
            std::process::id(),
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&state);
        (r, state, format!("iid-{tag}"))
    }

    #[test]
    fn plan_covers_hostname_and_locale() {
        // Arrange
        let cfg = parse_cloud_config(
            "#cloud-config\nfqdn: vm.example.com\nlocale: en_US.UTF-8\ntimezone: UTC\n",
        )
        .unwrap();
        let (mut r, state, iid) = engine_with("t", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        let reports = e.plan(&cfg).unwrap();
        // Assert
        let host = reports
            .iter()
            .find(|r| r.module == "cc_set_hostname")
            .unwrap();
        assert!(host
            .actions
            .iter()
            .any(|a| matches!(a, Action::SetHostname { hostname } if hostname == "vm")));
        assert!(host
            .actions
            .iter()
            .any(|a| matches!(a, Action::ManageHosts { .. })));
        let loc = reports.iter().find(|r| r.module == "cc_locale").unwrap();
        assert_eq!(loc.actions.len(), 2);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn preserve_hostname_skips() {
        // Arrange
        let cfg =
            parse_cloud_config("#cloud-config\nhostname: x\npreserve_hostname: true\n").unwrap();
        let (mut r, state, iid) = engine_with("t", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        let reports = e.plan(&cfg).unwrap();
        // Assert
        let host = reports
            .iter()
            .find(|r| r.module == "cc_set_hostname")
            .unwrap();
        assert!(host
            .actions
            .iter()
            .all(|a| matches!(a, Action::Skipped { .. })));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn per_instance_modules_run_once() {
        // Arrange
        let cfg = parse_cloud_config("#cloud-config\nhostname: once\n").unwrap();
        let (mut r, state, iid) = engine_with("t", &[]);
        {
            let mut e = Engine::new(&mut r, state.clone(), iid.clone());
            e.apply(&cfg).unwrap();
        }
        // Act — second engine, same instance id
        let mut e2 = Engine::new(&mut r, state.clone(), iid);
        let reports = e2.plan(&cfg).unwrap();
        // Assert
        let host = reports
            .iter()
            .find(|r| r.module == "cc_set_hostname")
            .unwrap();
        assert!(host.skipped_per_instance);
        // bootcmd still reports (per-boot)
        assert!(!reports[0].skipped_per_instance);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn bootcmd_is_per_boot() {
        // Arrange
        let cfg = parse_cloud_config("#cloud-config\nbootcmd: [echo, boot]\n").unwrap();
        let (mut r, state, iid) = engine_with("t", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        e.apply(&cfg).unwrap();
        // Assert — ran twice
        let boot_runs = r.commands.iter().filter(|c| c[0] == "echo").count();
        assert_eq!(boot_runs, 2);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn user_module_emits_useradd_and_keys() {
        // Arrange
        let cfg = parse_cloud_config(
            "#cloud-config\nusers:\n  - name: alice\n    ssh_authorized_keys: [ssh-ed25519 AAAA]\n    sudo: ALL=(ALL) NOPASSWD:ALL\n",
        )
        .unwrap();
        let (mut r, state, iid) = engine_with("t", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        // Assert
        let cmds: Vec<String> = r.commands.iter().map(|c| c.join(" ")).collect();
        assert!(cmds
            .iter()
            .any(|c| c.starts_with("useradd") && c.contains("alice")));
        assert!(cmds.iter().any(|c| c.starts_with("usermod --lock alice")));
        let keys = r
            .files
            .get(Path::new("/home/alice/.ssh/authorized_keys"))
            .unwrap();
        assert!(keys.contains("ssh-ed25519 AAAA"));
        let sudoers = r
            .files
            .get(Path::new("/etc/sudoers.d/90-cloud-init-alice"))
            .unwrap();
        assert!(sudoers.contains("alice ALL=(ALL) NOPASSWD:ALL"));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn write_files_b64_decodes() {
        // Arrange — "aGk=" = "hi"
        let cfg = parse_cloud_config(
            "#cloud-config\nwrite_files:\n  - path: /etc/x\n    encoding: b64\n    content: aGk=\n",
        )
        .unwrap();
        let (mut r, state, iid) = engine_with("t", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        // Assert
        assert_eq!(
            r.files.get(Path::new("/etc/x")).map(|s| s.as_str()),
            Some("hi")
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn bad_b64_is_error() {
        // Arrange
        let cfg = parse_cloud_config(
            "#cloud-config\nwrite_files:\n  - path: /etc/x\n    encoding: b64\n    content: '!!!'\n",
        )
        .unwrap();
        let (mut r, state, iid) = engine_with("t", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        let res = e.apply(&cfg);
        // Assert
        assert!(res.is_err());
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_installs_packages() {
        // Arrange
        let cfg = parse_cloud_config("#cloud-config\npackages:\n  - curl\n  - wget\n").unwrap();
        let (mut r, state, iid) = engine_with("pkg", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        // Assert — apt-get install -y curl wget was run
        let cmds: Vec<String> = r.commands.iter().map(|c| c.join(" ")).collect();
        assert!(cmds
            .iter()
            .any(|c| c.contains("apt-get install") && c.contains("curl")));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_configures_ntp() {
        // Arrange
        let cfg = parse_cloud_config("#cloud-config\nntp_servers:\n  - ntp.ubuntu.com\n").unwrap();
        let (mut r, state, iid) = engine_with("ntp", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        // Assert — timesyncd drop-in written
        let dropin = Path::new("/etc/systemd/timesyncd.conf.d/50-sigmaos-cloud-init.conf");
        let c = r.files.get(dropin).unwrap();
        assert!(c.contains("ntp.ubuntu.com"));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_configures_network_dhcp() {
        // Arrange
        let cfg = parse_cloud_config(
            "#cloud-config\nnetwork_interfaces:\n  - interface: eth0\n    address: dhcp\n",
        )
        .unwrap();
        let (mut r, state, iid) = engine_with("net", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        // Assert — networkd .network file written
        let p = Path::new("/etc/systemd/network/60-sigmaos-cloud-init-eth0.network");
        let c = r.files.get(p).unwrap();
        assert!(c.contains("DHCP=yes"));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_growpart_and_resizefs_plan() {
        // Arrange
        let cfg = parse_cloud_config(
            "#cloud-config\ngrowpart:\n  device: /dev/mmcblk0\n  partition: 1\nresizefs: /dev/mmcblk0p1\n",
        )
        .unwrap();
        let (mut r, state, iid) = engine_with("gp", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        let reports = e.plan(&cfg).unwrap();
        // Assert
        let gp = reports.iter().find(|r| r.module == "cc_growpart").unwrap();
        assert!(gp.actions.iter().any(|a| matches!(a,
            Action::GrowPart { device, partition } if device == "/dev/mmcblk0" && *partition == 1
        )));
        let rf = reports.iter().find(|r| r.module == "cc_resizefs").unwrap();
        assert!(rf.actions.iter().any(|a| matches!(a,
            Action::ResizeFs { device } if device == "/dev/mmcblk0p1"
        )));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_final_message() {
        // Arrange
        let cfg =
            parse_cloud_config("#cloud-config\nfinal_message: \"first boot done\"\n").unwrap();
        let (mut r, state, iid) = engine_with("fm", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        // Assert — result.json written
        let p = Path::new("/run/sigmaos-cloud-init/result.json");
        let c = r.files.get(p).unwrap();
        assert!(c.contains("first boot done"));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_configures_wifi() {
        // Arrange
        let cfg = parse_cloud_config(
            "#cloud-config\nwifi_networks:\n  - ssid: TestNet\n    password: secret\n",
        )
        .unwrap();
        let (mut r, state, iid) = engine_with("wifi", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        // Assert — wpa_supplicant.conf written
        let path = Path::new("/etc/wpa_supplicant/wpa_supplicant.conf");
        let c = r.files.get(path).unwrap();
        assert!(c.contains("TestNet"));
        assert!(c.contains("secret"));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_bootconfig_rpi_plan_produced() {
        // Arrange
        let cfg = parse_cloud_config(concat!(
            "#cloud-config\n",
            "bootconfig:\n",
            "  target: rpi\n",
            "  extra_args:\n",
            "    - cgroup_enable=cpuset\n",
            "    - cgroup_enable=memory\n",
            "  dt_overlays:\n",
            "    - dwc2\n",
            "    - i2c-rtc,pcf85063\n",
            "  rpi_config:\n",
            "    - key: gpu_mem\n",
            "      value: \"64\"\n",
        ))
        .unwrap();
        let (mut r, state, iid) = engine_with("bc-rpi", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        let reports = e.plan(&cfg).unwrap();
        // Assert — cc_bootconfig module produced ConfigureBootConfig action
        let bc = reports
            .iter()
            .find(|r| r.module == "cc_bootconfig")
            .unwrap();
        assert_eq!(bc.actions.len(), 1);
        assert!(matches!(
            &bc.actions[0],
            Action::ConfigureBootConfig { target, .. } if target == "rpi"
        ));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_bootconfig_rpi_apply_writes_files() {
        // Arrange
        let cfg = parse_cloud_config(concat!(
            "#cloud-config\n",
            "bootconfig:\n",
            "  target: rpi\n",
            "  extra_args: [\"cgroup_enable=cpuset\"]\n",
            "  dt_overlays: [\"dwc2\"]\n",
            "  rpi_config:\n",
            "    - key: gpu_mem\n",
            "      value: \"64\"\n",
        ))
        .unwrap();
        let (mut r, state, iid) = engine_with("bc-rpi-apply", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        // Assert — cmdline.txt and config.txt written
        let cmdline = r
            .files
            .get(Path::new("/boot/cmdline.txt"))
            .map(|s| s.as_str())
            .unwrap_or("");
        assert!(
            cmdline.contains("cgroup_enable=cpuset"),
            "cmdline.txt missing arg: {cmdline}"
        );
        let config = r
            .files
            .get(Path::new("/boot/config.txt"))
            .map(|s| s.as_str())
            .unwrap_or("");
        assert!(
            config.contains("dtoverlay=dwc2"),
            "config.txt missing overlay: {config}"
        );
        assert!(
            config.contains("gpu_mem=64"),
            "config.txt missing rpi_config: {config}"
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_bootconfig_extlinux_apply_writes_append() {
        // Arrange
        let cfg = parse_cloud_config(concat!(
            "#cloud-config\n",
            "bootconfig:\n",
            "  target: extlinux\n",
            "  extra_args: [\"console=ttyS0,115200\"]\n",
            "  dt_overlays: [\"rockchip/rk3588s-orangepi5\"]\n",
        ))
        .unwrap();
        let (mut r, state, iid) = engine_with("bc-extlinux", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        // Assert
        let conf = r
            .files
            .get(Path::new("/boot/extlinux/extlinux.conf"))
            .map(|s| s.as_str())
            .unwrap_or("");
        assert!(
            conf.contains("console=ttyS0,115200"),
            "extlinux.conf missing arg: {conf}"
        );
        assert!(
            conf.contains("fdtoverlay=rockchip/rk3588s-orangepi5.dtbo"),
            "extlinux.conf missing overlay: {conf}"
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_bootconfig_uboot_apply_writes_uenv() {
        // Arrange
        let cfg = parse_cloud_config(concat!(
            "#cloud-config\n",
            "bootconfig:\n",
            "  target: uboot\n",
            "  extra_args: [\"earlycon\"]\n",
            "  dt_overlays: [\"sun50i-h616-opi-zero2w\"]\n",
        ))
        .unwrap();
        let (mut r, state, iid) = engine_with("bc-uboot", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        e.apply(&cfg).unwrap();
        // Assert
        let uenv = r
            .files
            .get(Path::new("/boot/uEnv.txt"))
            .map(|s| s.as_str())
            .unwrap_or("");
        assert!(
            uenv.contains("fdtoverlays="),
            "uEnv.txt missing fdtoverlays: {uenv}"
        );
        assert!(
            uenv.contains("sun50i-h616-opi-zero2w.dtbo"),
            "uEnv.txt missing overlay filename: {uenv}"
        );
        assert!(
            uenv.contains("earlycon"),
            "uEnv.txt missing extra arg: {uenv}"
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_ssh_inject_keys_from_datasource_aaa() {
        // Arrange: datasource carries SSH key, no user-data keys
        let cfg =
            parse_cloud_config("#cloud-config\nusers:\n  - name: sigma\n    lock_passwd: true\n")
                .unwrap();
        let (mut r, state, iid) = engine_with("ssh-inject", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        e.datasource_ssh_keys = vec!["ssh-ed25519 AAAA datasource-key".into()];
        // Act
        e.apply(&cfg).unwrap();
        // Assert — authorized_keys written for 'sigma'
        let path = Path::new("/home/sigma/.ssh/authorized_keys");
        let content = r.files.get(path).expect("authorized_keys not written");
        assert!(
            content.contains("ssh-ed25519 AAAA datasource-key"),
            "key missing: {content}"
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_ssh_inject_keys_falls_back_to_ubuntu_aaa() {
        // Arrange: no users in config, datasource has keys
        let cfg = parse_cloud_config("#cloud-config\nhostname: cloud-box\n").unwrap();
        let (mut r, state, iid) = engine_with("ssh-inject-fb", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        e.datasource_ssh_keys = vec!["ssh-rsa AAAB fallback-key".into()];
        // Act
        e.apply(&cfg).unwrap();
        // Assert — falls back to 'ubuntu' as default user
        let path = Path::new("/home/ubuntu/.ssh/authorized_keys");
        let content = r
            .files
            .get(path)
            .expect("authorized_keys not written for ubuntu");
        assert!(
            content.contains("ssh-rsa AAAB fallback-key"),
            "key missing: {content}"
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_ssh_inject_keys_noop_when_no_datasource_keys_aaa() {
        // Arrange: no datasource keys
        let cfg = parse_cloud_config("#cloud-config\nhostname: vm\n").unwrap();
        let (mut r, state, iid) = engine_with("ssh-inject-noop", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // e.datasource_ssh_keys is empty by default
        // Act
        let reports = e.plan(&cfg).unwrap();
        // Assert — cc_ssh_inject_keys produces no actions
        let module = reports
            .iter()
            .find(|r| r.module == "cc_ssh_inject_keys")
            .unwrap();
        assert!(module.actions.is_empty());
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_disk_setup_plan_produced_aaa() {
        // Arrange
        let cfg = parse_cloud_config(concat!(
            "#cloud-config\n",
            "disk_setup:\n",
            "  /dev/sda:\n",
            "    table_type: gpt\n",
            "    overwrite: true\n",
            "    partitions:\n",
            "      - num: 1\n",
            "        part_type: efi\n",
            "        size: 512M\n",
            "        flags: [esp]\n",
            "      - num: 2\n",
            "        part_type: linux\n",
            "        size: \"\"\n",
        ))
        .unwrap();
        let (mut r, state, iid) = engine_with("disk-setup", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        let reports = e.plan(&cfg).unwrap();
        // Assert — cc_disk_setup module emits DiskSetup action
        let ds = reports
            .iter()
            .find(|r| r.module == "cc_disk_setup")
            .unwrap();
        assert_eq!(ds.actions.len(), 1);
        assert!(matches!(
            &ds.actions[0],
            Action::DiskSetup { device, .. } if device == "/dev/sda"
        ));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_fs_setup_plan_produced_aaa() {
        // Arrange
        let cfg = parse_cloud_config(concat!(
            "#cloud-config\n",
            "fs_setup:\n",
            "  - device: /dev/sda1\n",
            "    filesystem: vfat\n",
            "    label: EFI\n",
            "    overwrite: true\n",
            "  - device: /dev/sda2\n",
            "    filesystem: btrfs\n",
            "    label: root\n",
        ))
        .unwrap();
        let (mut r, state, iid) = engine_with("fs-setup", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        let reports = e.plan(&cfg).unwrap();
        // Assert — cc_fs_setup module emits two FsSetup actions
        let fs = reports.iter().find(|r| r.module == "cc_fs_setup").unwrap();
        assert_eq!(fs.actions.len(), 2);
        assert!(matches!(
            &fs.actions[0],
            Action::FsSetup { device, filesystem, .. }
                if device == "/dev/sda1" && filesystem == "vfat"
        ));
        assert!(matches!(
            &fs.actions[1],
            Action::FsSetup { device, filesystem, .. }
                if device == "/dev/sda2" && filesystem == "btrfs"
        ));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn engine_disk_setup_runs_before_growpart_aaa() {
        // Arrange: disk_setup + growpart in same config
        let cfg = parse_cloud_config(concat!(
            "#cloud-config\n",
            "disk_setup:\n",
            "  /dev/vda:\n",
            "    table_type: gpt\n",
            "    overwrite: true\n",
            "growpart:\n",
            "  device: /dev/vda\n",
            "  partition: 1\n",
        ))
        .unwrap();
        let (mut r, state, iid) = engine_with("disk-order", &[]);
        let mut e = Engine::new(&mut r, state.clone(), iid);
        // Act
        let reports = e.plan(&cfg).unwrap();
        // Assert — cc_disk_setup appears before cc_growpart in the plan
        let ds_pos = reports
            .iter()
            .position(|r| r.module == "cc_disk_setup")
            .unwrap();
        let gp_pos = reports
            .iter()
            .position(|r| r.module == "cc_growpart")
            .unwrap();
        assert!(
            ds_pos < gp_pos,
            "cc_disk_setup (pos {ds_pos}) must precede cc_growpart (pos {gp_pos})"
        );
        let _ = std::fs::remove_dir_all(&state);
    }
}

#[cfg(test)]
mod one_context_tests {
    use super::*;
    use crate::opennebula::OneContext;
    use crate::runner::FakeRunner;

    fn fake_one_context(
        ip: Option<&str>,
        mask: Option<&str>,
        gateway: Option<&str>,
        dhcp: bool,
        dns: &[&str],
    ) -> OneContext {
        OneContext {
            instance_id: Some("one-test-id".to_string()),
            hostname: Some("test-vm".to_string()),
            ssh_public_keys: Vec::new(),
            username: None,
            config: None,
            nameservers: dns.iter().map(|s| s.to_string()).collect(),
            eth0_address: ip.map(str::to_string),
            eth0_mask: mask.map(str::to_string),
            eth0_gateway: gateway.map(str::to_string),
            dhcp_all: dhcp,
            raw: Default::default(),
            root: std::path::PathBuf::from("/fake/context"),
        }
    }

    fn tmpstate(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "ci-one-ctx-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn for_one_context_static_ip_produces_cidr_aaa() {
        // Arrange: static IP + dotted-decimal mask
        let ctx = fake_one_context(
            Some("192.168.1.10"),
            Some("255.255.255.0"),
            Some("192.168.1.1"),
            false,
            &["8.8.8.8"],
        );
        let mut runner = FakeRunner::new();
        let state = tmpstate("static");
        // Act
        let (_, cfg) = Engine::for_one_context(&mut runner, &ctx, state.clone());
        // Assert
        assert_eq!(cfg.network_interfaces.len(), 1);
        let iface = &cfg.network_interfaces[0];
        assert_eq!(iface.interface, "eth0");
        assert_eq!(iface.address, "192.168.1.10/24");
        assert_eq!(iface.gateway.as_deref(), Some("192.168.1.1"));
        assert_eq!(iface.nameservers, vec!["8.8.8.8"]);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn for_one_context_dhcp_all_overrides_ip_aaa() {
        // Arrange: NETWORK=YES (dhcp_all) even when ETH0_IP is set
        let ctx = fake_one_context(
            Some("10.0.0.5"),
            None,
            Some("10.0.0.1"),
            true, // dhcp_all overrides
            &[],
        );
        let mut runner = FakeRunner::new();
        let state = tmpstate("dhcp");
        // Act
        let (_, cfg) = Engine::for_one_context(&mut runner, &ctx, state.clone());
        // Assert
        let iface = &cfg.network_interfaces[0];
        assert_eq!(iface.address, "dhcp");
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn for_one_context_no_ip_defaults_to_dhcp_aaa() {
        // Arrange: no IP fields at all
        let ctx = fake_one_context(None, None, None, false, &[]);
        let mut runner = FakeRunner::new();
        let state = tmpstate("noip");
        // Act
        let (_, cfg) = Engine::for_one_context(&mut runner, &ctx, state.clone());
        // Assert
        let iface = &cfg.network_interfaces[0];
        assert_eq!(iface.address, "dhcp");
        assert!(iface.gateway.is_none());
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn for_one_context_already_cidr_address_not_doubled_aaa() {
        // Arrange: ETH0_IP is already in CIDR form (should not double-suffix)
        let ctx = fake_one_context(Some("10.10.10.5/24"), None, None, false, &[]);
        let mut runner = FakeRunner::new();
        let state = tmpstate("cidr");
        // Act
        let (_, cfg) = Engine::for_one_context(&mut runner, &ctx, state.clone());
        // Assert
        assert_eq!(cfg.network_interfaces[0].address, "10.10.10.5/24");
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn for_one_context_user_data_eth0_replaced_by_context_aaa() {
        // Arrange: OneContext with a CloudConfig that already has an eth0 entry
        use crate::userdata::parse_cloud_config;
        let inner_cfg = parse_cloud_config(
            "#cloud-config\nnetwork_interfaces:\n  - interface: eth0\n    address: 1.2.3.4\n",
        )
        .unwrap();
        let ctx = OneContext {
            instance_id: Some("one-override".to_string()),
            hostname: Some("vm".to_string()),
            ssh_public_keys: Vec::new(),
            username: None,
            config: Some(inner_cfg),
            nameservers: Vec::new(),
            eth0_address: Some("192.168.99.5".to_string()),
            eth0_mask: Some("255.255.0.0".to_string()),
            eth0_gateway: Some("192.168.99.1".to_string()),
            dhcp_all: false,
            raw: Default::default(),
            root: std::path::PathBuf::from("/fake"),
        };
        let mut runner = FakeRunner::new();
        let state = tmpstate("override");
        // Act
        let (_, cfg) = Engine::for_one_context(&mut runner, &ctx, state.clone());
        // Assert: context overwrites the user-data eth0
        assert_eq!(cfg.network_interfaces.len(), 1);
        let iface = &cfg.network_interfaces[0];
        assert_eq!(iface.address, "192.168.99.5/16");
        assert_eq!(iface.gateway.as_deref(), Some("192.168.99.1"));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn mask_to_prefix_converts_dotted_decimal_aaa() {
        assert_eq!(mask_to_prefix("255.255.255.0"), "24");
        assert_eq!(mask_to_prefix("255.255.0.0"), "16");
        assert_eq!(mask_to_prefix("255.0.0.0"), "8");
        assert_eq!(mask_to_prefix("255.255.255.128"), "25");
    }

    #[test]
    fn mask_to_prefix_passthrough_numeric_aaa() {
        assert_eq!(mask_to_prefix("24"), "24");
        assert_eq!(mask_to_prefix("16"), "16");
    }

    #[test]
    fn for_one_context_engine_instance_id_from_context_aaa() {
        // Arrange
        let ctx = fake_one_context(None, None, None, true, &[]);
        let mut runner = FakeRunner::new();
        let state = tmpstate("iid");
        // Act
        let (engine, _) = Engine::for_one_context(&mut runner, &ctx, state.clone());
        // Assert
        assert_eq!(engine.instance_id, "one-test-id");
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn for_configdrive_wires_ssh_keys_from_meta_data_aaa() {
        use crate::configdrive::{MetaData, SshKey};
        use std::path::PathBuf;
        // Arrange: a ConfigDrive with SSH keys in meta_data.json
        let cd = crate::configdrive::ConfigDrive {
            meta: MetaData {
                instance_id: Some("cd-test-id".to_string()),
                hostname: Some("cd-host".to_string()),
                ssh_keys: vec![
                    SshKey {
                        name: "default".to_string(),
                        public_key: "ssh-ed25519 AAAA testkey".to_string(),
                    },
                    SshKey {
                        name: "extra".to_string(),
                        public_key: "ssh-rsa BBBB testkey2".to_string(),
                    },
                ],
                extra: Default::default(),
            },
            config: None,
            root: PathBuf::from("/mnt/configdrive"),
        };
        let mut runner = FakeRunner::new();
        let state = tmpstate("cd-ssh");
        // Act
        let (engine, cfg) = Engine::for_configdrive(&mut runner, &cd, state.clone());
        // Assert — SSH keys wired in; instance-id and hostname taken from meta
        assert_eq!(engine.instance_id, "cd-test-id");
        assert_eq!(
            engine.datasource_ssh_keys,
            vec!["ssh-ed25519 AAAA testkey", "ssh-rsa BBBB testkey2"]
        );
        assert_eq!(cfg.hostname, Some("cd-host".to_string()));
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn for_configdrive_empty_ssh_keys_when_none_in_meta_aaa() {
        use crate::configdrive::MetaData;
        use std::path::PathBuf;
        // Arrange: a ConfigDrive with no SSH keys in meta_data
        let cd = crate::configdrive::ConfigDrive {
            meta: MetaData {
                instance_id: Some("cd-nk-id".to_string()),
                hostname: None,
                ssh_keys: vec![],
                extra: Default::default(),
            },
            config: None,
            root: PathBuf::from("/mnt/configdrive"),
        };
        let mut runner = FakeRunner::new();
        let state = tmpstate("cd-nokey");
        // Act
        let (engine, _cfg) = Engine::for_configdrive(&mut runner, &cd, state.clone());
        // Assert
        assert!(engine.datasource_ssh_keys.is_empty());
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn for_configdrive_instance_id_fallback_when_none_aaa() {
        use crate::configdrive::MetaData;
        use std::path::PathBuf;
        // Arrange: no instance_id in meta
        let cd = crate::configdrive::ConfigDrive {
            meta: MetaData {
                instance_id: None,
                hostname: None,
                ssh_keys: vec![],
                extra: Default::default(),
            },
            config: None,
            root: PathBuf::from("/mnt/cd-fallback"),
        };
        let mut runner = FakeRunner::new();
        let state = tmpstate("cd-fallback");
        // Act
        let (engine, _cfg) = Engine::for_configdrive(&mut runner, &cd, state.clone());
        // Assert — fallback id starts with "configdrive-"
        assert!(
            engine.instance_id.starts_with("configdrive-"),
            "expected configdrive- prefix, got: {}",
            engine.instance_id
        );
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn for_configdrive_ssh_inject_plan_produces_actions_aaa() {
        use crate::configdrive::{MetaData, SshKey};
        use crate::plan::Action;
        use crate::userdata::parse_cloud_config;
        use std::path::PathBuf;
        // Arrange: ConfigDrive with one SSH key and a cloud-config with a user
        let cc = parse_cloud_config(
            "#cloud-config\nhostname: cdhost\nusers:\n  - name: cduser\n    sudo: ALL=(ALL) NOPASSWD:ALL\n",
        )
        .unwrap();
        let cd = crate::configdrive::ConfigDrive {
            meta: MetaData {
                instance_id: Some("cd-inject-id".to_string()),
                hostname: Some("cdhost".to_string()),
                ssh_keys: vec![SshKey {
                    name: "default".to_string(),
                    public_key: "ssh-ed25519 AAAA injected-key".to_string(),
                }],
                extra: Default::default(),
            },
            config: Some(cc),
            root: PathBuf::from("/mnt/configdrive-inject"),
        };
        let mut runner = FakeRunner::new();
        let state = tmpstate("cd-inject");
        // Act
        let (mut engine, cfg) = Engine::for_configdrive(&mut runner, &cd, state.clone());
        let reports = engine.plan(&cfg).unwrap();
        // Assert — cc_ssh_inject_keys produces at least one InjectSshKeys action
        let inject_report = reports
            .iter()
            .find(|r| r.module == "cc_ssh_inject_keys")
            .expect("cc_ssh_inject_keys module missing");
        let has_inject = inject_report.actions.iter().any(|a| {
            matches!(
                a,
                Action::InjectSshKeys {
                    public_keys,
                    ..
                } if public_keys.contains(&"ssh-ed25519 AAAA injected-key".to_string())
            )
        });
        assert!(
            has_inject,
            "expected InjectSshKeys action with configdrive key"
        );
        let _ = std::fs::remove_dir_all(&state);
    }
}
