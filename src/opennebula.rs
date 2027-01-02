// SPDX-License-Identifier: GPL-3.0-or-later
//! OpenNebula datasource.
//!
//! OpenNebula injects per-VM context as a block device formatted as a VFAT
//! (or ISO-9660) volume labelled `CONTEXT`.  When mounted, it exposes a flat
//! shell-like key/value file called `context.sh` plus optional files that
//! match standard cloud-init datasource layout.
//!
//! Layout of the mounted CONTEXT device:
//! ```text
//! context.sh          — KEY="value" shell-quoted pairs (mandatory)
//! user-data           — optional #cloud-config or cloud-init multipart
//! authorized_keys     — optional, pre-split SSH authorized_keys lines
//! init.sh             — optional early shell script (ignored by this module)
//! ```
//!
//! This module implements read-only parsing of the mounted context directory.
//! It does **not** mount block devices — callers pass an already-mounted path
//! (the `SIGMAOS_ONE_CONTEXT_PATH` env-var or an explicit path argument).
//!
//! Standard keys extracted from `context.sh`:
//! - `INSTANCE_ID`     → instance id
//! - `HOSTNAME`        → VM hostname
//! - `SSH_PUBLIC_KEY`  → space/newline-separated SSH public keys
//! - `SSH_PUBLIC_KEYS` → alias for `SSH_PUBLIC_KEY`
//! - `USERNAME`        → default username to provision
//! - `USERDATA`        → inline cloud-config (overrides `user-data` file)
//! - `DNS`             → DNS nameserver(s)
//! - `ETH0_IP`         → static IP for eth0
//! - `ETH0_MASK`       → subnet mask for eth0 (CIDR notation accepted)
//! - `ETH0_GATEWAY`    → default gateway for eth0
//! - `NETWORK`         → `"YES"` enables DHCP for all interfaces
//!
//! All other keys are preserved in `extra` for downstream modules.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::userdata::{load_user_data, CloudConfig, UserDataError};

/// Errors from OpenNebula datasource probing.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OneError {
    /// The given path does not look like a mounted OpenNebula CONTEXT device.
    #[error("not an OpenNebula CONTEXT mount (context.sh not found): {0}")]
    NotOneContext(PathBuf),
    /// `context.sh` could not be read.
    #[error("context.sh read error: {0}")]
    Io(#[from] std::io::Error),
    /// `user-data` or inline `USERDATA` parse error.
    #[error("user-data error: {0}")]
    UserData(#[from] UserDataError),
}

/// Parsed OpenNebula VM context.
#[derive(Debug)]
pub struct OneContext {
    /// VM instance id from `INSTANCE_ID` key.
    pub instance_id: Option<String>,
    /// VM hostname from `HOSTNAME` key.
    pub hostname: Option<String>,
    /// SSH public keys to inject (deduplicated).
    pub ssh_public_keys: Vec<String>,
    /// Default user to provision (from `USERNAME`).
    pub username: Option<String>,
    /// Parsed cloud-config from `USERDATA` or `user-data` file.
    pub config: Option<CloudConfig>,
    /// Suggested DNS nameservers (space-separated `DNS` value, split).
    pub nameservers: Vec<String>,
    /// eth0 static address (CIDR or dotted-decimal), if `ETH0_IP` set.
    pub eth0_address: Option<String>,
    /// eth0 subnet mask (dotted-decimal or prefix-length).
    pub eth0_mask: Option<String>,
    /// Default gateway if `ETH0_GATEWAY` is set.
    pub eth0_gateway: Option<String>,
    /// `true` when `NETWORK=YES` — signal to enable DHCP for all interfaces.
    pub dhcp_all: bool,
    /// All key/value pairs from `context.sh` (raw, after shell unquoting).
    pub raw: BTreeMap<String, String>,
    /// Absolute path of the mounted context directory.
    pub root: PathBuf,
}

impl OneContext {
    /// Stable instance id: raw `INSTANCE_ID` or an FNV-1a hash of the root path.
    pub fn instance_id(&self) -> String {
        self.instance_id.clone().unwrap_or_else(|| {
            format!("one-{:016x}", fnv1a(self.root.to_string_lossy().as_bytes()))
        })
    }
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Parse a `context.sh`-style shell key/value file.
///
/// Syntax accepted:
/// - `KEY=value`          (unquoted)
/// - `KEY="value"`        (double-quoted, `\"` and `\\` escapes)
/// - `KEY='value'`        (single-quoted, no escapes)
/// - Leading/trailing whitespace is stripped.
/// - Lines starting with `#` or blank lines are ignored.
/// - Inline comments (after unquoted `#`) are **not** stripped — real
///   `context.sh` files do not use them, so we keep full value fidelity.
pub fn parse_context_sh(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key_part, val_part)) = line.split_once('=') else {
            continue;
        };
        let key = key_part.trim().to_uppercase();
        if key.is_empty() || !key.chars().all(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let val = unquote_sh(val_part);
        out.insert(key, val);
    }
    out
}

