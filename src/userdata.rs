//! cloud-config user-data parsing.
//!
//! Parses the YAML subset used by `#cloud-config` documents into a typed
//! [`CloudConfig`]. Unknown keys are ignored (cloud-init semantics: forward
//! compatibility), malformed YAML is a hard error.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

/// Errors raised while parsing user-data.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum UserDataError {
    /// The document is not valid YAML.
    #[error("invalid cloud-config YAML: {0}")]
    Yaml(String),
    /// The `#cloud-config` header is missing.
    #[error("user-data does not start with a cloud-config header")]
    MissingHeader,
    /// The file could not be read.
    #[error("cannot read user-data: {0}")]
    Io(#[from] std::io::Error),
    /// A field has the wrong type.
    #[error("invalid cloud-config field: {0}")]
    Field(String),
}

/// A single user entry from the `users:` module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserConfig {
    /// Login name.
    pub name: String,
    /// Optional gecos / full name.
    pub gecos: Option<String>,
    /// Home directory override.
    pub homedir: Option<String>,
    /// Login shell.
    pub shell: Option<String>,
    /// Primary group.
    pub group: Option<String>,
    /// Supplementary groups.
    pub groups: Vec<String>,
    /// `sudo`/`wheel`-style group membership via `sudo: ALL=(ALL) NOPASSWD:ALL`.
    pub sudo: Option<String>,
    /// Literal authorized SSH keys (OpenSSH format lines).
    pub ssh_authorized_keys: Vec<String>,
    /// Whether the account password is locked (`!` prefix).
    pub lock_passwd: bool,
    /// Whether the user should be created disabled (`false` = create).
    pub active: bool,
    /// Optional system UID.
    pub uid: Option<u32>,
    /// Optional system GID.
    pub gid: Option<u32>,
}

/// A `write_files:` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteFile {
    /// Absolute target path.
    pub path: String,
    /// File content (literal or decoded from `encoding: b64`).
    pub content: String,
    /// POSIX mode bits, e.g. `"0644"`.
    pub permissions: Option<String>,
    /// `b64` decodes content as base64 before writing.
    pub encoding: Option<String>,
    /// Owner `user:group`.
    pub owner: Option<String>,
}

/// A `runcmd`/`bootcmd` entry normalised to an argv vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    /// Command argv (no shell).
    pub argv: Vec<String>,
}

/// A `network_interfaces:` entry — configure one interface at first boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterface {
    /// Interface name (e.g. `eth0`, `wlan0`).
    pub interface: String,
    /// Static IPv4 CIDR, `"dhcp"`, or `"auto"`.
    pub address: String,
    /// Optional default gateway.
    pub gateway: Option<String>,
    /// DNS resolvers.
    pub nameservers: Vec<String>,
}

/// `growpart:` configuration block — which device/partition to expand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrowPartConfig {
    /// Block device (e.g. `/dev/sda` or `/dev/mmcblk0`).
    pub device: String,
    /// Partition number (1-based).
    pub partition: u32,
}

/// `resizefs:` configuration — which device to resize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResizeFsConfig {
    /// Device node or mount-point.
    pub device: String,
}

/// A `wifi_networks:` entry — join a Wi-Fi network at first boot.
///
/// Generates a wpa_supplicant network block (WPA2-Personal) or an
/// iwd `.8021x` profile for open networks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    /// SSID (network name).
    pub ssid: String,
    /// Pre-shared key / passphrase (absent for open networks).
    pub password: Option<String>,
    /// Whether the SSID is hidden (scan_ssid=1 in wpa_supplicant).
    pub hidden: bool,
    /// Priority (higher = preferred). Default 0.
    pub priority: i32,
}

/// Partition table type for `disk_setup:`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PartTableType {
    /// GUID Partition Table (default; required for UEFI).
    #[default]
    Gpt,
    /// Legacy MBR / MS-DOS partition table.
    Mbr,
}

/// A single partition definition within a [`DiskSetupEntry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionDef {
    /// Partition number (1-based). Auto-assigned if 0.
    pub num: u32,
    /// Partition type: `linux`, `efi`, `swap`, `lvm`, or a MBR type hex string.
    pub part_type: String,
    /// Partition size: bytes (plain number), kibibytes (`K`), mebibytes (`M`),
    /// gibibytes (`G`), or `""` / `"0"` meaning "fill remaining space".
    pub size: String,
    /// Flag set on this partition (e.g. `boot`, `esp`, `lvm`).
    pub flags: Vec<String>,
}

/// A `disk_setup:` entry — partition a disk at first boot.
///
/// Cloud-init-compatible: maps the `disk_setup:` key to named disk devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSetupEntry {
    /// Target block device (e.g. `/dev/sda`, `/dev/mmcblk0`, `/dev/vda`).
    pub device: String,
    /// Partition table type to create.
    pub table_type: PartTableType,
    /// Whether to overwrite an existing partition table.
    pub overwrite: bool,
    /// Ordered list of partitions to create.
    pub partitions: Vec<PartitionDef>,
}

/// A `fs_setup:` entry — format a partition at first boot.
///
/// Cloud-init-compatible: each entry formats a device with a given filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsSetupEntry {
    /// Label for the filesystem (optional).
    pub label: Option<String>,
    /// Target block device or partition (e.g. `/dev/sda1`, `/dev/mmcblk0p1`).
    pub device: String,
    /// Filesystem type: `ext4`, `btrfs`, `xfs`, `vfat`, `swap`.
    pub filesystem: String,
    /// Whether to overwrite an existing filesystem (pass `-F` to mkfs).
    pub overwrite: bool,
    /// Extra arguments to pass to `mkfs.<type>`.
    pub extra_opts: Vec<String>,
}

