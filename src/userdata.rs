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
    /// `write_files:` entries.
    pub write_files: Vec<WriteFile>,
    /// `runcmd:` entries (run once per instance, late).
    pub runcmd: Vec<Cmd>,
    /// `bootcmd:` entries (run every boot, early).
    pub bootcmd: Vec<Cmd>,
    /// `ssh_deletekeys:` — regenerate host keys (we model as a flag).
    pub ssh_deletekeys: bool,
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
    write_files: Option<serde_yaml::Value>,
    runcmd: Option<serde_yaml::Value>,
    bootcmd: Option<serde_yaml::Value>,
    ssh_deletekeys: Option<serde_yaml::Value>,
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
    cfg.extra_keys = raw.rest.keys().cloned().collect();
    Ok(cfg)
}

/// Load and parse `user-data` from a path.
pub fn load_user_data(path: &Path) -> Result<CloudConfig, UserDataError> {
    let text = std::fs::read_to_string(path)?;
    parse_cloud_config(&text)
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
}
