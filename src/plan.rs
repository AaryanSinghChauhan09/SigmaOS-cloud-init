//! Execution plan IR — the unit the engine emits and the CLI renders.

use serde::Serialize;
use std::fmt::Write as _;

/// A single planned or executed step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    /// Write a file atomically (temp + rename).
    WriteFile {
        /// Target path.
        path: String,
        /// Content to write.
        content: String,
        /// Octal mode, e.g. `"0644"`.
        mode: Option<String>,
        /// `user:group` owner.
        owner: Option<String>,
    },
    /// Run an argv command (no shell).
    Run {
        /// Command argv.
        argv: Vec<String>,
    },
    /// Set the system hostname.
    SetHostname {
        /// New hostname.
        hostname: String,
    },
    /// Generate `/etc/hosts` entries for fqdn/hostname.
    ManageHosts {
        /// FQDN or hostname to map to 127.0.1.1.
        name: String,
    },
    /// Configure the system locale.
    SetLocale {
        /// Locale string, e.g. `en_US.UTF-8`.
        locale: String,
    },
    /// Set the system timezone.
    SetTimezone {
        /// IANA timezone name.
        timezone: String,
    },
    /// Regenerate SSH host keys.
    RegenerateSshHostKeys,
    /// Configure `PasswordAuthentication` in sshd drop-in.
    SetSshPasswordAuth {
        /// `true` → yes, `false` → no.
        enabled: bool,
    },
    /// Install one or more packages via the distro package manager.
    InstallPackages {
        /// Package names to install.
        packages: Vec<String>,
    },
    /// Expand a block device partition to fill available space (`growpart`).
    GrowPart {
        /// Block device (e.g. `/dev/sda` or `/dev/mmcblk0`).
        device: String,
        /// Partition number (1-based).
        partition: u32,
    },
    /// Resize the filesystem on a device to fill the partition.
    ResizeFs {
        /// Device or mount-point to resize.
        device: String,
    },
    /// Configure NTP servers in the system timesyncd/chrony drop-in.
    ConfigureNtp {
        /// NTP server hostnames/IPs.
        servers: Vec<String>,
    },
    /// Configure a network interface via a systemd-networkd `.network` drop-in.
    ConfigureNetworkInterface {
        /// Interface name (e.g. `eth0`, `wlan0`, `*`).
        interface: String,
        /// Static IPv4 CIDR, or `"dhcp"` / `"auto"`.
        address: String,
        /// Optional default gateway.
        gateway: Option<String>,
        /// DNS resolvers to write.
        nameservers: Vec<String>,
    },
    /// Write the cloud-init completion banner to the system log.
    FinalMessage {
        /// Banner text.
        message: String,
    },
    /// Configure Wi-Fi networks via wpa_supplicant.conf.
    ConfigureWifi {
        /// SSID to connect to.
        ssid: String,
        /// Passphrase/PSK (absent for open networks).
        password: Option<String>,
        /// Scan for hidden SSID.
        hidden: bool,
        /// wpa_supplicant network priority.
        priority: i32,
    },
    /// Configure ARM SBC boot parameters and device-tree overlays.
    ///
    /// Targets:
    /// - `rpi`: writes extra cmdline tokens to `/boot/cmdline.txt` and overlay
    ///   lines to `/boot/config.txt` (Raspberry Pi firmware format).
    /// - `extlinux`: appends APPEND token to `/boot/extlinux/extlinux.conf`.
    /// - `uboot`: writes `fdtoverlays` + `setenv bootargs` to
    ///   `/boot/uEnv.txt` (U-Boot env override).
    ConfigureBootConfig {
        /// Board/boot-loader target: `rpi`, `extlinux`, or `uboot`.
        target: String,
        /// Extra kernel cmdline tokens to append (may be empty).
        extra_args: Vec<String>,
        /// Device-tree overlay names to enable (may be empty).
        dt_overlays: Vec<String>,
        /// Extra key=value params for Raspberry Pi `/boot/config.txt`.
        rpi_config: Vec<(String, String)>,
    },
    /// Inject SSH public keys (from datasource meta-data) into a user's
    /// `authorized_keys` file.
    ///
    /// Keys sourced from ConfigDrive `public_keys` or NoCloud `public-keys`
    /// meta-data are appended to `~<user>/.ssh/authorized_keys`.
    InjectSshKeys {
        /// Target username (the default user for the instance).
        username: String,
        /// SSH public key strings to append.
        public_keys: Vec<String>,
    },
    /// Partition a block device with `parted`/`sgdisk` (cloud-init `disk_setup`).
    DiskSetup {
        /// Target block device (e.g. `/dev/sda`, `/dev/mmcblk0`).
        device: String,
        /// Partition table type: `gpt` or `mbr`.
        table_type: String,
        /// Whether to overwrite an existing partition table.
        overwrite: bool,
        /// Ordered list of partition definitions: (num, part_type, size, flags).
        partitions: Vec<(u32, String, String, Vec<String>)>,
    },
    /// Format a partition with `mkfs.<type>` (cloud-init `fs_setup`).
    FsSetup {
        /// Optional filesystem label.
        label: Option<String>,
        /// Target block device or partition (e.g. `/dev/sda1`).
        device: String,
        /// Filesystem type: `ext4`, `btrfs`, `xfs`, `vfat`, `swap`, etc.
        filesystem: String,
        /// Whether to overwrite an existing filesystem (pass `-F` / `--force`).
        overwrite: bool,
        /// Extra arguments forwarded to `mkfs.<type>`.
        extra_opts: Vec<String>,
    },
    /// Skip marker: module intentionally did nothing.
    Skipped {
        /// Reason.
        reason: String,
    },
}

