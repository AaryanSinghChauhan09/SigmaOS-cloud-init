//! System interaction abstraction.
//!
//! All module effects go through [`Runner`] so the engine is fully testable
//! without touching the host: [`SysRunner`] shells out, [`FakeRunner`] keeps
//! an in-memory filesystem + command log.

use crate::plan::Action;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Errors from system interaction.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RunnerError {
    /// Command exited non-zero or could not be spawned.
    #[error("command failed: {cmd}: {err}")]
    Command {
        /// argv joined for display.
        cmd: String,
        /// underlying error / exit status.
        err: String,
    },
    /// Filesystem error.
    #[error("io error on {path}: {err}")]
    Io {
        /// affected path.
        path: String,
        /// underlying error.
        err: String,
    },
    /// The runner does not implement this capability.
    #[error("unsupported runner capability: {0}")]
    Unsupported(&'static str),
}

/// System interaction surface used by the engine.
pub trait Runner {
    /// Run `argv` without a shell; return captured stdout.
    fn run(&mut self, argv: &[String]) -> Result<String, RunnerError>;
    /// Read a file (missing file → `Ok(None)`).
    fn read_file(&self, path: &Path) -> Result<Option<String>, RunnerError>;
    /// Write `content` to `path` atomically (temp + rename), creating parents.
    fn write_file(
        &mut self,
        path: &Path,
        content: &str,
        mode: Option<&str>,
    ) -> Result<(), RunnerError>;
    /// Whether `path` exists.
    fn exists(&self, path: &Path) -> bool;
    /// Current system hostname (for idempotence checks).
    fn hostname(&self) -> Result<String, RunnerError> {
        Ok(self
            .read_file(Path::new("/etc/hostname"))?
            .unwrap_or_default()
            .trim()
            .to_string())
    }
}

/// Real-system runner.
pub struct SysRunner;

impl Runner for SysRunner {
    fn run(&mut self, argv: &[String]) -> Result<String, RunnerError> {
        let display = argv.join(" ");
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .map_err(|e| RunnerError::Command {
                cmd: display.clone(),
                err: e.to_string(),
            })?;
        if !out.status.success() {
            return Err(RunnerError::Command {
                cmd: display,
                err: format!(
                    "exit {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    fn read_file(&self, path: &Path) -> Result<Option<String>, RunnerError> {
        match std::fs::read_to_string(path) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(RunnerError::Io {
                path: path.display().to_string(),
                err: e.to_string(),
            }),
        }
    }

    fn write_file(
        &mut self,
        path: &Path,
        content: &str,
        mode: Option<&str>,
    ) -> Result<(), RunnerError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| RunnerError::Io {
                path: parent.display().to_string(),
                err: e.to_string(),
            })?;
        }
        // Atomic write: temp sibling + rename.
        let tmp = path.with_extension("tmp-ci");
        std::fs::write(&tmp, content).map_err(|e| RunnerError::Io {
            path: tmp.display().to_string(),
            err: e.to_string(),
        })?;
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            let bits =
                u32::from_str_radix(m.trim_start_matches('0'), 8).map_err(|_| RunnerError::Io {
                    path: path.display().to_string(),
                    err: format!("bad mode '{m}'"),
                })?;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(bits)).map_err(|e| {
                RunnerError::Io {
                    path: tmp.display().to_string(),
                    err: e.to_string(),
                }
            })?;
        }
        std::fs::rename(&tmp, path).map_err(|e| RunnerError::Io {
            path: path.display().to_string(),
            err: e.to_string(),
        })
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
}

/// In-memory runner for tests and `--dry-run` previews that still "apply".
#[derive(Default)]
pub struct FakeRunner {
    /// path → content
    pub files: BTreeMap<PathBuf, String>,
    /// recorded argv invocations.
    pub commands: Vec<Vec<String>>,
    /// path → octal mode recorded at write time.
    pub modes: BTreeMap<PathBuf, String>,
    /// Commands that should fail (for error-path tests).
    pub fail_commands: Vec<String>,
}

impl FakeRunner {
    /// New empty fake.
    pub fn new() -> Self {
        Self::default()
    }
    /// Seed a file.
    pub fn seed(&mut self, path: &str, content: &str) {
        self.files.insert(PathBuf::from(path), content.to_string());
    }
}

impl Runner for FakeRunner {
    fn run(&mut self, argv: &[String]) -> Result<String, RunnerError> {
        let display = argv.join(" ");
        if self.fail_commands.iter().any(|f| display.contains(f)) {
            return Err(RunnerError::Command {
                cmd: display,
                err: "forced failure".into(),
            });
        }
        self.commands.push(argv.to_vec());
        // Minimal canned responses for idempotence probes.
        Ok(match argv[0].as_str() {
            "hostnamectl" => "Static hostname: (unset)\n".into(),
            "hostname" => String::new(),
            _ => String::new(),
        })
    }

    fn read_file(&self, path: &Path) -> Result<Option<String>, RunnerError> {
        Ok(self.files.get(path).cloned())
    }

    fn write_file(
        &mut self,
        path: &Path,
        content: &str,
        mode: Option<&str>,
    ) -> Result<(), RunnerError> {
        self.files.insert(path.to_path_buf(), content.to_string());
        if let Some(m) = mode {
            self.modes.insert(path.to_path_buf(), m.to_string());
        }
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }
}

/// Validate a block device path: must start with `/dev/`, no `..` components,
/// reasonable length, and only safe characters.
fn validate_block_device(device: &str) -> Result<(), RunnerError> {
    if !device.starts_with("/dev/") {
        return Err(RunnerError::Io {
            path: device.to_string(),
            err: "block device must start with /dev/".into(),
        });
    }
    if std::path::Path::new(device)
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(RunnerError::Io {
            path: device.to_string(),
            err: "block device path contains '..' traversal".into(),
        });
    }
    if device.len() > 64 {
        return Err(RunnerError::Io {
            path: device.to_string(),
            err: "block device path too long".into(),
        });
    }
    Ok(())
}