/// A `bootconfig:` entry — ARM SBC boot parameters and device-tree overlays.
///
/// Supports three target formats:
/// - `rpi`: appends `extra_args` to `/boot/cmdline.txt`; writes overlay and
///   param lines to `/boot/config.txt` (Raspberry Pi firmware format).
/// - `extlinux`: appends APPEND tokens to `/boot/extlinux/extlinux.conf`.
/// - `uboot`: writes `fdtoverlays` + `setenv bootargs` stanza to
///   `/boot/uEnv.txt` (U-Boot environment override format).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootconfigEntry {
    /// Boot-loader target: `rpi`, `extlinux`, or `uboot`.
    pub target: String,
    /// Extra kernel command-line tokens to append.
    pub extra_args: Vec<String>,
    /// Device-tree overlay names (without `.dtbo` suffix).
    pub dt_overlays: Vec<String>,
    /// Extra `key=value` params for Raspberry Pi `/boot/config.txt`.
    pub rpi_config: Vec<(String, String)>,
}
/// Parsed `#cloud-config` document.
#[derive(Debug, Clone, Default)]
pub struct CloudConfig {
    /// `hostname:` short hostname.
    pub hostname: Option<String>,
    /// `fqdn:` fully-qualified domain name.
    pub fqdn: Option<String>,
    /// `preserve_hostname:` — when true, hostname module is a no-op.
    pub preserve_hostname: bool,
    /// `manage_etc_hosts:` — regenerate `/etc/hosts` from fqdn/hostname.
    pub manage_etc_hosts: Option<bool>,
    /// `locale:` e.g. `"en_US.UTF-8"`.
    pub locale: Option<String>,
    /// `timezone:` e.g. `"Europe/Berlin"`.
    pub timezone: Option<String>,
    /// `users:` module entries.
    pub users: Vec<UserConfig>,
    /// `ssh_pwauth:` — PasswordAuthentication yes/no.
    pub ssh_pwauth: Option<bool>,
    /// `package_update:` — run the distro package refresh.
    pub package_update: bool,
    /// `package_upgrade:` — run the distro package upgrade.
    pub package_upgrade: bool,
    /// `package_reboot_if_required:`.
    pub package_reboot_if_required: bool,
    /// `packages:` — additional packages to install at first boot.
    pub packages: Vec<String>,
    /// `write_files:` entries.
    pub write_files: Vec<WriteFile>,
    /// `runcmd:` entries (run once per instance, late).
    pub runcmd: Vec<Cmd>,
    /// `bootcmd:` entries (run every boot, early).
    pub bootcmd: Vec<Cmd>,
    /// `ssh_deletekeys:` — regenerate host keys (we model as a flag).
    pub ssh_deletekeys: bool,
    /// `ntp_servers:` — NTP pool servers to configure at first boot.
    pub ntp_servers: Vec<String>,
    /// `network_interfaces:` — network interface configuration list.
    pub network_interfaces: Vec<NetworkInterface>,
    /// `wifi_networks:` — Wi-Fi networks to configure at first boot via wpa_supplicant.
    pub wifi_networks: Vec<WifiNetwork>,
    /// `growpart:` — auto-expand a partition to fill available device space.
    pub growpart: Option<GrowPartConfig>,
    /// `resizefs:` — resize the root (or named) filesystem after growpart.
    pub resizefs: Option<ResizeFsConfig>,
    /// `final_message:` — banner logged after all modules run.
    pub final_message: Option<String>,
    /// `bootconfig:` — ARM SBC boot parameters and device-tree overlay config.
    pub bootconfig: Vec<BootconfigEntry>,
    /// `disk_setup:` — partition disks at first boot (cloud-init compatible).
    pub disk_setup: Vec<DiskSetupEntry>,
    /// `fs_setup:` — format partitions at first boot (cloud-init compatible).
    pub fs_setup: Vec<FsSetupEntry>,
    /// Raw extra keys kept for forward compatibility reporting.
    pub extra_keys: Vec<String>,
}

#[derive(Deserialize)]
struct RawDoc {
    hostname: Option<serde_yaml::Value>,
    fqdn: Option<serde_yaml::Value>,
    preserve_hostname: Option<serde_yaml::Value>,
    manage_etc_hosts: Option<serde_yaml::Value>,
    locale: Option<serde_yaml::Value>,
    timezone: Option<serde_yaml::Value>,
    users: Option<serde_yaml::Value>,
    ssh_pwauth: Option<serde_yaml::Value>,
    package_update: Option<serde_yaml::Value>,
    package_upgrade: Option<serde_yaml::Value>,
    package_reboot_if_required: Option<serde_yaml::Value>,
    packages: Option<serde_yaml::Value>,
    write_files: Option<serde_yaml::Value>,
    runcmd: Option<serde_yaml::Value>,
    bootcmd: Option<serde_yaml::Value>,
    ssh_deletekeys: Option<serde_yaml::Value>,
    ntp_servers: Option<serde_yaml::Value>,
    network_interfaces: Option<serde_yaml::Value>,
    wifi_networks: Option<serde_yaml::Value>,
    growpart: Option<serde_yaml::Value>,
    resizefs: Option<serde_yaml::Value>,
    final_message: Option<serde_yaml::Value>,
    bootconfig: Option<serde_yaml::Value>,
    disk_setup: Option<serde_yaml::Value>,
    fs_setup: Option<serde_yaml::Value>,
    #[serde(flatten)]
    rest: BTreeMap<String, serde_yaml::Value>,
}

fn yaml_to_string(v: &serde_yaml::Value) -> Result<String, UserDataError> {
    match v {
        serde_yaml::Value::String(s) => Ok(s.clone()),
        serde_yaml::Value::Number(n) => Ok(n.to_string()),
        serde_yaml::Value::Bool(b) => Ok(b.to_string()),
        _ => Err(UserDataError::Field(format!("expected scalar, got {v:?}"))),
    }
}

fn yaml_to_bool(v: &serde_yaml::Value, key: &str) -> Result<bool, UserDataError> {
    match v {
        serde_yaml::Value::Bool(b) => Ok(*b),
        serde_yaml::Value::String(s) => match s.as_str() {
            "true" | "yes" | "on" => Ok(true),
            "false" | "no" | "off" => Ok(false),
            _ => Err(UserDataError::Field(format!("{key}: bad bool '{s}'"))),
        },
        _ => Err(UserDataError::Field(format!("{key}: expected bool"))),
    }
}

fn yaml_to_string_vec(v: &serde_yaml::Value) -> Result<Vec<String>, UserDataError> {
    match v {
        serde_yaml::Value::Sequence(seq) => seq.iter().map(yaml_to_string).collect(),
        serde_yaml::Value::String(s) => Ok(vec![s.clone()]),
        _ => Err(UserDataError::Field("expected sequence".into())),
    }
}

/// `runcmd`/`bootcmd` accept `cmd: [a, b]` or `cmd: "a b"` or `- [a, b]`.
fn parse_cmd(v: &serde_yaml::Value) -> Result<Cmd, UserDataError> {
    let argv = match v {
        serde_yaml::Value::Mapping(m) => {
            let inner = m
                .get(serde_yaml::Value::String("cmd".into()))
                .ok_or_else(|| UserDataError::Field("runcmd entry missing 'cmd'".into()))?;
            parse_cmd(inner)?
        }
        serde_yaml::Value::Sequence(seq) => Cmd {
            argv: seq.iter().map(yaml_to_string).collect::<Result<_, _>>()?,
        },
        serde_yaml::Value::String(s) => Cmd {
            argv: split_shell_words(s),
        },
        _ => return Err(UserDataError::Field("unsupported runcmd entry".into())),
    };
    if argv.argv.is_empty() {
        return Err(UserDataError::Field("empty command".into()));
    }
    Ok(argv)
}