impl Action {
    /// One-line human description.
    pub fn describe(&self) -> String {
        match self {
            Action::WriteFile { path, .. } => format!("write {path}"),
            Action::Run { argv } => format!("run {}", argv.join(" ")),
            Action::SetHostname { hostname } => format!("set hostname {hostname}"),
            Action::ManageHosts { name } => format!("manage /etc/hosts for {name}"),
            Action::SetLocale { locale } => format!("set locale {locale}"),
            Action::SetTimezone { timezone } => format!("set timezone {timezone}"),
            Action::RegenerateSshHostKeys => "regenerate ssh host keys".into(),
            Action::SetSshPasswordAuth { enabled } => {
                format!(
                    "ssh PasswordAuthentication={}",
                    if *enabled { "yes" } else { "no" }
                )
            }
            Action::InstallPackages { packages } => {
                format!("install packages: {}", packages.join(", "))
            }
            Action::GrowPart { device, partition } => {
                format!("growpart {device} {partition}")
            }
            Action::ResizeFs { device } => format!("resize2fs {device}"),
            Action::ConfigureNtp { servers } => format!("ntp servers: {}", servers.join(", ")),
            Action::ConfigureNetworkInterface {
                interface,
                address,
                gateway,
                nameservers,
            } => {
                let gw = gateway
                    .as_deref()
                    .map(|g| format!(" gateway={g}"))
                    .unwrap_or_default();
                let dns = if nameservers.is_empty() {
                    String::new()
                } else {
                    format!(" dns={}", nameservers.join(","))
                };
                format!("configure network {interface} address={address}{gw}{dns}")
            }
            Action::FinalMessage { message } => format!("final message: {message}"),
            Action::ConfigureWifi {
                ssid,
                password,
                hidden,
                ..
            } => format!(
                "configure wifi ssid='{}' auth={} hidden={}",
                ssid,
                if password.is_some() { "wpa2" } else { "open" },
                hidden
            ),
            Action::ConfigureBootConfig {
                target,
                extra_args,
                dt_overlays,
                ..
            } => format!(
                "configure bootconfig target={target} args={} overlays={}",
                extra_args.join(" "),
                dt_overlays.join(",")
            ),
            Action::InjectSshKeys {
                username,
                public_keys,
            } => format!(
                "inject {} ssh key(s) into {}/.ssh/authorized_keys",
                public_keys.len(),
                username
            ),
            Action::DiskSetup {
                device,
                table_type,
                partitions,
                overwrite,
            } => format!(
                "disk_setup {device} table={table_type} partitions={} overwrite={overwrite}",
                partitions.len()
            ),
            Action::FsSetup {
                device,
                filesystem,
                label,
                overwrite,
                ..
            } => format!(
                "fs_setup {device} fs={filesystem}{} overwrite={overwrite}",
                label
                    .as_deref()
                    .map(|l| format!(" label={l}"))
                    .unwrap_or_default()
            ),
            Action::Skipped { reason } => format!("skip: {reason}"),
        }
    }
}