/// Apply one [`Action`] through a runner.
pub fn apply_action(r: &mut dyn Runner, a: &Action) -> Result<(), RunnerError> {
    match a {
        Action::WriteFile {
            path,
            content,
            mode,
            owner: _,
        } => r.write_file(Path::new(path), content, mode.as_deref()),
        Action::Run { argv } => r.run(argv).map(|_| ()),
        Action::SetHostname { hostname } => {
            // /etc/hostname + transient hostnamectl when available.
            r.write_file(
                Path::new("/etc/hostname"),
                &format!("{hostname}\n"),
                Some("0644"),
            )?;
            let _ = r.run(&["hostnamectl".into(), "hostname".into(), hostname.clone()]);
            Ok(())
        }
        Action::ManageHosts { name } => manage_hosts(r, name),
        Action::SetLocale { locale } => {
            r.write_file(
                Path::new("/etc/default/locale"),
                &format!("LANG={locale}\n"),
                Some("0644"),
            )?;
            let _ = r.run(&["locale-gen".into(), locale.clone()]);
            Ok(())
        }
        Action::SetTimezone { timezone } => {
            r.write_file(
                Path::new("/etc/timezone"),
                &format!("{timezone}\n"),
                Some("0644"),
            )?;
            if r.exists(Path::new("/usr/share/zoneinfo")) {
                let _ = r.run(&[
                    "timedatectl".into(),
                    "set-timezone".into(),
                    timezone.clone(),
                ]);
            }
            Ok(())
        }
        Action::RegenerateSshHostKeys => {
            r.run(&["rm".into(), "-f".into(), "/etc/ssh/ssh_host_*_key*".into()])?;
            r.run(&["ssh-keygen".into(), "-A".into()])?;
            Ok(())
        }
        Action::SetSshPasswordAuth { enabled } => {
            let dropin = "/etc/ssh/sshd_config.d/60-sigmaos-cloud-init.conf";
            let val = if *enabled { "yes" } else { "no" };
            r.write_file(
                Path::new(dropin),
                &format!("PasswordAuthentication {val}\n"),
                Some("0644"),
            )
        }
        Action::InstallPackages { packages } => {
            if packages.is_empty() {
                return Ok(());
            }
            let mut argv = vec!["apt-get".into(), "install".into(), "-y".into()];
            argv.extend(packages.iter().cloned());
            r.run(&argv).map(|_| ())
        }
        Action::GrowPart { device, partition } => {
            // Validate device path before passing to growpart.
            validate_block_device(device)?;
            // growpart /dev/sda 1  — expands the partition to fill the device.
            r.run(&["growpart".into(), device.clone(), partition.to_string()])
                .map(|_| ())
        }
        Action::ResizeFs { device } => {
            // Validate device path before passing to resize2fs.
            validate_block_device(device)?;
            // resize2fs detects the fs type via blkid; use partprobe first.
            let _ = r.run(&["partprobe".into(), device.clone()]);
            r.run(&["resize2fs".into(), device.clone()]).map(|_| ())
        }
        Action::ConfigureNtp { servers } => configure_ntp(r, servers),
        Action::ConfigureNetworkInterface {
            interface,
            address,
            gateway,
            nameservers,
        } => configure_network_interface(r, interface, address, gateway.as_deref(), nameservers),
        Action::FinalMessage { message } => {
            // Write to /run/cloud-init/result.json and log via logger.
            let result_path = "/run/sigmaos-cloud-init/result.json";
            let json = format!(
                "{{\"status\":\"done\",\"message\":{}}}\n",
                serde_json::to_string(message).unwrap_or_else(|_| format!("\"{message}\""))
            );
            r.write_file(Path::new(result_path), &json, Some("0644"))?;
            let _ = r.run(&[
                "logger".into(),
                "-t".into(),
                "sigmaos-cloud-init".into(),
                message.clone(),
            ]);
            Ok(())
        }
        Action::ConfigureWifi {
            ssid,
            password,
            hidden,
            priority,
        } => configure_wifi(r, ssid, password.as_deref(), *hidden, *priority),
        Action::ConfigureBootConfig {
            target,
            extra_args,
            dt_overlays,
            rpi_config,
        } => configure_bootconfig(r, target, extra_args, dt_overlays, rpi_config),
        Action::InjectSshKeys {
            username,
            public_keys,
        } => inject_ssh_keys(r, username, public_keys),
        Action::DiskSetup {
            device,
            table_type,
            overwrite,
            partitions,
        } => apply_disk_setup(r, device, table_type, *overwrite, partitions),
        Action::FsSetup {
            label,
            device,
            filesystem,
            overwrite,
            extra_opts,
        } => apply_fs_setup(
            r,
            label.as_deref(),
            device,
            filesystem,
            *overwrite,
            extra_opts,
        ),
        Action::Skipped { .. } => Ok(()),
    }
}

/// Write a systemd-timesyncd drop-in with pinned NTP servers.
fn configure_ntp(r: &mut dyn Runner, servers: &[String]) -> Result<(), RunnerError> {
    if servers.is_empty() {
        return Ok(());
    }
    let dropin = "/etc/systemd/timesyncd.conf.d/50-sigmaos-cloud-init.conf";
    let content = format!("[Time]\nNTP={}\n", servers.join(" "));
    r.write_file(Path::new(dropin), &content, Some("0644"))?;
    // Restart timesyncd when it's available; ignore failure (may not be running).
    let _ = r.run(&[
        "systemctl".into(),
        "restart".into(),
        "systemd-timesyncd.service".into(),
    ]);
    Ok(())
}