/// Minimal POSIX-ish word splitting for `runcmd` string form: whitespace
/// separates words, single/double quotes group, backslash escapes.
pub fn split_shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    let mut quote: Option<char> = None;
    let mut has_word = false;
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    has_word = true;
                }
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                        has_word = true;
                    }
                }
                c if c.is_whitespace() => {
                    if has_word || !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                        has_word = false;
                    }
                }
                _ => {
                    cur.push(c);
                    has_word = true;
                }
            },
        }
    }
    if has_word || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn parse_users(v: &serde_yaml::Value) -> Result<Vec<UserConfig>, UserDataError> {
    let seq = match v {
        serde_yaml::Value::Sequence(s) => s,
        serde_yaml::Value::Null => return Ok(Vec::new()),
        _ => return Err(UserDataError::Field("users: expected sequence".into())),
    };
    let mut users = Vec::new();
    for item in seq {
        let m = match item {
            serde_yaml::Value::Mapping(m) => m,
            serde_yaml::Value::String(name) => {
                // Bare `- name` shorthand.
                users.push(UserConfig {
                    name: name.clone(),
                    active: true,
                    lock_passwd: true,
                    ..Default::default()
                });
                continue;
            }
            _ => return Err(UserDataError::Field("users: bad entry".into())),
        };
        let get = |k: &str| m.get(serde_yaml::Value::String(k.into()));
        let mut u = UserConfig {
            name: get("name")
                .map(yaml_to_string)
                .transpose()?
                .ok_or_else(|| UserDataError::Field("user missing 'name'".into()))?,
            active: true,
            ..Default::default()
        };
        u.gecos = get("gecos").map(yaml_to_string).transpose()?;
        u.homedir = get("homedir").map(yaml_to_string).transpose()?;
        u.shell = get("shell").map(yaml_to_string).transpose()?;
        u.group = get("group").map(yaml_to_string).transpose()?;
        u.groups = get("groups")
            .map(yaml_to_string_vec)
            .transpose()?
            .unwrap_or_default();
        u.ssh_authorized_keys = get("ssh_authorized_keys")
            .map(yaml_to_string_vec)
            .transpose()?
            .unwrap_or_default();
        u.lock_passwd = get("lock_passwd")
            .map(|v| yaml_to_bool(v, "lock_passwd"))
            .transpose()?
            .unwrap_or(true);
        u.active = get("inactive")
            .map(|v| yaml_to_bool(v, "inactive"))
            .transpose()
            .map(|x| !x.unwrap_or(false))
            .unwrap_or(true);
        u.uid = get("uid").and_then(|v| v.as_u64()).map(|n| n as u32);
        u.gid = get("gid").and_then(|v| v.as_u64()).map(|n| n as u32);
        // `sudo:` accepts string rule or list of rules.
        if let Some(sv) = get("sudo") {
            u.sudo = Some(match sv {
                serde_yaml::Value::String(s) => s.clone(),
                serde_yaml::Value::Sequence(seq) => seq
                    .iter()
                    .map(yaml_to_string)
                    .collect::<Result<Vec<_>, _>>()?
                    .join(", "),
                _ => return Err(UserDataError::Field("sudo: bad type".into())),
            });
        }
        users.push(u);
    }
    Ok(users)
}

fn parse_write_files(v: &serde_yaml::Value) -> Result<Vec<WriteFile>, UserDataError> {
    let seq = match v {
        serde_yaml::Value::Sequence(s) => s,
        serde_yaml::Value::Null => return Ok(Vec::new()),
        _ => {
            return Err(UserDataError::Field(
                "write_files: expected sequence".into(),
            ))
        }
    };
    let mut files = Vec::new();
    for item in seq {
        let m = match item {
            serde_yaml::Value::Mapping(m) => m,
            _ => return Err(UserDataError::Field("write_files: bad entry".into())),
        };
        let get = |k: &str| m.get(serde_yaml::Value::String(k.into()));
        let path = get("path")
            .map(yaml_to_string)
            .transpose()?
            .ok_or_else(|| UserDataError::Field("write_files entry missing 'path'".into()))?;
        let content = get("content")
            .map(yaml_to_string)
            .transpose()?
            .unwrap_or_default();
        files.push(WriteFile {
            path,
            content,
            permissions: get("permissions").map(yaml_to_string).transpose()?,
            encoding: get("encoding").map(yaml_to_string).transpose()?,
            owner: get("owner").map(yaml_to_string).transpose()?,
        });
    }
    Ok(files)
}

fn parse_cmd_list(v: &serde_yaml::Value, key: &str) -> Result<Vec<Cmd>, UserDataError> {
    match v {
        serde_yaml::Value::Null => Ok(Vec::new()),
        serde_yaml::Value::Sequence(seq) => {
            // cloud-init semantics: a flat list of scalars is ONE command
            // (`runcmd: [echo, hi]`); nested lists/mappings are many commands.
            let all_scalar = seq.iter().all(|i| {
                matches!(
                    i,
                    serde_yaml::Value::String(_)
                        | serde_yaml::Value::Number(_)
                        | serde_yaml::Value::Bool(_)
                )
            });
            if all_scalar && !seq.is_empty() {
                return parse_cmd(v).map(|c| vec![c]);
            }
            seq.iter().map(parse_cmd).collect()
        }
        serde_yaml::Value::String(_) | serde_yaml::Value::Mapping(_) => {
            Ok(vec![parse_cmd(v).map_err(|e| {
                UserDataError::Field(format!("{key}: {e}"))
            })?])
        }
        _ => Err(UserDataError::Field(format!("{key}: expected sequence"))),
    }
}

/// Parse a `network_interfaces:` list.
fn parse_network_interfaces(v: &serde_yaml::Value) -> Result<Vec<NetworkInterface>, UserDataError> {
    let seq = match v {
        serde_yaml::Value::Sequence(s) => s,
        serde_yaml::Value::Null => return Ok(Vec::new()),
        _ => {
            return Err(UserDataError::Field(
                "network_interfaces: expected sequence".into(),
            ))
        }
    };
    let mut out = Vec::new();
    for item in seq {
        let m = match item {
            serde_yaml::Value::Mapping(m) => m,
            _ => return Err(UserDataError::Field("network_interfaces: bad entry".into())),
        };
        let get = |k: &str| m.get(serde_yaml::Value::String(k.into()));
        let interface = get("interface")
            .map(yaml_to_string)
            .transpose()?
            .ok_or_else(|| {
                UserDataError::Field("network_interfaces entry missing 'interface'".into())
            })?;
        let address = get("address")
            .map(yaml_to_string)
            .transpose()?
            .unwrap_or_else(|| "dhcp".into());
        let gateway = get("gateway").map(yaml_to_string).transpose()?;
        let nameservers = get("nameservers")
            .map(yaml_to_string_vec)
            .transpose()?
            .unwrap_or_default();
        out.push(NetworkInterface {
            interface,
            address,
            gateway,
            nameservers,
        });
    }
    Ok(out)
}