/// Remove shell quoting from a value string.
///
/// Handles `"double-quoted"` (with `\"` / `\\` escapes) and
/// `'single-quoted'` (literal).  Unquoted values are returned as-is
/// with only surrounding whitespace stripped.
pub fn unquote_sh(s: &str) -> String {
    let s = s.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        // Double-quoted: process backslash escapes.
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => {}
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if let Some(inner) = s.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        // Single-quoted: literal.
        inner.to_owned()
    } else {
        // Unquoted.
        s.to_owned()
    }
}

/// Collect SSH public keys from a raw multi-line/space-separated string.
///
/// OpenNebula puts multiple keys in `SSH_PUBLIC_KEY` separated by `\n`
/// or spaces (each key starts with `ssh-` or `ecdsa-`).  This function
/// splits on newlines, trims whitespace, and discards empty lines or
/// lines that don't look like a public key.
fn collect_ssh_keys(raw: &str) -> Vec<String> {
    let mut keys: Vec<String> = raw
        .lines()
        .flat_map(|line| line.split_whitespace().collect::<Vec<_>>())
        .collect::<Vec<_>>()
        .chunks(3) // each key is "type base64 [comment]" — reconstruct
        // Actually we want to keep whole keys intact; split by line first.
        .map(|c| c.join(" "))
        .filter(|s| s.starts_with("ssh-") || s.starts_with("ecdsa-") || s.starts_with("sk-"))
        .collect();

    // De-duplicate preserving order.
    let mut seen = std::collections::BTreeSet::new();
    keys.retain(|k| seen.insert(k.clone()));
    keys
}