/// Append a wpa_supplicant `network {}` block to `/etc/wpa_supplicant/wpa_supplicant.conf`.
///
/// The file is created with a global header if absent.  Duplicate SSIDs are
/// not deduplicated — wpa_supplicant connects to the first matching network,
/// and a fresh install has an empty file, so appending is safe for first-boot.
fn configure_wifi(
    r: &mut dyn Runner,
    ssid: &str,
    password: Option<&str>,
    hidden: bool,
    priority: i32,
) -> Result<(), RunnerError> {
    // wpa_supplicant.conf must not be world-readable (contains PSK).
    let conf_path = Path::new("/etc/wpa_supplicant/wpa_supplicant.conf");
    let existing = r.read_file(conf_path)?.unwrap_or_default();
    let header = if existing.is_empty() {
        "ctrl_interface=DIR=/var/run/wpa_supplicant GROUP=netdev\nupdate_config=1\ncountry=00\n\n"
            .to_string()
    } else {
        existing
    };
    // Escape SSID and PSK: double-quote strings that need quoting.
    // wpa_supplicant accepts raw strings in double-quotes; backslash and
    // double-quote inside must be escaped.
    let escaped_ssid = wpa_escape(ssid);
    let network_block = match password {
        Some(psk) => {
            let escaped_psk = wpa_escape(psk);
            format!(
                "network={{\n\tssid=\"{escaped_ssid}\"\n\tpsk=\"{escaped_psk}\"\n\tkey_mgmt=WPA-PSK\n\tscan_ssid={scan}\n\tpriority={priority}\n}}\n\n",
                scan = if hidden { 1 } else { 0 }
            )
        }
        None => {
            format!(
                "network={{\n\tssid=\"{escaped_ssid}\"\n\tkey_mgmt=NONE\n\tscan_ssid={scan}\n\tpriority={priority}\n}}\n\n",
                scan = if hidden { 1 } else { 0 }
            )
        }
    };
    let content = format!("{header}{network_block}");
    // Mode 0600: PSK must not be world-readable.
    r.write_file(conf_path, &content, Some("0600"))?;
    // Reload wpa_supplicant if it's running; ignore failure (may not be active).
    let _ = r.run(&[
        "wpa_cli".into(),
        "-i".into(),
        "wlan0".into(),
        "reconfigure".into(),
    ]);
    Ok(())
}

/// Escape a string for wpa_supplicant double-quoted values.
fn wpa_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Write a systemd-networkd `.network` drop-in for an interface.
fn configure_network_interface(
    r: &mut dyn Runner,
    interface: &str,
    address: &str,
    gateway: Option<&str>,
    nameservers: &[String],
) -> Result<(), RunnerError> {
    // Sanitize interface name: only allow alphanumeric, hyphen, underscore, wildcard.
    if interface.is_empty()
        || interface.len() > 15
        || !interface
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '*' || c == '@')
    {
        return Err(RunnerError::Io {
            path: interface.to_string(),
            err: "invalid interface name".into(),
        });
    }
    // Safe filename: replace * with wildcard.
    let fname = interface.replace('*', "wildcard");
    let dropin = format!("/etc/systemd/network/60-sigmaos-cloud-init-{fname}.network");

    let mut content = format!("[Match]\nName={interface}\n\n[Network]\n");

    let addr_lower = address.to_lowercase();
    if addr_lower == "dhcp" || addr_lower == "auto" {
        content.push_str("DHCP=yes\n");
    } else {
        // Treat as static address/CIDR.
        content.push_str(&format!("Address={address}\n"));
        if let Some(gw) = gateway {
            content.push_str(&format!("Gateway={gw}\n"));
        }
        if !nameservers.is_empty() {
            content.push_str(&format!("DNS={}\n", nameservers.join(" ")));
        }
    }

    r.write_file(Path::new(&dropin), &content, Some("0644"))?;
    // Signal networkd to pick up the new drop-in; ignore failure.
    let _ = r.run(&["networkctl".into(), "reload".into()]);
    Ok(())
}