/// Parse a `growpart:` mapping.
fn parse_growpart(v: &serde_yaml::Value) -> Result<GrowPartConfig, UserDataError> {
    let m = match v {
        serde_yaml::Value::Mapping(m) => m,
        _ => return Err(UserDataError::Field("growpart: expected mapping".into())),
    };
    let get = |k: &str| m.get(serde_yaml::Value::String(k.into()));
    let device = get("device")
        .map(yaml_to_string)
        .transpose()?
        .ok_or_else(|| UserDataError::Field("growpart missing 'device'".into()))?;
    let partition = get("partition")
        .and_then(|v| v.as_u64())
        .map(|n| n as u32)
        .unwrap_or(1);
    Ok(GrowPartConfig { device, partition })
}

/// Parse a `resizefs:` mapping or string.
fn parse_resizefs(v: &serde_yaml::Value) -> Result<ResizeFsConfig, UserDataError> {
    match v {
        serde_yaml::Value::String(s) => Ok(ResizeFsConfig { device: s.clone() }),
        serde_yaml::Value::Mapping(m) => {
            let get = |k: &str| m.get(serde_yaml::Value::String(k.into()));
            let device = get("device")
                .map(yaml_to_string)
                .transpose()?
                .ok_or_else(|| UserDataError::Field("resizefs missing 'device'".into()))?;
            Ok(ResizeFsConfig { device })
        }
        _ => Err(UserDataError::Field(
            "resizefs: expected string or mapping".into(),
        )),
    }
}

/// Parse a `wifi_networks:` list.
fn parse_wifi_networks(v: &serde_yaml::Value) -> Result<Vec<WifiNetwork>, UserDataError> {
    let seq = match v {
        serde_yaml::Value::Sequence(s) => s,
        serde_yaml::Value::Null => return Ok(Vec::new()),
        _ => {
            return Err(UserDataError::Field(
                "wifi_networks: expected sequence".into(),
            ))
        }
    };
    let mut out = Vec::new();
    for item in seq {
        let m = match item {
            serde_yaml::Value::Mapping(m) => m,
            _ => return Err(UserDataError::Field("wifi_networks: bad entry".into())),
        };
        let get = |k: &str| m.get(serde_yaml::Value::String(k.into()));
        let ssid = get("ssid")
            .map(yaml_to_string)
            .transpose()?
            .ok_or_else(|| UserDataError::Field("wifi_networks entry missing 'ssid'".into()))?;
        if ssid.is_empty() || ssid.len() > 32 {
            return Err(UserDataError::Field(format!(
                "wifi_networks ssid must be 1–32 chars, got '{ssid}'"
            )));
        }
        let password = get("password").map(yaml_to_string).transpose()?;
        let hidden = get("hidden")
            .map(|v| yaml_to_bool(v, "hidden"))
            .transpose()?
            .unwrap_or(false);
        let priority = get("priority")
            .and_then(|v| v.as_i64())
            .map(|n| n as i32)
            .unwrap_or(0);
        out.push(WifiNetwork {
            ssid,
            password,
            hidden,
            priority,
        });
    }
    Ok(out)
}

/// Parse a `#cloud-config` document from a string.
///
/// The document must begin with the `#cloud-config` header line (comments and
/// blank lines before it are tolerated, matching cloud-init).
pub fn parse_cloud_config(text: &str) -> Result<CloudConfig, UserDataError> {
    let mut cfg = CloudConfig::default();
    // Locate the header.
    let mut saw_header = false;
    let mut body_start = 0usize;
    let mut offset = 0usize;
    for line in text.lines() {
        offset += line.len() + 1;
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            if t == "#cloud-config" {
                saw_header = true;
                body_start = offset;
                break;
            }
            continue;
        }
        // Non-comment content before header → malformed.
        return Err(UserDataError::MissingHeader);
    }
    if !saw_header {
        // Whole doc may still be a bare YAML map without header — accept if it
        // parses and contains known keys? cloud-init requires the header for
        // text user-data; be strict like upstream.
        return Err(UserDataError::MissingHeader);
    }
    let body = &text[body_start.min(text.len())..];
    let raw: RawDoc = serde_yaml::from_str(body).map_err(|e| UserDataError::Yaml(e.to_string()))?;

    cfg.hostname = raw.hostname.as_ref().map(yaml_to_string).transpose()?;
    cfg.fqdn = raw.fqdn.as_ref().map(yaml_to_string).transpose()?;
    cfg.preserve_hostname = raw
        .preserve_hostname
        .as_ref()
        .map(|v| yaml_to_bool(v, "preserve_hostname"))
        .transpose()?
        .unwrap_or(false);
    cfg.manage_etc_hosts = raw
        .manage_etc_hosts
        .as_ref()
        .map(|v| yaml_to_bool(v, "manage_etc_hosts"))
        .transpose()?;
    cfg.locale = raw.locale.as_ref().map(yaml_to_string).transpose()?;
    cfg.timezone = raw.timezone.as_ref().map(yaml_to_string).transpose()?;
    cfg.users = raw
        .users
        .as_ref()
        .map(parse_users)
        .transpose()?
        .unwrap_or_default();
    cfg.ssh_pwauth = raw
        .ssh_pwauth
        .as_ref()
        .map(|v| yaml_to_bool(v, "ssh_pwauth"))
        .transpose()?;
    cfg.package_update = raw
        .package_update
        .as_ref()
        .map(|v| yaml_to_bool(v, "package_update"))
        .transpose()?
        .unwrap_or(false);
    cfg.package_upgrade = raw
        .package_upgrade
        .as_ref()
        .map(|v| yaml_to_bool(v, "package_upgrade"))
        .transpose()?
        .unwrap_or(false);
    cfg.package_reboot_if_required = raw
        .package_reboot_if_required
        .as_ref()
        .map(|v| yaml_to_bool(v, "package_reboot_if_required"))
        .transpose()?
        .unwrap_or(false);
    cfg.packages = raw
        .packages
        .as_ref()
        .map(yaml_to_string_vec)
        .transpose()?
        .unwrap_or_default();
    cfg.write_files = raw
        .write_files
        .as_ref()
        .map(parse_write_files)
        .transpose()?
        .unwrap_or_default();
    cfg.runcmd = raw
        .runcmd
        .as_ref()
        .map(|v| parse_cmd_list(v, "runcmd"))
        .transpose()?
        .unwrap_or_default();
    cfg.bootcmd = raw
        .bootcmd
        .as_ref()
        .map(|v| parse_cmd_list(v, "bootcmd"))
        .transpose()?
        .unwrap_or_default();
    cfg.ssh_deletekeys = raw
        .ssh_deletekeys
        .as_ref()
        .map(|v| yaml_to_bool(v, "ssh_deletekeys"))
        .transpose()?
        .unwrap_or(false);
    cfg.ntp_servers = raw
        .ntp_servers
        .as_ref()
        .map(yaml_to_string_vec)
        .transpose()?
        .unwrap_or_default();
    cfg.network_interfaces = raw
        .network_interfaces
        .as_ref()
        .map(parse_network_interfaces)
        .transpose()?
        .unwrap_or_default();
    cfg.wifi_networks = raw
        .wifi_networks
        .as_ref()
        .map(parse_wifi_networks)
        .transpose()?
        .unwrap_or_default();
    cfg.growpart = raw.growpart.as_ref().map(parse_growpart).transpose()?;
    cfg.resizefs = raw.resizefs.as_ref().map(parse_resizefs).transpose()?;
    cfg.final_message = raw.final_message.as_ref().map(yaml_to_string).transpose()?;
    cfg.bootconfig = raw
        .bootconfig
        .as_ref()
        .map(parse_bootconfig)
        .transpose()?
        .unwrap_or_default();
    cfg.disk_setup = raw
        .disk_setup
        .as_ref()
        .map(parse_disk_setup)
        .transpose()?
        .unwrap_or_default();
    cfg.fs_setup = raw
        .fs_setup
        .as_ref()
        .map(parse_fs_setup)
        .transpose()?
        .unwrap_or_default();
    cfg.extra_keys = raw.rest.keys().cloned().collect();
    Ok(cfg)
}