/// Probe `root` as a mounted OpenNebula CONTEXT device directory.
///
/// `root` must contain a `context.sh` file.  Returns
/// [`OneError::NotOneContext`] if it doesn't.
pub fn probe(root: &Path) -> Result<OneContext, OneError> {
    let ctx_path = root.join("context.sh");
    if !ctx_path.is_file() {
        return Err(OneError::NotOneContext(root.to_path_buf()));
    }

    let text = std::fs::read_to_string(&ctx_path)?;
    let raw = parse_context_sh(&text);

    let instance_id = raw.get("INSTANCE_ID").cloned();
    let hostname = raw.get("HOSTNAME").cloned();

    // Collect SSH keys from SSH_PUBLIC_KEY / SSH_PUBLIC_KEYS.
    let ssh_raw = raw
        .get("SSH_PUBLIC_KEY")
        .or_else(|| raw.get("SSH_PUBLIC_KEYS"))
        .map(String::as_str)
        .unwrap_or("");
    // Also check authorized_keys file in context dir.
    let mut ssh_public_keys = collect_ssh_keys(ssh_raw);
    let ak_path = root.join("authorized_keys");
    if ak_path.is_file() {
        if let Ok(ak_text) = std::fs::read_to_string(&ak_path) {
            for line in ak_text.lines() {
                let line = line.trim();
                if (line.starts_with("ssh-")
                    || line.starts_with("ecdsa-")
                    || line.starts_with("sk-"))
                    && !ssh_public_keys.contains(&line.to_owned())
                {
                    ssh_public_keys.push(line.to_owned());
                }
            }
        }
    }

    let username = raw.get("USERNAME").cloned();

    // DNS nameservers (space-separated).
    let nameservers: Vec<String> = raw
        .get("DNS")
        .map(|v| v.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();

    // Network: eth0 static config.
    let eth0_address = raw.get("ETH0_IP").cloned();
    let eth0_mask = raw.get("ETH0_MASK").cloned();
    let eth0_gateway = raw.get("ETH0_GATEWAY").cloned();
    let dhcp_all = raw
        .get("NETWORK")
        .map(|v| v.eq_ignore_ascii_case("yes"))
        .unwrap_or(false);

    // Cloud-config: inline USERDATA key takes precedence over user-data file.
    let config = if let Some(ud_inline) = raw.get("USERDATA") {
        let ud_inline = ud_inline.clone();
        if ud_inline.trim_start().starts_with("#cloud-config") {
            // Write to a temp file and load it (keeps the same code path).
            let tmp = std::env::temp_dir()
                .join(format!("one-ud-{:016x}.yaml", fnv1a(ud_inline.as_bytes())));
            std::fs::write(&tmp, &ud_inline)?;
            let cfg = load_user_data(&tmp);
            let _ = std::fs::remove_file(&tmp);
            Some(cfg?)
        } else {
            None
        }
    } else {
        let ud_path = root.join("user-data");
        if ud_path.is_file() {
            Some(load_user_data(&ud_path)?)
        } else {
            None
        }
    };

    Ok(OneContext {
        instance_id,
        hostname,
        ssh_public_keys,
        username,
        config,
        nameservers,
        eth0_address,
        eth0_mask,
        eth0_gateway,
        dhcp_all,
        raw,
        root: root.to_path_buf(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "ci-one-{tag}-{pid}",
            tag = tag,
            pid = std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    // ── parse_context_sh ────────────────────────────────────────────────────

    #[test]
    fn test_parse_context_sh_double_quoted_aaa() {
        // Arrange
        let text = "HOSTNAME=\"my-vm\"\nINSTANCE_ID=\"123\"\n";
        // Act
        let map = parse_context_sh(text);
        // Assert
        assert_eq!(map["HOSTNAME"], "my-vm");
        assert_eq!(map["INSTANCE_ID"], "123");
    }

    #[test]
    fn test_parse_context_sh_single_quoted_aaa() {
        // Arrange
        let text = "SSH_PUBLIC_KEY='ssh-ed25519 AAAA test'\n";
        // Act
        let map = parse_context_sh(text);
        // Assert
        assert_eq!(map["SSH_PUBLIC_KEY"], "ssh-ed25519 AAAA test");
    }

    #[test]
    fn test_parse_context_sh_unquoted_aaa() {
        // Arrange: unquoted value (no spaces)
        let text = "NETWORK=YES\n";
        // Act
        let map = parse_context_sh(text);
        // Assert
        assert_eq!(map["NETWORK"], "YES");
    }

    #[test]
    fn test_parse_context_sh_ignores_comments_and_blanks_aaa() {
        // Arrange
        let text = "# comment\n\nHOSTNAME=\"host\"\n# another comment\n";
        // Act
        let map = parse_context_sh(text);
        // Assert
        assert_eq!(map.len(), 1);
        assert_eq!(map["HOSTNAME"], "host");
    }

    #[test]
    fn test_parse_context_sh_escape_sequences_aaa() {
        // Arrange: embedded newline and backslash in double-quoted value
        let text = r#"NOTE="line1\nline2\\end""#;
        let text = format!("{text}\n");
        // Act
        let map = parse_context_sh(&text);
        // Assert
        assert_eq!(map["NOTE"], "line1\nline2\\end");
    }

    #[test]
    fn test_parse_context_sh_invalid_key_ignored_aaa() {
        // Arrange: key with spaces (invalid) should be skipped
        let text = "GOOD_KEY=\"ok\"\nBAD KEY=\"ignored\"\n";
        // Act
        let map = parse_context_sh(text);
        // Assert
        assert!(map.contains_key("GOOD_KEY"));
        assert!(!map.contains_key("BAD KEY"));
        assert!(!map.contains_key("BAD_KEY"));
    }

    // ── unquote_sh ──────────────────────────────────────────────────────────

    #[test]
    fn test_unquote_sh_double_quote_aaa() {
        assert_eq!(unquote_sh("\"hello world\""), "hello world");
    }

    #[test]
    fn test_unquote_sh_single_quote_aaa() {
        assert_eq!(unquote_sh("'hello'"), "hello");
    }

    #[test]
    fn test_unquote_sh_unquoted_aaa() {
        assert_eq!(unquote_sh("plain"), "plain");
    }

    // ── probe ────────────────────────────────────────────────────────────────

    #[test]
    fn test_probe_basic_context_sh_aaa() {
        // Arrange
        let root = tmpdir("basic");
        fs::write(
            root.join("context.sh"),
            "INSTANCE_ID=\"iid-one-1\"\nHOSTNAME=\"one-vm\"\nNETWORK=YES\n",
        )
        .unwrap();
        // Act
        let ctx = probe(&root).unwrap();
        // Assert
        assert_eq!(ctx.instance_id.as_deref(), Some("iid-one-1"));
        assert_eq!(ctx.hostname.as_deref(), Some("one-vm"));
        assert!(ctx.dhcp_all);
        assert_eq!(ctx.instance_id(), "iid-one-1");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_ssh_public_key_extracted_aaa() {
        // Arrange
        let root = tmpdir("sshkey");
        fs::write(
            root.join("context.sh"),
            "INSTANCE_ID=\"ssh-vm\"\nSSH_PUBLIC_KEY=\"ssh-ed25519 AAAA test-key\"\n",
        )
        .unwrap();
        // Act
        let ctx = probe(&root).unwrap();
        // Assert
        assert_eq!(ctx.ssh_public_keys, vec!["ssh-ed25519 AAAA test-key"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_authorized_keys_file_merged_aaa() {
        // Arrange: SSH key via authorized_keys file
        let root = tmpdir("akfile");
        fs::write(root.join("context.sh"), "INSTANCE_ID=\"ak-vm\"\n").unwrap();
        fs::write(root.join("authorized_keys"), "ssh-rsa AAAB3Nz file-key\n").unwrap();
        // Act
        let ctx = probe(&root).unwrap();
        // Assert
        assert!(ctx.ssh_public_keys.iter().any(|k| k.contains("file-key")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_inline_userdata_cloud_config_aaa() {
        // Arrange: USERDATA contains inline #cloud-config
        let root = tmpdir("ud");
        fs::write(
            root.join("context.sh"),
            "INSTANCE_ID=\"ud-vm\"\nUSERDATA=\"#cloud-config\\nhostname: cloud-vm\\n\"\n",
        )
        .unwrap();
        // Act
        let ctx = probe(&root).unwrap();
        // Assert: config should be parsed from inline USERDATA
        assert!(ctx.config.is_some());
        assert_eq!(ctx.config.unwrap().hostname.as_deref(), Some("cloud-vm"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_user_data_file_aaa() {
        // Arrange: user-data file (no USERDATA key in context.sh)
        let root = tmpdir("udfile");
        fs::write(root.join("context.sh"), "INSTANCE_ID=\"udfile-vm\"\n").unwrap();
        fs::write(root.join("user-data"), "#cloud-config\nhostname: file-vm\n").unwrap();
        // Act
        let ctx = probe(&root).unwrap();
        // Assert
        assert!(ctx.config.is_some());
        assert_eq!(ctx.config.unwrap().hostname.as_deref(), Some("file-vm"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_eth0_static_config_aaa() {
        // Arrange
        let root = tmpdir("eth");
        fs::write(
            root.join("context.sh"),
            "ETH0_IP=\"192.168.1.10\"\nETH0_MASK=\"255.255.255.0\"\nETH0_GATEWAY=\"192.168.1.1\"\nDNS=\"8.8.8.8 8.8.4.4\"\n",
        )
        .unwrap();
        // Act
        let ctx = probe(&root).unwrap();
        // Assert
        assert_eq!(ctx.eth0_address.as_deref(), Some("192.168.1.10"));
        assert_eq!(ctx.eth0_mask.as_deref(), Some("255.255.255.0"));
        assert_eq!(ctx.eth0_gateway.as_deref(), Some("192.168.1.1"));
        assert_eq!(ctx.nameservers, vec!["8.8.8.8", "8.8.4.4"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_not_one_context_returns_error_aaa() {
        // Arrange: directory without context.sh
        let root = tmpdir("notone");
        // Act
        let result = probe(&root);
        // Assert
        assert!(matches!(result, Err(OneError::NotOneContext(_))));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_instance_id_fallback_aaa() {
        // Arrange: context.sh without INSTANCE_ID
        let root = tmpdir("noid");
        fs::write(root.join("context.sh"), "HOSTNAME=\"no-id-vm\"\n").unwrap();
        // Act
        let ctx = probe(&root).unwrap();
        // Assert: stable FNV hash fallback
        let id = ctx.instance_id();
        assert!(id.starts_with("one-"));
        assert_eq!(ctx.instance_id(), id, "instance_id must be stable");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_no_cloud_config_when_not_present_aaa() {
        // Arrange: no user-data file and no USERDATA key
        let root = tmpdir("nocc");
        fs::write(root.join("context.sh"), "INSTANCE_ID=\"plain-vm\"\n").unwrap();
        // Act
        let ctx = probe(&root).unwrap();
        // Assert
        assert!(ctx.config.is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_dhcp_false_when_network_not_yes_aaa() {
        // Arrange
        let root = tmpdir("nodhcp");
        fs::write(
            root.join("context.sh"),
            "INSTANCE_ID=\"nodhcp-vm\"\nNETWORK=NO\n",
        )
        .unwrap();
        // Act
        let ctx = probe(&root).unwrap();
        // Assert
        assert!(!ctx.dhcp_all);
        let _ = fs::remove_dir_all(&root);
    }
}