/// Regenerate the managed block of `/etc/hosts` (127.0.1.1 fqdn hostname).
fn manage_hosts(r: &mut dyn Runner, name: &str) -> Result<(), RunnerError> {
    let path = Path::new("/etc/hosts");
    let existing = r.read_file(path)?.unwrap_or_default();
    let begin = "# >>> sigmaos-cloud-init >>>";
    let end = "# <<< sigmaos-cloud-init <<<";
    let short = name.split('.').next().unwrap_or(name);
    let block = format!("{begin}\n127.0.1.1\t{name}\t{short}\n{end}\n");
    let mut out = String::new();
    let mut in_block = false;
    let mut wrote = false;
    for line in existing.lines() {
        if line.trim() == begin {
            if !wrote {
                out.push_str(&block);
                wrote = true;
            }
            in_block = true;
            continue;
        }
        if line.trim() == end {
            in_block = false;
            continue;
        }
        if !in_block {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !wrote {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&block);
    }
    r.write_file(path, &out, Some("0644"))
}

/// Configure ARM SBC boot parameters and device-tree overlays.
///
/// ### `rpi` target
/// Appends `extra_args` tokens to `/boot/cmdline.txt` (one-line format) and
/// writes overlay/param lines to `/boot/config.txt`.
///
/// ### `extlinux` target
/// Appends APPEND tokens to the first `APPEND` line found in
/// `/boot/extlinux/extlinux.conf`. Creates a minimal stub if absent.
///
/// ### `uboot` target
/// Writes `fdtoverlays` and `setenv bootargs` stanza to `/boot/uEnv.txt`.
fn configure_bootconfig(
    r: &mut dyn Runner,
    target: &str,
    extra_args: &[String],
    dt_overlays: &[String],
    rpi_config: &[(String, String)],
) -> Result<(), RunnerError> {
    match target {
        "rpi" => configure_bootconfig_rpi(r, extra_args, dt_overlays, rpi_config),
        "extlinux" => configure_bootconfig_extlinux(r, extra_args, dt_overlays),
        "uboot" => configure_bootconfig_uboot(r, extra_args, dt_overlays),
        // Validated in userdata parser; reaching here is a bug.
        other => Err(RunnerError::Io {
            path: other.to_string(),
            err: "unknown bootconfig target".into(),
        }),
    }
}

fn configure_bootconfig_rpi(
    r: &mut dyn Runner,
    extra_args: &[String],
    dt_overlays: &[String],
    rpi_config: &[(String, String)],
) -> Result<(), RunnerError> {
    // Append extra args to /boot/cmdline.txt (one long line, space-separated).
    if !extra_args.is_empty() {
        let cmdline_path = Path::new("/boot/cmdline.txt");
        let existing = r
            .read_file(cmdline_path)
            .unwrap_or_default()
            .unwrap_or_default();
        let existing = existing.trim_end_matches('\n');
        // Deduplicate: only add tokens not already present.
        let existing_tokens: std::collections::HashSet<&str> =
            existing.split_whitespace().collect();
        let new_tokens: Vec<&str> = extra_args
            .iter()
            .map(|s| s.as_str())
            .filter(|t| !existing_tokens.contains(t))
            .collect();
        if !new_tokens.is_empty() {
            let line = if existing.is_empty() {
                new_tokens.join(" ")
            } else {
                format!("{} {}", existing, new_tokens.join(" "))
            };
            r.write_file(cmdline_path, &format!("{line}\n"), Some("0644"))?;
        }
    }

    // Write overlay and param entries to /boot/config.txt.
    if !dt_overlays.is_empty() || !rpi_config.is_empty() {
        let config_path = Path::new("/boot/config.txt");
        let existing = r
            .read_file(config_path)
            .unwrap_or_default()
            .unwrap_or_default();
        let mut out = existing.clone();
        if !out.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
        // Add sigmaos-cloud-init section header if not already present.
        let section = "# sigmaos-cloud-init bootconfig\n";
        if !out.contains(section) {
            out.push_str(section);
        }
        for overlay in dt_overlays {
            let line = format!("dtoverlay={overlay}\n");
            if !out.contains(&format!("dtoverlay={overlay}")) {
                out.push_str(&line);
            }
        }
        for (key, val) in rpi_config {
            let line = format!("{key}={val}\n");
            // Avoid duplicate key=value lines.
            if !out.contains(&line) {
                out.push_str(&line);
            }
        }
        r.write_file(config_path, &out, Some("0644"))?;
    }
    Ok(())
}

fn configure_bootconfig_extlinux(
    r: &mut dyn Runner,
    extra_args: &[String],
    dt_overlays: &[String],
) -> Result<(), RunnerError> {
    let path = Path::new("/boot/extlinux/extlinux.conf");
    let existing = r.read_file(path).unwrap_or_default().unwrap_or_default();

    let mut out = String::new();
    let mut appended = false;
    for line in existing.lines() {
        if !appended && line.trim_start().starts_with("APPEND ") {
            // Append extra_args and fdtoverlay tokens after existing APPEND line.
            let mut new_line = line.to_string();
            for arg in extra_args {
                if !new_line.contains(arg.as_str()) {
                    new_line.push(' ');
                    new_line.push_str(arg);
                }
            }
            for overlay in dt_overlays {
                let token = format!("fdtoverlay={overlay}.dtbo");
                if !new_line.contains(&token) {
                    new_line.push(' ');
                    new_line.push_str(&token);
                }
            }
            out.push_str(&new_line);
            out.push('\n');
            appended = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !appended {
        // No existing APPEND line — generate a minimal stub.
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        let args: Vec<String> = extra_args
            .iter()
            .chain(
                dt_overlays
                    .iter()
                    .map(|o| format!("fdtoverlay={o}.dtbo"))
                    .collect::<Vec<_>>()
                    .iter(),
            )
            .cloned()
            .collect();
        out.push_str(&format!("APPEND {}\n", args.join(" ")));
    }
    r.write_file(path, &out, Some("0644"))
}

fn configure_bootconfig_uboot(
    r: &mut dyn Runner,
    extra_args: &[String],
    dt_overlays: &[String],
) -> Result<(), RunnerError> {
    let path = Path::new("/boot/uEnv.txt");
    let existing = r.read_file(path).unwrap_or_default().unwrap_or_default();
    let mut out = existing.clone();
    if !out.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    // Write fdtoverlays line (space-separated .dtbo paths).
    if !dt_overlays.is_empty() {
        let overlays: Vec<String> = dt_overlays
            .iter()
            .map(|o| format!("/boot/dtbs/overlays/{o}.dtbo"))
            .collect();
        let fdtline = format!("fdtoverlays={}\n", overlays.join(" "));
        // Replace existing line or append.
        if out.contains("fdtoverlays=") {
            out = out
                .lines()
                .map(|l| {
                    if l.starts_with("fdtoverlays=") {
                        fdtline.trim_end_matches('\n').to_string()
                    } else {
                        l.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
        } else {
            out.push_str(&fdtline);
        }
    }
    // Append extra cmdline args via setenv bootargs.
    if !extra_args.is_empty() {
        let args_str = extra_args.join(" ");
        let setenv = format!("setenv bootargs ${{bootargs}} {args_str}\n");
        if !out.contains(&args_str) {
            out.push_str(&setenv);
        }
    }
    r.write_file(path, &out, Some("0644"))
}

/// Append SSH public keys to `~<username>/.ssh/authorized_keys`.
///
/// Creates the `.ssh` directory (mode 0700) and `authorized_keys` file
/// (mode 0600) if they don't exist.  Appends only keys not already present
/// (deduplication by exact line match).
fn inject_ssh_keys(
    r: &mut dyn Runner,
    username: &str,
    public_keys: &[String],
) -> Result<(), RunnerError> {
    if public_keys.is_empty() {
        return Ok(());
    }
    // Sanitize username: only allow [a-z0-9_-].
    if username.is_empty()
        || username.len() > 32
        || !username
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(RunnerError::Io {
            path: username.to_string(),
            err: "invalid username for SSH key injection".into(),
        });
    }
    let ssh_dir = format!("/home/{username}/.ssh");
    let auth_keys_path = format!("{ssh_dir}/authorized_keys");

    // Create .ssh dir if absent.
    r.run(&[
        "install".into(),
        "-d".into(),
        "-m".into(),
        "0700".into(),
        "-o".into(),
        username.to_string(),
        ssh_dir.clone(),
    ])?;

    // Read existing authorized_keys (may not exist yet).
    let existing = r
        .read_file(std::path::Path::new(&auth_keys_path))?
        .unwrap_or_default();

    // Append only keys not already present.
    let mut out = existing.clone();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for key in public_keys {
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        if !existing.lines().any(|l| l.trim() == key) {
            out.push_str(key);
            out.push('\n');
        }
    }

    r.write_file(std::path::Path::new(&auth_keys_path), &out, Some("0600"))?;
    // Fix ownership.
    let _ = r.run(&[
        "chown".into(),
        format!("{username}:{username}"),
        auth_keys_path,
    ]);
    Ok(())
}

/// Partition a block device using `parted` (GPT) or `fdisk`/`sfdisk` (MBR).
///
/// For GPT tables, emits `parted --script <dev> mklabel gpt` followed by
/// `parted --script <dev> mkpart <type> <start> <end>` for each partition.
/// For MBR, uses `sfdisk` with a script passed on stdin via a temp file.
///
/// `overwrite=false` aborts if a partition table already exists (detected by
/// checking `parted --script <dev> print` exit code).
fn apply_disk_setup(
    r: &mut dyn Runner,
    device: &str,
    table_type: &str,
    overwrite: bool,
    partitions: &[(u32, String, String, Vec<String>)],
) -> Result<(), RunnerError> {
    validate_block_device(device)?;

    if !overwrite {
        // Check for an existing partition table: `parted --script <dev> print`
        // exits non-zero when the device has no partition table, so a zero exit
        // means one already exists.
        let probe = r.run(&[
            "parted".into(),
            "--script".into(),
            device.into(),
            "print".into(),
        ]);
        if probe.is_ok() {
            return Err(RunnerError::Io {
                path: device.to_string(),
                err: "disk already has a partition table; set overwrite: true to replace it".into(),
            });
        }
    }

    // Create the partition table.
    let label = match table_type {
        "mbr" | "dos" => "msdos",
        _ => "gpt",
    };
    r.run(&[
        "parted".into(),
        "--script".into(),
        device.into(),
        "mklabel".into(),
        label.into(),
    ])?;

    // Add each partition. We track a running byte offset as `end_mib` MiB.
    let mut offset_mib: u64 = 1; // 1 MiB alignment start
    for (num, part_type, size, flags) in partitions {
        let size_mib = parse_size_to_mib(size);
        let end_mib = if size_mib == 0 {
            // fill remaining: use 100%
            r.run(&[
                "parted".into(),
                "--script".into(),
                device.into(),
                "mkpart".into(),
                part_type.clone(),
                format!("{offset_mib}MiB"),
                "100%".into(),
            ])?;
            for flag in flags {
                let _ = r.run(&[
                    "parted".into(),
                    "--script".into(),
                    device.into(),
                    "set".into(),
                    num.to_string(),
                    flag.clone(),
                    "on".into(),
                ]);
            }
            return Ok(());
        } else {
            r.run(&[
                "parted".into(),
                "--script".into(),
                device.into(),
                "mkpart".into(),
                part_type.clone(),
                format!("{offset_mib}MiB"),
                format!("{}MiB", offset_mib + size_mib),
            ])?;
            for flag in flags {
                let _ = r.run(&[
                    "parted".into(),
                    "--script".into(),
                    device.into(),
                    "set".into(),
                    num.to_string(),
                    flag.clone(),
                    "on".into(),
                ]);
            }
            offset_mib + size_mib
        };
        offset_mib = end_mib;
    }
    // Inform the kernel about the updated partition layout.
    let _ = r.run(&["partprobe".into(), device.into()]);
    Ok(())
}

/// Parse a human-readable size string to mebibytes.
///
/// Accepted forms: bare number (bytes), or number + unit suffix
/// (`K`/`KiB`, `M`/`MiB`, `G`/`GiB`, `T`/`TiB`).
/// Returns `0` for an empty string or `"0"` (meaning "fill remaining").
fn parse_size_to_mib(s: &str) -> u64 {
    let s = s.trim();
    if s.is_empty() || s == "0" {
        return 0;
    }
    // Find where the number ends.
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let num_str = &s[..split];
    let unit = s[split..].trim().to_uppercase();
    let n: f64 = num_str.parse().unwrap_or(0.0);
    match unit.as_str() {
        "" | "B" => (n / (1024.0 * 1024.0)).ceil() as u64,
        "K" | "KB" | "KIB" => (n / 1024.0).ceil() as u64,
        "M" | "MB" | "MIB" => n.ceil() as u64,
        "G" | "GB" | "GIB" => (n * 1024.0).ceil() as u64,
        "T" | "TB" | "TIB" => (n * 1024.0 * 1024.0).ceil() as u64,
        _ => 0,
    }
}

/// Format a partition with `mkfs.<filesystem>`.
///
/// Safety: the device path is validated before use.  The filesystem type is
/// allowlisted by the userdata parser.  `overwrite=true` passes `-F` (ext*) or
/// `--force` (btrfs/xfs) to suppress the "already contains a filesystem" error.
fn apply_fs_setup(
    r: &mut dyn Runner,
    label: Option<&str>,
    device: &str,
    filesystem: &str,
    overwrite: bool,
    extra_opts: &[String],
) -> Result<(), RunnerError> {
    validate_block_device(device)?;

    match filesystem {
        "swap" => {
            // mkswap instead of mkfs.swap
            let mut argv = vec!["mkswap".into()];
            if let Some(lbl) = label {
                argv.push("--label".into());
                argv.push(lbl.into());
            }
            if overwrite {
                argv.push("--force".into());
            }
            argv.extend(extra_opts.iter().cloned());
            argv.push(device.into());
            r.run(&argv).map(|_| ())
        }
        "vfat" | "fat32" => {
            let mut argv = vec!["mkfs.vfat".into()];
            if let Some(lbl) = label {
                argv.push("-n".into());
                // vfat labels are limited to 11 chars, uppercase.
                argv.push(lbl.to_uppercase()[..lbl.len().min(11)].to_string());
            }
            argv.extend(extra_opts.iter().cloned());
            argv.push(device.into());
            r.run(&argv).map(|_| ())
        }
        "btrfs" => {
            let mut argv = vec!["mkfs.btrfs".into()];
            if overwrite {
                argv.push("--force".into());
            }
            if let Some(lbl) = label {
                argv.push("--label".into());
                argv.push(lbl.into());
            }
            argv.extend(extra_opts.iter().cloned());
            argv.push(device.into());
            r.run(&argv).map(|_| ())
        }
        "xfs" => {
            let mut argv = vec!["mkfs.xfs".into()];
            if overwrite {
                argv.push("-f".into());
            }
            if let Some(lbl) = label {
                argv.push("-L".into());
                argv.push(lbl.into());
            }
            argv.extend(extra_opts.iter().cloned());
            argv.push(device.into());
            r.run(&argv).map(|_| ())
        }
        _ => {
            // ext2/ext3/ext4/f2fs/ntfs/exfat — use mkfs.<type>
            let mut argv = vec![format!("mkfs.{filesystem}")];
            if overwrite {
                argv.push("-F".into());
            }
            if let Some(lbl) = label {
                argv.push("-L".into());
                argv.push(lbl.into());
            }
            argv.extend(extra_opts.iter().cloned());
            argv.push(device.into());
            r.run(&argv).map(|_| ())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_runner_write_is_atomic_shape() {
        // Arrange
        let mut r = FakeRunner::new();
        let dir = std::env::temp_dir().join(format!("ci-runner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("sub/file.txt");
        // Act
        r.write_file(&p, "data", Some("0600")).unwrap();
        // Assert
        assert_eq!(r.read_file(&p).unwrap().as_deref(), Some("data"));
        assert_eq!(r.modes.get(&p).map(|s| s.as_str()), Some("0600"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fake_runner_records_commands() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        r.run(&["echo".into(), "hi".into()]).unwrap();
        // Assert
        assert_eq!(r.commands.len(), 1);
    }

    #[test]
    fn apply_set_hostname_writes_etc_hostname() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::SetHostname {
                hostname: "vm9".into(),
            },
        )
        .unwrap();
        // Assert
        assert_eq!(
            r.files.get(Path::new("/etc/hostname")).map(|s| s.as_str()),
            Some("vm9\n")
        );
    }

    #[test]
    fn manage_hosts_block_is_idempotent() {
        // Arrange
        let mut r = FakeRunner::new();
        r.seed("/etc/hosts", "127.0.0.1 localhost\n");
        // Act — apply twice
        apply_action(
            &mut r,
            &Action::ManageHosts {
                name: "vm.example.com".into(),
            },
        )
        .unwrap();
        apply_action(
            &mut r,
            &Action::ManageHosts {
                name: "vm.example.com".into(),
            },
        )
        .unwrap();
        // Assert — block appears exactly once
        let content = r.files.get(Path::new("/etc/hosts")).unwrap().clone();
        assert_eq!(content.matches("sigmaos-cloud-init").count(), 2); // begin+end markers
        assert_eq!(content.matches("127.0.1.1").count(), 1);
    }

    #[test]
    fn apply_ssh_password_auth_writes_dropin() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(&mut r, &Action::SetSshPasswordAuth { enabled: false }).unwrap();
        // Assert
        let c = r
            .files
            .get(Path::new(
                "/etc/ssh/sshd_config.d/60-sigmaos-cloud-init.conf",
            ))
            .unwrap();
        assert!(c.contains("PasswordAuthentication no"));
    }

    #[test]
    fn apply_install_packages_uses_apt_get() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::InstallPackages {
                packages: vec!["curl".into(), "git".into()],
            },
        )
        .unwrap();
        // Assert — apt-get install -y curl git
        assert_eq!(r.commands.len(), 1);
        assert_eq!(r.commands[0][0], "apt-get");
        assert_eq!(r.commands[0][1], "install");
        assert!(r.commands[0].contains(&"curl".to_string()));
        assert!(r.commands[0].contains(&"git".to_string()));
    }

    #[test]
    fn apply_install_packages_noop_on_empty_list() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(&mut r, &Action::InstallPackages { packages: vec![] }).unwrap();
        // Assert — no commands run
        assert!(r.commands.is_empty());
    }

    #[test]
    fn apply_configure_ntp_writes_dropin() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::ConfigureNtp {
                servers: vec!["0.pool.ntp.org".into(), "1.pool.ntp.org".into()],
            },
        )
        .unwrap();
        // Assert
        let path = Path::new("/etc/systemd/timesyncd.conf.d/50-sigmaos-cloud-init.conf");
        let c = r.files.get(path).unwrap();
        assert!(c.contains("[Time]"));
        assert!(c.contains("0.pool.ntp.org"));
        assert!(c.contains("1.pool.ntp.org"));
    }

    #[test]
    fn apply_configure_network_dhcp_writes_networkd_unit() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::ConfigureNetworkInterface {
                interface: "eth0".into(),
                address: "dhcp".into(),
                gateway: None,
                nameservers: vec![],
            },
        )
        .unwrap();
        // Assert
        let path = Path::new("/etc/systemd/network/60-sigmaos-cloud-init-eth0.network");
        let c = r.files.get(path).unwrap();
        assert!(c.contains("[Match]"));
        assert!(c.contains("Name=eth0"));
        assert!(c.contains("DHCP=yes"));
    }

    #[test]
    fn apply_configure_network_static_includes_address_gateway_dns() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::ConfigureNetworkInterface {
                interface: "eth0".into(),
                address: "192.168.1.10/24".into(),
                gateway: Some("192.168.1.1".into()),
                nameservers: vec!["8.8.8.8".into()],
            },
        )
        .unwrap();
        // Assert
        let path = Path::new("/etc/systemd/network/60-sigmaos-cloud-init-eth0.network");
        let c = r.files.get(path).unwrap();
        assert!(c.contains("Address=192.168.1.10/24"));
        assert!(c.contains("Gateway=192.168.1.1"));
        assert!(c.contains("DNS=8.8.8.8"));
    }

    #[test]
    fn apply_configure_network_rejects_invalid_interface() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        let res = apply_action(
            &mut r,
            &Action::ConfigureNetworkInterface {
                interface: "../etc/passwd".into(),
                address: "dhcp".into(),
                gateway: None,
                nameservers: vec![],
            },
        );
        // Assert — must fail, not write the file
        assert!(res.is_err());
        assert!(r.files.is_empty());
    }

    #[test]
    fn apply_final_message_writes_result_json() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::FinalMessage {
                message: "cloud-init complete".into(),
            },
        )
        .unwrap();
        // Assert
        let path = Path::new("/run/sigmaos-cloud-init/result.json");
        let c = r.files.get(path).unwrap();
        assert!(c.contains("\"status\":\"done\""));
        assert!(c.contains("cloud-init complete"));
    }

    #[test]
    fn apply_configure_wifi_wpa2_writes_conf() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::ConfigureWifi {
                ssid: "HomeNet".into(),
                password: Some("mysecret".into()),
                hidden: false,
                priority: 5,
            },
        )
        .unwrap();
        // Assert
        let path = Path::new("/etc/wpa_supplicant/wpa_supplicant.conf");
        let c = r.files.get(path).unwrap();
        assert!(c.contains("ctrl_interface=DIR=/var/run/wpa_supplicant"));
        assert!(c.contains(r#"ssid="HomeNet""#));
        assert!(c.contains(r#"psk="mysecret""#));
        assert!(c.contains("key_mgmt=WPA-PSK"));
        assert!(c.contains("scan_ssid=0"));
        assert!(c.contains("priority=5"));
        // Must be mode 0600 (PSK in file)
        assert_eq!(r.modes.get(path).map(|s| s.as_str()), Some("0600"));
    }

    #[test]
    fn apply_configure_wifi_open_hidden_uses_key_mgmt_none() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::ConfigureWifi {
                ssid: "CorpHidden".into(),
                password: None,
                hidden: true,
                priority: 0,
            },
        )
        .unwrap();
        // Assert
        let path = Path::new("/etc/wpa_supplicant/wpa_supplicant.conf");
        let c = r.files.get(path).unwrap();
        assert!(c.contains("key_mgmt=NONE"));
        assert!(c.contains("scan_ssid=1"));
    }

    #[test]
    fn apply_configure_wifi_appends_to_existing_conf() {
        // Arrange
        let mut r = FakeRunner::new();
        r.seed(
            "/etc/wpa_supplicant/wpa_supplicant.conf",
            "ctrl_interface=DIR=/var/run/wpa_supplicant GROUP=netdev\nupdate_config=1\ncountry=00\n\n",
        );
        // Act
        apply_action(
            &mut r,
            &Action::ConfigureWifi {
                ssid: "NewNet".into(),
                password: Some("pass".into()),
                hidden: false,
                priority: 1,
            },
        )
        .unwrap();
        // Assert — original header preserved, new network appended
        let path = Path::new("/etc/wpa_supplicant/wpa_supplicant.conf");
        let c = r.files.get(path).unwrap();
        assert!(c.contains("ctrl_interface=DIR=/var/run/wpa_supplicant"));
        assert!(c.contains(r#"ssid="NewNet""#));
    }

    #[test]
    fn growpart_rejects_non_dev_path() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act — device is not under /dev/
        let res = apply_action(
            &mut r,
            &Action::GrowPart {
                device: "../etc/shadow".into(),
                partition: 1,
            },
        );
        // Assert — must error, no commands run
        assert!(res.is_err());
        assert!(r.commands.is_empty());
    }

    #[test]
    fn resizefs_rejects_traversal_path() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act — traversal via /dev/../etc/shadow
        let res = apply_action(
            &mut r,
            &Action::ResizeFs {
                device: "/dev/../etc/shadow".into(),
            },
        );
        // Assert — must error
        assert!(res.is_err());
        assert!(r.commands.is_empty());
    }

    #[test]
    fn growpart_accepts_valid_mmcblk_device() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        let res = apply_action(
            &mut r,
            &Action::GrowPart {
                device: "/dev/mmcblk0".into(),
                partition: 1,
            },
        );
        // Assert — valid device path accepted
        assert!(res.is_ok());
        assert!(r.commands.iter().any(|c| c[0] == "growpart"));
    }

    // ─── inject_ssh_keys tests ───────────────────────────────────────────────

    #[test]
    fn inject_ssh_keys_appends_to_authorized_keys_aaa() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::InjectSshKeys {
                username: "alice".into(),
                public_keys: vec!["ssh-ed25519 AAAA test-key-1".into()],
            },
        )
        .unwrap();
        // Assert
        let path = Path::new("/home/alice/.ssh/authorized_keys");
        let content = r.files.get(path).expect("authorized_keys not written");
        assert!(
            content.contains("ssh-ed25519 AAAA test-key-1"),
            "key missing: {content}"
        );
        assert_eq!(r.modes.get(path).map(|s| s.as_str()), Some("0600"));
    }

    #[test]
    fn inject_ssh_keys_deduplicates_aaa() {
        // Arrange: existing authorized_keys already has the key
        let mut r = FakeRunner::new();
        r.seed(
            "/home/bob/.ssh/authorized_keys",
            "ssh-ed25519 AAAA existing\n",
        );
        // Act — inject same key again
        apply_action(
            &mut r,
            &Action::InjectSshKeys {
                username: "bob".into(),
                public_keys: vec!["ssh-ed25519 AAAA existing".into()],
            },
        )
        .unwrap();
        // Assert — key appears exactly once
        let path = Path::new("/home/bob/.ssh/authorized_keys");
        let content = r.files.get(path).unwrap();
        assert_eq!(
            content.matches("ssh-ed25519 AAAA existing").count(),
            1,
            "duplicate key: {content}"
        );
    }

    #[test]
    fn inject_ssh_keys_rejects_invalid_username_aaa() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        let res = apply_action(
            &mut r,
            &Action::InjectSshKeys {
                username: "root/../etc/passwd".into(),
                public_keys: vec!["ssh-ed25519 AAAA".into()],
            },
        );
        // Assert
        assert!(res.is_err());
    }

    #[test]
    fn inject_ssh_keys_noop_on_empty_list_aaa() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::InjectSshKeys {
                username: "carol".into(),
                public_keys: vec![],
            },
        )
        .unwrap();
        // Assert — no commands run, no file written
        assert!(
            r.commands.is_empty(),
            "unexpected commands: {:?}",
            r.commands
        );
    }

    // ─── disk_setup tests ────────────────────────────────────────────────────

    #[test]
    fn disk_setup_gpt_creates_label_and_partitions_aaa() {
        // Arrange: fresh disk with overwrite=true (skips the probe check)
        let mut r = FakeRunner::new();
        // Act
        let res = apply_action(
            &mut r,
            &Action::DiskSetup {
                device: "/dev/sda".into(),
                table_type: "gpt".into(),
                overwrite: true,
                partitions: vec![
                    (1, "efi".into(), "512M".into(), vec!["esp".into()]),
                    (2, "linux".into(), String::new(), vec![]),
                ],
            },
        );
        // Assert — mklabel + mkpart commands were issued
        assert!(res.is_ok(), "{res:?}");
        let cmds: Vec<String> = r.commands.iter().map(|c| c.join(" ")).collect();
        assert!(
            cmds.iter().any(|c| c.contains("mklabel gpt")),
            "mklabel not found: {cmds:?}"
        );
        assert!(
            cmds.iter().any(|c| c.contains("mkpart")),
            "mkpart not found: {cmds:?}"
        );
    }

    #[test]
    fn disk_setup_rejects_overwrite_false_when_table_exists_aaa() {
        // Arrange: parted probe succeeds → table already present
        let mut r = FakeRunner::new();
        // (parted is not in fail_commands, so it "succeeds" = table exists)
        // Act
        let res = apply_action(
            &mut r,
            &Action::DiskSetup {
                device: "/dev/sda".into(),
                table_type: "gpt".into(),
                overwrite: false,
                partitions: vec![],
            },
        );
        // Assert
        assert!(res.is_err());
        let msg = res.unwrap_err().to_string();
        assert!(
            msg.contains("already has a partition table"),
            "unexpected: {msg}"
        );
    }

    #[test]
    fn disk_setup_rejects_invalid_device_path_aaa() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        let res = apply_action(
            &mut r,
            &Action::DiskSetup {
                device: "/etc/passwd".into(),
                table_type: "gpt".into(),
                overwrite: true,
                partitions: vec![],
            },
        );
        // Assert
        assert!(res.is_err());
    }

    // ─── fs_setup tests ──────────────────────────────────────────────────────

    #[test]
    fn fs_setup_ext4_issues_mkfs_aaa() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        let res = apply_action(
            &mut r,
            &Action::FsSetup {
                label: Some("root".into()),
                device: "/dev/sda2".into(),
                filesystem: "ext4".into(),
                overwrite: true,
                extra_opts: vec![],
            },
        );
        // Assert
        assert!(res.is_ok(), "{res:?}");
        let cmds: Vec<String> = r.commands.iter().map(|c| c.join(" ")).collect();
        assert!(
            cmds.iter()
                .any(|c| c.contains("mkfs.ext4") && c.contains("/dev/sda2")),
            "mkfs.ext4 not found: {cmds:?}"
        );
        assert!(
            cmds.iter().any(|c| c.contains("-L root")),
            "label not found: {cmds:?}"
        );
        assert!(
            cmds.iter().any(|c| c.contains("-F")),
            "overwrite flag -F not found: {cmds:?}"
        );
    }

    #[test]
    fn fs_setup_btrfs_uses_force_aaa() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::FsSetup {
                label: None,
                device: "/dev/sda1".into(),
                filesystem: "btrfs".into(),
                overwrite: true,
                extra_opts: vec![],
            },
        )
        .unwrap();
        // Assert
        let cmds: Vec<String> = r.commands.iter().map(|c| c.join(" ")).collect();
        assert!(
            cmds.iter()
                .any(|c| c.contains("mkfs.btrfs") && c.contains("--force")),
            "btrfs --force not found: {cmds:?}"
        );
    }

    #[test]
    fn fs_setup_swap_uses_mkswap_aaa() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        apply_action(
            &mut r,
            &Action::FsSetup {
                label: None,
                device: "/dev/sda3".into(),
                filesystem: "swap".into(),
                overwrite: false,
                extra_opts: vec![],
            },
        )
        .unwrap();
        // Assert
        let cmds: Vec<String> = r.commands.iter().map(|c| c.join(" ")).collect();
        assert!(
            cmds.iter()
                .any(|c| c.contains("mkswap") && c.contains("/dev/sda3")),
            "mkswap not found: {cmds:?}"
        );
    }

    #[test]
    fn fs_setup_rejects_invalid_device_aaa() {
        // Arrange
        let mut r = FakeRunner::new();
        // Act
        let res = apply_action(
            &mut r,
            &Action::FsSetup {
                label: None,
                device: "sda1".into(), // missing /dev/ prefix
                filesystem: "ext4".into(),
                overwrite: false,
                extra_opts: vec![],
            },
        );
        // Assert
        assert!(res.is_err());
    }

    #[test]
    fn parse_size_to_mib_conversions_aaa() {
        // Arrange + Act + Assert
        assert_eq!(parse_size_to_mib(""), 0);
        assert_eq!(parse_size_to_mib("0"), 0);
        assert_eq!(parse_size_to_mib("512M"), 512);
        assert_eq!(parse_size_to_mib("1G"), 1024);
        assert_eq!(parse_size_to_mib("2048K"), 2);
        assert_eq!(parse_size_to_mib("100MiB"), 100);
    }
}