/// Load and parse `user-data` from a path.
pub fn load_user_data(path: &Path) -> Result<CloudConfig, UserDataError> {
    let text = std::fs::read_to_string(path)?;
    parse_cloud_config(&text)
}

/// Parse a `disk_setup:` value.
///
/// Accepts the cloud-init-compatible mapping form where each key is a device
/// path:
/// ```yaml
/// disk_setup:
///   /dev/sda:
///     table_type: gpt
///     overwrite: false
///     partitions:
///       - num: 1
///         part_type: efi
///         size: 512M
///         flags: [esp]
///       - num: 2
///         part_type: linux
///         size: ""
/// ```
fn parse_disk_setup(v: &serde_yaml::Value) -> Result<Vec<DiskSetupEntry>, UserDataError> {
    let map = match v {
        serde_yaml::Value::Mapping(m) => m,
        serde_yaml::Value::Null => return Ok(Vec::new()),
        _ => return Err(UserDataError::Field("disk_setup: expected mapping".into())),
    };
    let mut out = Vec::new();
    for (key, val) in map {
        let device = yaml_to_string(key)?;
        if !device.starts_with("/dev/") {
            return Err(UserDataError::Field(format!(
                "disk_setup: device '{device}' must start with /dev/"
            )));
        }
        if std::path::Path::new(&device)
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(UserDataError::Field(format!(
                "disk_setup: device '{device}' contains path traversal"
            )));
        }
        let cfg = match val {
            serde_yaml::Value::Mapping(m) => m,
            _ => {
                return Err(UserDataError::Field(format!(
                    "disk_setup: value for '{device}' must be a mapping"
                )))
            }
        };
        let get = |k: &str| cfg.get(serde_yaml::Value::String(k.into()));
        let table_type = match get("table_type")
            .map(yaml_to_string)
            .transpose()?
            .as_deref()
        {
            Some("mbr") | Some("dos") => PartTableType::Mbr,
            Some("gpt") | None => PartTableType::Gpt,
            Some(other) => {
                return Err(UserDataError::Field(format!(
                    "disk_setup: unknown table_type '{other}'"
                )))
            }
        };
        let overwrite = get("overwrite")
            .map(|v| yaml_to_bool(v, "disk_setup.overwrite"))
            .transpose()?
            .unwrap_or(false);
        let partitions = get("partitions")
            .map(parse_partition_defs)
            .transpose()?
            .unwrap_or_default();
        out.push(DiskSetupEntry {
            device,
            table_type,
            overwrite,
            partitions,
        });
    }
    Ok(out)
}

fn parse_partition_defs(v: &serde_yaml::Value) -> Result<Vec<PartitionDef>, UserDataError> {
    let seq = match v {
        serde_yaml::Value::Sequence(s) => s,
        serde_yaml::Value::Null => return Ok(Vec::new()),
        _ => {
            return Err(UserDataError::Field(
                "disk_setup.partitions: expected sequence".into(),
            ))
        }
    };
    let mut out = Vec::new();
    for item in seq {
        let m = match item {
            serde_yaml::Value::Mapping(m) => m,
            _ => {
                return Err(UserDataError::Field(
                    "partition entry must be a mapping".into(),
                ))
            }
        };
        let get = |k: &str| m.get(serde_yaml::Value::String(k.into()));
        let num = get("num")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32)
            .unwrap_or(0);
        let part_type = get("part_type")
            .map(yaml_to_string)
            .transpose()?
            .unwrap_or_else(|| "linux".into());
        let size = get("size")
            .map(yaml_to_string)
            .transpose()?
            .unwrap_or_default();
        let flags = get("flags")
            .map(yaml_to_string_vec)
            .transpose()?
            .unwrap_or_default();
        // Allowlist parted partition flags.
        for flag in &flags {
            match flag.as_str() {
                "boot" | "esp" | "lvm" | "raid" | "swap" | "hidden" | "diag"
                | "legacy_boot" | "msftdata" | "msftres" | "bls_boot" | "linux-home" => {}
                other => {
                    return Err(UserDataError::Field(format!(
                        "disk_setup: unsupported partition flag '{other}'"
                    )))
                }
            }
        }
        out.push(PartitionDef {
            num,
            part_type,
            size,
            flags,
        });
    }
    Ok(out)
}