/// Outcome of one module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModuleReport {
    /// Module name (matches cloud-init module naming where practical).
    pub module: String,
    /// Actions the module produced.
    pub actions: Vec<Action>,
    /// True when the module ran in this instance before (per-instance freq).
    pub skipped_per_instance: bool,
    /// Human-readable note.
    pub note: Option<String>,
}

/// Render a plan as indented text.
pub fn plan_text(reports: &[ModuleReport]) -> String {
    let mut out = String::new();
    for r in reports {
        if r.skipped_per_instance {
            let _ = writeln!(out, "[per-instance] {} — already ran", r.module);
            continue;
        }
        let _ = writeln!(out, "{}:", r.module);
        for a in &r.actions {
            let _ = writeln!(out, "  - {}", a.describe());
        }
        if r.actions.is_empty() {
            let _ = writeln!(out, "  (no actions)");
        }
        if let Some(n) = &r.note {
            let _ = writeln!(out, "  # {n}");
        }
    }
    out
}

/// Render reports as JSON.
pub fn plan_json(reports: &[ModuleReport]) -> serde_json::Result<String> {
    serde_json::to_string_pretty(reports)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_covers_all_variants() {
        // Arrange
        let actions = vec![
            Action::WriteFile {
                path: "/x".into(),
                content: String::new(),
                mode: None,
                owner: None,
            },
            Action::Run {
                argv: vec!["ls".into()],
            },
            Action::SetHostname {
                hostname: "h".into(),
            },
            Action::ManageHosts { name: "h".into() },
            Action::SetLocale { locale: "C".into() },
            Action::SetTimezone {
                timezone: "UTC".into(),
            },
            Action::RegenerateSshHostKeys,
            Action::SetSshPasswordAuth { enabled: false },
            Action::InstallPackages {
                packages: vec!["curl".into()],
            },
            Action::GrowPart {
                device: "/dev/sda".into(),
                partition: 1,
            },
            Action::ResizeFs {
                device: "/dev/sda1".into(),
            },
            Action::ConfigureNtp {
                servers: vec!["pool.ntp.org".into()],
            },
            Action::ConfigureNetworkInterface {
                interface: "eth0".into(),
                address: "dhcp".into(),
                gateway: None,
                nameservers: vec![],
            },
            Action::FinalMessage {
                message: "done".into(),
            },
            Action::ConfigureWifi {
                ssid: "MyNet".into(),
                password: Some("secret".into()),
                hidden: false,
                priority: 0,
            },
            Action::InjectSshKeys {
                username: "ubuntu".into(),
                public_keys: vec!["ssh-ed25519 AAAA".into()],
            },
            Action::DiskSetup {
                device: "/dev/sda".into(),
                table_type: "gpt".into(),
                overwrite: false,
                partitions: vec![(1, "linux".into(), "10G".into(), vec![])],
            },
            Action::FsSetup {
                label: Some("root".into()),
                device: "/dev/sda1".into(),
                filesystem: "ext4".into(),
                overwrite: false,
                extra_opts: vec![],
            },
            Action::Skipped { reason: "r".into() },
        ];
        // Act + Assert — every variant must produce a non-empty description.
        for a in &actions {
            assert!(!a.describe().is_empty());
        }
    }

    #[test]
    fn plan_text_lists_actions() {
        // Arrange
        let reports = vec![ModuleReport {
            module: "cc_set_hostname".into(),
            actions: vec![Action::SetHostname {
                hostname: "vm".into(),
            }],
            skipped_per_instance: false,
            note: None,
        }];
        // Act
        let text = plan_text(&reports);
        // Assert
        assert!(text.contains("cc_set_hostname"));
        assert!(text.contains("set hostname vm"));
    }

    #[test]
    fn plan_json_serializes() {
        // Arrange
        let reports = vec![ModuleReport {
            module: "m".into(),
            actions: vec![Action::Skipped { reason: "x".into() }],
            skipped_per_instance: true,
            note: None,
        }];
        // Act
        let j = plan_json(&reports).unwrap();
        // Assert
        assert!(j.contains("\"module\": \"m\""));
        assert!(j.contains("skipped_per_instance"));
    }
}