/// Parse a `fs_setup:` sequence.
fn parse_fs_setup(v: &serde_yaml::Value) -> Result<Vec<FsSetupEntry>, UserDataError> {
    let seq = match v {
        serde_yaml::Value::Sequence(s) => s,
        serde_yaml::Value::Null => return Ok(Vec::new()),
        _ => return Err(UserDataError::Field("fs_setup: expected sequence".into())),
    };
    let mut out = Vec::new();
    for item in seq {
        let m = match item {
            serde_yaml::Value::Mapping(m) => m,
            _ => {
                return Err(UserDataError::Field(
                    "fs_setup entry must be a mapping".into(),
                ))
            }
        };
        let get = |k: &str| m.get(serde_yaml::Value::String(k.into()));
        let device = get("device")
            .map(yaml_to_string)
            .transpose()?
            .ok_or_else(|| UserDataError::Field("fs_setup entry missing 'device'".into()))?;
        if !device.starts_with("/dev/") {
            return Err(UserDataError::Field(format!(
                "fs_setup: device '{device}' must start with /dev/"
            )));
        }
        if std::path::Path::new(&device)
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(UserDataError::Field(format!(
                "fs_setup: device '{device}' contains path traversal"
            )));
        }
        let filesystem = get("filesystem")
            .map(yaml_to_string)
            .transpose()?
            .unwrap_or_else(|| "ext4".into());
        // Allowlist filesystem types.
        match filesystem.as_str() {
            "ext4" | "ext3" | "ext2" | "btrfs" | "xfs" | "vfat" | "fat32" | "swap" | "f2fs"
            | "ntfs" | "exfat" => {}
            other => {
                return Err(UserDataError::Field(format!(
                    "fs_setup: unsupported filesystem '{other}'"
                )))
            }
        }
        let label = get("label").map(yaml_to_string).transpose()?;
        let overwrite = get("overwrite")
            .map(|v| yaml_to_bool(v, "fs_setup.overwrite"))
            .transpose()?
            .unwrap_or(false);
        let extra_opts = get("extra_opts")
            .map(yaml_to_string_vec)
            .transpose()?
            .unwrap_or_default();
        out.push(FsSetupEntry {
            label,
            device,
            filesystem,
            overwrite,
            extra_opts,
        });
    }
    Ok(out)
}

/// Parse a `bootconfig:` value — either a single mapping or a sequence of
/// mappings (to allow multiple boot targets in one user-data).
fn parse_bootconfig(v: &serde_yaml::Value) -> Result<Vec<BootconfigEntry>, UserDataError> {
    match v {
        serde_yaml::Value::Sequence(seq) => seq.iter().map(parse_single_bootconfig).collect(),
        serde_yaml::Value::Mapping(_) => Ok(vec![parse_single_bootconfig(v)?]),
        _ => Err(UserDataError::Field(
            "bootconfig: expected mapping or sequence".into(),
        )),
    }
}

fn parse_single_bootconfig(v: &serde_yaml::Value) -> Result<BootconfigEntry, UserDataError> {
    let map = match v {
        serde_yaml::Value::Mapping(m) => m,
        _ => {
            return Err(UserDataError::Field(
                "bootconfig entry must be a mapping".into(),
            ))
        }
    };
    let target = map
        .get(serde_yaml::Value::String("target".into()))
        .ok_or_else(|| UserDataError::Field("bootconfig: missing 'target' field".into()))
        .and_then(yaml_to_string)?;
    // Validate target value.
    match target.as_str() {
        "rpi" | "extlinux" | "uboot" => {}
        other => {
            return Err(UserDataError::Field(format!(
                "bootconfig: unknown target '{other}'; expected rpi, extlinux, or uboot"
            )))
        }
    }
    let extra_args: Vec<String> = map
        .get(serde_yaml::Value::String("extra_args".into()))
        .map(|v| match v {
            serde_yaml::Value::Sequence(s) => {
                s.iter().filter_map(|x| yaml_to_string(x).ok()).collect()
            }
            _ => yaml_to_string(v).ok().map(|s| vec![s]).unwrap_or_default(),
        })
        .unwrap_or_default();
    let dt_overlays: Vec<String> = map
        .get(serde_yaml::Value::String("dt_overlays".into()))
        .map(|v| match v {
            serde_yaml::Value::Sequence(s) => {
                s.iter().filter_map(|x| yaml_to_string(x).ok()).collect()
            }
            _ => yaml_to_string(v).ok().map(|s| vec![s]).unwrap_or_default(),
        })
        .unwrap_or_default();
    // `rpi_config` is a sequence of `{key: ..., value: ...}` mappings.
    let rpi_config: Vec<(String, String)> = map
        .get(serde_yaml::Value::String("rpi_config".into()))
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|item| {
                    let m = item.as_mapping()?;
                    let k = m
                        .get(serde_yaml::Value::String("key".into()))
                        .and_then(|v| yaml_to_string(v).ok())?;
                    let val = m
                        .get(serde_yaml::Value::String("value".into()))
                        .and_then(|v| yaml_to_string(v).ok())?;
                    Some((k, val))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(BootconfigEntry {
        target,
        extra_args,
        dt_overlays,
        rpi_config,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_doc() {
        // Arrange
        let doc = "#cloud-config\nhostname: testbox\n";
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.hostname.as_deref(), Some("testbox"));
    }

    #[test]
    fn tolerates_comments_before_header() {
        // Arrange
        let doc = "# a comment\n\n#cloud-config\nfqdn: a.b.c\n";
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.fqdn.as_deref(), Some("a.b.c"));
    }

    #[test]
    fn rejects_missing_header() {
        // Arrange
        let doc = "hostname: x\n";
        // Act
        let res = parse_cloud_config(doc);
        // Assert
        assert!(matches!(res, Err(UserDataError::MissingHeader)));
    }

    #[test]
    fn parses_users_and_keys() {
        // Arrange
        let doc = r#"#cloud-config
users:
  - name: alice
    gecos: Alice A
    groups: [sudo, docker]
    ssh_authorized_keys:
      - ssh-ed25519 AAAA alice@host
  - bob
"#;
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.users.len(), 2);
        assert_eq!(cfg.users[0].name, "alice");
        assert_eq!(cfg.users[0].ssh_authorized_keys.len(), 1);
        assert_eq!(cfg.users[1].name, "bob");
        assert!(cfg.users[1].active);
    }

    #[test]
    fn parses_runcmd_forms() {
        // Arrange
        let doc = r#"#cloud-config
runcmd:
  - echo hello
  - ["systemctl", "restart", "ssh"]
  - cmd: df -h /
"#;
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.runcmd.len(), 3);
        assert_eq!(cfg.runcmd[0].argv, vec!["echo", "hello"]);
        assert_eq!(cfg.runcmd[1].argv[0], "systemctl");
        assert_eq!(cfg.runcmd[2].argv[2], "/");
    }

    #[test]
    fn parses_write_files_and_flags() {
        // Arrange
        let doc = r#"#cloud-config
write_files:
  - path: /etc/motd
    content: |
      hello
    permissions: "0644"
ssh_pwauth: false
package_update: true
"#;
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.write_files[0].path, "/etc/motd");
        assert_eq!(cfg.write_files[0].permissions.as_deref(), Some("0644"));
        assert_eq!(cfg.ssh_pwauth, Some(false));
        assert!(cfg.package_update);
    }

    #[test]
    fn ignores_unknown_keys() {
        // Arrange
        let doc = "#cloud-config\nhostname: h\nsome_future_key: [1,2]\n";
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert!(cfg.extra_keys.contains(&"some_future_key".to_string()));
    }

    #[test]
    fn split_shell_words_quotes() {
        // Arrange + Act
        let v = split_shell_words("echo 'a b' \"c d\" e\\ f");
        // Assert
        assert_eq!(v, vec!["echo", "a b", "c d", "e f"]);
    }

    #[test]
    fn parses_packages_list() {
        // Arrange
        let doc = "#cloud-config\npackages:\n  - curl\n  - git\n  - build-essential\n";
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.packages, vec!["curl", "git", "build-essential"]);
    }

    #[test]
    fn parses_ntp_servers() {
        // Arrange
        let doc = "#cloud-config\nntp_servers:\n  - 0.pool.ntp.org\n  - 1.pool.ntp.org\n";
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.ntp_servers, vec!["0.pool.ntp.org", "1.pool.ntp.org"]);
    }

    #[test]
    fn parses_network_interfaces_dhcp() {
        // Arrange
        let doc = r#"#cloud-config
network_interfaces:
  - interface: eth0
    address: dhcp
"#;
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.network_interfaces.len(), 1);
        assert_eq!(cfg.network_interfaces[0].interface, "eth0");
        assert_eq!(cfg.network_interfaces[0].address, "dhcp");
        assert!(cfg.network_interfaces[0].gateway.is_none());
    }

    #[test]
    fn parses_network_interfaces_static() {
        // Arrange
        let doc = r#"#cloud-config
network_interfaces:
  - interface: eth0
    address: "10.0.0.5/24"
    gateway: "10.0.0.1"
    nameservers:
      - "8.8.8.8"
      - "1.1.1.1"
"#;
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        let iface = &cfg.network_interfaces[0];
        assert_eq!(iface.address, "10.0.0.5/24");
        assert_eq!(iface.gateway.as_deref(), Some("10.0.0.1"));
        assert_eq!(iface.nameservers, vec!["8.8.8.8", "1.1.1.1"]);
    }

    #[test]
    fn parses_growpart_and_resizefs() {
        // Arrange
        let doc = r#"#cloud-config
growpart:
  device: /dev/sda
  partition: 1
resizefs:
  device: /dev/sda1
"#;
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        let gp = cfg.growpart.unwrap();
        assert_eq!(gp.device, "/dev/sda");
        assert_eq!(gp.partition, 1);
        let rf = cfg.resizefs.unwrap();
        assert_eq!(rf.device, "/dev/sda1");
    }

    #[test]
    fn parses_resizefs_shorthand_string() {
        // Arrange
        let doc = "#cloud-config\nresizefs: /dev/mmcblk0p1\n";
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.resizefs.unwrap().device, "/dev/mmcblk0p1");
    }

    #[test]
    fn parses_final_message() {
        // Arrange
        let doc = "#cloud-config\nfinal_message: \"SigmaOS first-boot complete\"\n";
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(
            cfg.final_message.as_deref(),
            Some("SigmaOS first-boot complete")
        );
    }

    #[test]
    fn parses_wifi_networks_wpa() {
        // Arrange
        let doc = r#"#cloud-config
wifi_networks:
  - ssid: HomeNet
    password: supersecret
    hidden: false
    priority: 10
"#;
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.wifi_networks.len(), 1);
        let net = &cfg.wifi_networks[0];
        assert_eq!(net.ssid, "HomeNet");
        assert_eq!(net.password.as_deref(), Some("supersecret"));
        assert!(!net.hidden);
        assert_eq!(net.priority, 10);
    }

    #[test]
    fn parses_wifi_networks_open_hidden() {
        // Arrange
        let doc = r#"#cloud-config
wifi_networks:
  - ssid: CorpWifi
    hidden: true
"#;
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.wifi_networks.len(), 1);
        let net = &cfg.wifi_networks[0];
        assert!(net.password.is_none());
        assert!(net.hidden);
        assert_eq!(net.priority, 0);
    }

    #[test]
    fn rejects_empty_wifi_ssid() {
        // Arrange
        let doc = "#cloud-config\nwifi_networks:\n  - ssid: \"\"\n    password: x\n";
        // Act
        let res = parse_cloud_config(doc);
        // Assert
        assert!(res.is_err());
    }

    #[test]
    fn parses_bootconfig_rpi() {
        // Arrange
        let doc = concat!(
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
        );
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.bootconfig.len(), 1);
        let bc = &cfg.bootconfig[0];
        assert_eq!(bc.target, "rpi");
        assert_eq!(
            bc.extra_args,
            vec!["cgroup_enable=cpuset", "cgroup_enable=memory"]
        );
        assert_eq!(bc.dt_overlays, vec!["dwc2", "i2c-rtc,pcf85063"]);
        assert_eq!(
            bc.rpi_config,
            vec![("gpu_mem".to_string(), "64".to_string())]
        );
    }

    #[test]
    fn parses_bootconfig_extlinux() {
        // Arrange
        let doc = concat!(
            "#cloud-config\n",
            "bootconfig:\n",
            "  target: extlinux\n",
            "  extra_args: [\"console=ttyS0,115200\"]\n",
            "  dt_overlays: [\"rockchip/rk3588s\"]\n",
        );
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.bootconfig[0].target, "extlinux");
        assert_eq!(cfg.bootconfig[0].extra_args, vec!["console=ttyS0,115200"]);
        assert_eq!(cfg.bootconfig[0].dt_overlays, vec!["rockchip/rk3588s"]);
    }

    #[test]
    fn parses_bootconfig_uboot() {
        // Arrange
        let doc = concat!(
            "#cloud-config\n",
            "bootconfig:\n",
            "  target: uboot\n",
            "  extra_args: [\"earlycon\"]\n",
            "  dt_overlays: [\"sun50i-h616\"]\n",
        );
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.bootconfig[0].target, "uboot");
    }

    #[test]
    fn bootconfig_rejects_unknown_target() {
        // Arrange
        let doc = "#cloud-config\nbootconfig:\n  target: bios\n";
        // Act
        let res = parse_cloud_config(doc);
        // Assert
        assert!(res.is_err());
        assert!(res.unwrap_err().to_string().contains("unknown target"));
    }

    #[test]
    fn bootconfig_rejects_missing_target() {
        // Arrange
        let doc = "#cloud-config\nbootconfig:\n  extra_args: [\"foo\"]\n";
        // Act
        let res = parse_cloud_config(doc);
        // Assert
        assert!(res.is_err());
        assert!(res.unwrap_err().to_string().contains("missing 'target'"));
    }

    // ─── disk_setup tests ────────────────────────────────────────────────────

    #[test]
    fn parses_disk_setup_gpt_with_partitions_aaa() {
        // Arrange
        let doc = concat!(
            "#cloud-config\n",
            "disk_setup:\n",
            "  /dev/sda:\n",
            "    table_type: gpt\n",
            "    overwrite: false\n",
            "    partitions:\n",
            "      - num: 1\n",
            "        part_type: efi\n",
            "        size: 512M\n",
            "        flags: [esp]\n",
            "      - num: 2\n",
            "        part_type: linux\n",
            "        size: \"\"\n",
        );
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.disk_setup.len(), 1);
        let ds = &cfg.disk_setup[0];
        assert_eq!(ds.device, "/dev/sda");
        assert_eq!(ds.table_type, PartTableType::Gpt);
        assert!(!ds.overwrite);
        assert_eq!(ds.partitions.len(), 2);
        assert_eq!(ds.partitions[0].part_type, "efi");
        assert_eq!(ds.partitions[0].size, "512M");
        assert_eq!(ds.partitions[0].flags, vec!["esp"]);
        assert_eq!(ds.partitions[1].size, "");
    }

    #[test]
    fn parses_disk_setup_mbr_aaa() {
        // Arrange
        let doc = concat!(
            "#cloud-config\n",
            "disk_setup:\n",
            "  /dev/mmcblk0:\n",
            "    table_type: mbr\n",
            "    overwrite: true\n",
        );
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.disk_setup[0].table_type, PartTableType::Mbr);
        assert!(cfg.disk_setup[0].overwrite);
    }

    #[test]
    fn disk_setup_rejects_non_dev_path_aaa() {
        // Arrange
        let doc = concat!(
            "#cloud-config\n",
            "disk_setup:\n",
            "  /etc/passwd:\n",
            "    table_type: gpt\n",
        );
        // Act
        let res = parse_cloud_config(doc);
        // Assert
        assert!(res.is_err());
        assert!(
            res.unwrap_err().to_string().contains("/dev/"),
            "error should mention /dev/ prefix"
        );
    }

    #[test]
    fn disk_setup_rejects_unknown_table_type_aaa() {
        // Arrange
        let doc = concat!(
            "#cloud-config\n",
            "disk_setup:\n",
            "  /dev/sda:\n",
            "    table_type: bsd\n",
        );
        // Act
        let res = parse_cloud_config(doc);
        // Assert
        assert!(res.is_err());
        assert!(res.unwrap_err().to_string().contains("unknown table_type"));
    }

    // ─── fs_setup tests ──────────────────────────────────────────────────────

    #[test]
    fn parses_fs_setup_sequence_aaa() {
        // Arrange
        let doc = concat!(
            "#cloud-config\n",
            "fs_setup:\n",
            "  - device: /dev/sda1\n",
            "    filesystem: vfat\n",
            "    label: EFI\n",
            "    overwrite: true\n",
            "  - device: /dev/sda2\n",
            "    filesystem: btrfs\n",
        );
        // Act
        let cfg = parse_cloud_config(doc).unwrap();
        // Assert
        assert_eq!(cfg.fs_setup.len(), 2);
        let efi = &cfg.fs_setup[0];
        assert_eq!(efi.device, "/dev/sda1");
        assert_eq!(efi.filesystem, "vfat");
        assert_eq!(efi.label.as_deref(), Some("EFI"));
        assert!(efi.overwrite);
        let root = &cfg.fs_setup[1];
        assert_eq!(root.device, "/dev/sda2");
        assert_eq!(root.filesystem, "btrfs");
        assert!(!root.overwrite);
    }

    #[test]
    fn fs_setup_rejects_non_dev_path_aaa() {
        // Arrange
        let doc = concat!(
            "#cloud-config\n",
            "fs_setup:\n",
            "  - device: /tmp/fake\n",
            "    filesystem: ext4\n",
        );
        // Act
        let res = parse_cloud_config(doc);
        // Assert
        assert!(res.is_err());
    }

    #[test]
    fn fs_setup_rejects_unsupported_filesystem_aaa() {
        // Arrange
        let doc = concat!(
            "#cloud-config\n",
            "fs_setup:\n",
            "  - device: /dev/sda1\n",
            "    filesystem: zfs\n",
        );
        // Act
        let res = parse_cloud_config(doc);
        // Assert
        assert!(res.is_err());
        assert!(
            res.unwrap_err()
                .to_string()
                .contains("unsupported filesystem"),
            "expected 'unsupported filesystem' error"
        );
    }

    #[test]
    fn disk_setup_rejects_unknown_partition_flag_aaa() {
        // Arrange — flag is not in the allowlist; could be an injection attempt.
        let doc = concat!(
            "#cloud-config\n",
            "disk_setup:\n",
            "  /dev/sda:\n",
            "    table_type: gpt\n",
            "    partitions:\n",
            "      - size: 512M\n",
            "        flags: [inject-me]\n",
        );
        // Act
        let res = parse_cloud_config(doc);
        // Assert — unknown flag must be rejected at parse time, not passed to parted.
        assert!(res.is_err());
        assert!(
            res.unwrap_err()
                .to_string()
                .contains("unsupported partition flag"),
            "expected 'unsupported partition flag' error"
        );
    }

    #[test]
    fn disk_setup_accepts_known_partition_flags_aaa() {
        // Arrange — all known parted flags must parse without error.
        let doc = concat!(
            "#cloud-config\n",
            "disk_setup:\n",
            "  /dev/sda:\n",
            "    table_type: gpt\n",
            "    partitions:\n",
            "      - size: 512M\n",
            "        flags: [esp, boot]\n",
        );
        // Act
        let res = parse_cloud_config(doc);
        // Assert
        assert!(res.is_ok(), "known flags must be accepted: {:?}", res.err());
        let cfg = res.unwrap();
        assert_eq!(cfg.disk_setup.len(), 1);
        let disk = &cfg.disk_setup[0];
        let part = &disk.partitions[0];
        assert!(part.flags.contains(&"esp".to_string()));
        assert!(part.flags.contains(&"boot".to_string()));
    }
}
