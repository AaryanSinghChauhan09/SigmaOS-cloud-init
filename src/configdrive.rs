// SPDX-License-Identifier: GPL-3.0-or-later
//! ConfigDrive v2 datasource.
//!
//! The OpenStack ConfigDrive format (v2) stores instance metadata under a
//! block device (or loop-mounted ISO) with the directory layout:
//!
//! ```text
//! openstack/
//!   latest/
//!     meta_data.json       — instance-id, hostname, SSH keys
//!     user_data            — optional #cloud-config or script
//!     vendor_data.json     — optional operator-injected config
//!   2012-08-10/            — legacy version directory (same layout)
//! ec2/                     — optional EC2-compatible metadata
//!   latest/
//!     meta-data.json
//! ```
//!
//! This module implements read-only parsing of the `openstack/latest/`
//! tree. It does **not** mount block devices — callers pass a mounted
//! path (see the `SIGMAOS_CONFIGDRIVE_PATH` env-var or an explicit path).
//! Missing optional files are silently skipped.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::userdata::{load_user_data, CloudConfig, UserDataError};

/// Errors from ConfigDrive probing.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigDriveError {
    /// The given path is not a mounted ConfigDrive root.
    #[error("not a ConfigDrive root (expected openstack/latest/meta_data.json): {0}")]
    NotConfigDrive(PathBuf),
    /// meta_data.json could not be read.
    #[error("meta_data.json read error: {0}")]
    Io(#[from] std::io::Error),
    /// meta_data.json JSON parse error.
    #[error("meta_data.json parse error: {0}")]
    Json(String),
    /// user_data parse error.
    #[error("user_data error: {0}")]
    UserData(#[from] UserDataError),
}

/// An SSH public-key record from `meta_data.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshKey {
    /// Key name (e.g. `"default"`).
    pub name: String,
    /// The raw public key string.
    pub public_key: String,
}

/// Parsed OpenStack `meta_data.json`.
#[derive(Debug, Default, Clone)]
pub struct MetaData {
    /// Instance UUID.
    pub instance_id: Option<String>,
    /// Hostname set by the cloud.
    pub hostname: Option<String>,
    /// SSH public keys to inject into the instance.
    pub ssh_keys: Vec<SshKey>,
    /// All other top-level key/value pairs (string-typed only).
    pub extra: BTreeMap<String, String>,
}

/// A probed ConfigDrive v2 datasource.
#[derive(Debug)]
pub struct ConfigDrive {
    /// Parsed meta_data.json.
    pub meta: MetaData,
    /// Parsed cloud-config from user_data (if present and parseable).
    pub config: Option<CloudConfig>,
    /// Absolute path of the mounted ConfigDrive root.
    pub root: PathBuf,
}

impl ConfigDrive {
    /// Returns the effective instance id (meta `instance_id` or a fallback).
    pub fn instance_id(&self) -> String {
        self.meta
            .instance_id
            .clone()
            .unwrap_or_else(|| format!("cd-{:016x}", fnv1a(self.root.to_string_lossy().as_bytes())))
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

/// Probe `root` as an OpenStack ConfigDrive v2 root.
///
/// Tries `openstack/latest/` first, then `openstack/2012-08-10/` as a
/// fallback.  Returns [`ConfigDriveError::NotConfigDrive`] if neither
/// directory contains a `meta_data.json`.
pub fn probe(root: &Path) -> Result<ConfigDrive, ConfigDriveError> {
    let versions = ["latest", "2012-08-10", "2013-04-04"];
    let mut meta_path: Option<PathBuf> = None;
    let mut ud_path: Option<PathBuf> = None;

    for ver in &versions {
        let base = root.join("openstack").join(ver);
        let candidate = base.join("meta_data.json");
        if candidate.is_file() {
            meta_path = Some(candidate);
            let ud = base.join("user_data");
            if ud.is_file() {
                ud_path = Some(ud);
            }
            break;
        }
    }

    let meta_path =
        meta_path.ok_or_else(|| ConfigDriveError::NotConfigDrive(root.to_path_buf()))?;

    let json_text = std::fs::read_to_string(&meta_path)?;
    let meta = parse_meta_data_json(&json_text)?;

    let config = match ud_path {
        Some(ref p) => Some(load_user_data(p)?),
        None => None,
    };

    Ok(ConfigDrive {
        meta,
        config,
        root: root.to_path_buf(),
    })
}

/// Parse OpenStack `meta_data.json`.
///
/// Only the fields SigmaOS uses are extracted; everything else is stored
/// in `extra` as raw strings (only top-level string values).
///
/// The format is a JSON object. We implement a minimal hand-rolled parser
/// (no external JSON crate) that extracts the fields we care about.
pub fn parse_meta_data_json(text: &str) -> Result<MetaData, ConfigDriveError> {
    let text = text.trim();
    if !text.starts_with('{') {
        return Err(ConfigDriveError::Json("expected JSON object".into()));
    }

    let mut meta = MetaData::default();

    // Extract top-level string fields by simple pattern matching.
    // We look for `"key": "value"` and `"key": { nested }` for known keys.

    // Helper: extract a string value for a key: `"key":\s*"value"`.
    fn extract_str(text: &str, key: &str) -> Option<String> {
        let needle = format!("\"{}\"", key);
        let pos = text.find(&needle)?;
        let after = text[pos + needle.len()..].trim_start();
        let after = after.strip_prefix(':')?.trim_start();
        if let Some(rest) = after.strip_prefix('"') {
            let end = find_json_string_end(rest)?;
            Some(unescape_json(&rest[..end]))
        } else {
            None
        }
    }

    // Find end of a JSON string (after opening `"`), respecting `\"` escapes.
    fn find_json_string_end(s: &str) -> Option<usize> {
        let mut chars = s.char_indices();
        while let Some((i, c)) = chars.next() {
            if c == '\\' {
                chars.next(); // skip escaped char
            } else if c == '"' {
                return Some(i);
            }
        }
        None
    }

    // Basic JSON string unescaping (handles \", \\, \n, \t, \r).
    fn unescape_json(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('/') => out.push('/'),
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
    }

    meta.instance_id = extract_str(text, "uuid")
        .or_else(|| extract_str(text, "instance_id"))
        .or_else(|| extract_str(text, "instance-id"));
    meta.hostname = extract_str(text, "hostname")
        .or_else(|| extract_str(text, "local_hostname"))
        .or_else(|| extract_str(text, "local-hostname"));

    // Extract SSH keys from `"public_keys": { "name": "ssh-rsa ..." }`.
    // We find the public_keys object and parse its inner key/value pairs.
    let pk_needle = "\"public_keys\"";
    if let Some(pos) = text.find(pk_needle) {
        let after = text[pos + pk_needle.len()..].trim_start();
        if let Some(rest) = after.strip_prefix(':').map(str::trim_start) {
            if let Some(rest) = rest.strip_prefix('{') {
                // Find the closing `}` — simplified: not nested.
                if let Some(end) = rest.find('}') {
                    let inner = &rest[..end];
                    // Parse `"name": "key-data"` pairs.
                    let mut s = inner;
                    while let Some(key_start) = s.find('"') {
                        s = &s[key_start + 1..];
                        if let Some(key_end) = find_json_string_end(s) {
                            let key_name = unescape_json(&s[..key_end]);
                            s = &s[key_end + 1..];
                            let colon = s.trim_start();
                            if let Some(rest2) = colon.strip_prefix(':') {
                                let rest2 = rest2.trim_start();
                                if let Some(val_rest) = rest2.strip_prefix('"') {
                                    if let Some(val_end) = find_json_string_end(val_rest) {
                                        let val = unescape_json(&val_rest[..val_end]);
                                        meta.ssh_keys.push(SshKey {
                                            name: key_name,
                                            public_key: val,
                                        });
                                        s = &val_rest[val_end + 1..];
                                        continue;
                                    }
                                }
                                s = rest2;
                            } else {
                                s = colon;
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
        }
    }

    // Collect extra top-level string values (skip known keys).
    let known = [
        "uuid",
        "instance_id",
        "instance-id",
        "hostname",
        "local_hostname",
        "local-hostname",
        "public_keys",
    ];
    // Iterate over `"key": "value"` pairs in the top-level object.
    let mut s = text.trim_start_matches('{');
    while let Some(ks) = s.find('"') {
        s = &s[ks + 1..];
        let Some(ke) = find_json_string_end(s) else {
            break;
        };
        let key = unescape_json(&s[..ke]);
        s = &s[ke + 1..];
        let rest = s.trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            break;
        };
        let rest = rest.trim_start();
        if let Some(val_rest) = rest.strip_prefix('"') {
            let Some(ve) = find_json_string_end(val_rest) else {
                s = val_rest;
                continue;
            };
            let val = unescape_json(&val_rest[..ve]);
            s = &val_rest[ve + 1..];
            if !known.contains(&key.as_str()) {
                meta.extra.insert(key, val);
            }
        } else {
            // Skip non-string values (objects, arrays, numbers).
            s = rest;
        }
    }

    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ci-cd-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_latest(root: &Path, meta: &str, ud: Option<&str>) {
        let base = root.join("openstack/latest");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("meta_data.json"), meta).unwrap();
        if let Some(u) = ud {
            fs::write(base.join("user_data"), u).unwrap();
        }
    }

    #[test]
    fn test_parse_meta_data_json_basic_aaa() {
        // Arrange
        let json = r#"{
            "uuid": "abc-123",
            "hostname": "test-vm",
            "public_keys": {
                "default": "ssh-rsa AAAAB3N..."
            }
        }"#;
        // Act
        let meta = parse_meta_data_json(json).unwrap();
        // Assert
        assert_eq!(meta.instance_id.as_deref(), Some("abc-123"));
        assert_eq!(meta.hostname.as_deref(), Some("test-vm"));
        assert_eq!(meta.ssh_keys.len(), 1);
        assert_eq!(meta.ssh_keys[0].name, "default");
        assert!(meta.ssh_keys[0].public_key.starts_with("ssh-rsa"));
    }

    #[test]
    fn test_parse_meta_data_json_no_keys_aaa() {
        // Arrange: minimal meta_data.json (no SSH keys, no hostname)
        let json = r#"{"uuid": "xyz-999"}"#;
        // Act
        let meta = parse_meta_data_json(json).unwrap();
        // Assert
        assert_eq!(meta.instance_id.as_deref(), Some("xyz-999"));
        assert!(meta.hostname.is_none());
        assert!(meta.ssh_keys.is_empty());
    }

    #[test]
    fn test_parse_meta_data_json_extra_fields_aaa() {
        // Arrange: extra string field should end up in `extra`
        let json = r#"{"uuid": "u1", "hostname": "h1", "az": "eu-west-1"}"#;
        // Act
        let meta = parse_meta_data_json(json).unwrap();
        // Assert
        assert_eq!(meta.extra.get("az").map(|s| s.as_str()), Some("eu-west-1"));
    }

    #[test]
    fn test_parse_meta_data_json_invalid_aaa() {
        // Arrange: not a JSON object
        let json = "not-json";
        // Act
        let result = parse_meta_data_json(json);
        // Assert
        assert!(result.is_err());
    }

    #[test]
    fn test_probe_finds_latest_aaa() {
        // Arrange: minimal ConfigDrive v2 tree
        let root = tmpdir("a");
        write_latest(
            &root,
            r#"{"uuid": "iid-aaa", "hostname": "cloud-vm"}"#,
            Some("#cloud-config\nhostname: cloud-vm\n"),
        );
        // Act
        let cd = probe(&root).unwrap();
        // Assert
        assert_eq!(cd.meta.instance_id.as_deref(), Some("iid-aaa"));
        assert_eq!(cd.meta.hostname.as_deref(), Some("cloud-vm"));
        assert!(cd.config.is_some());
        assert_eq!(cd.instance_id(), "iid-aaa");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_no_user_data_ok_aaa() {
        // Arrange: meta_data.json only, no user_data
        let root = tmpdir("b");
        write_latest(&root, r#"{"uuid": "iid-bbb"}"#, None);
        // Act
        let cd = probe(&root).unwrap();
        // Assert
        assert!(cd.config.is_none());
        assert_eq!(cd.meta.instance_id.as_deref(), Some("iid-bbb"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_not_configdrive_returns_error_aaa() {
        // Arrange: directory with no openstack/ structure
        let root = tmpdir("c");
        // Act
        let result = probe(&root);
        // Assert
        assert!(matches!(result, Err(ConfigDriveError::NotConfigDrive(_))));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_probe_fallback_version_aaa() {
        // Arrange: legacy 2012-08-10 version dir, no latest/
        let root = tmpdir("d");
        let legacy = root.join("openstack/2012-08-10");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(
            legacy.join("meta_data.json"),
            r#"{"uuid": "legacy-id", "hostname": "legacy-vm"}"#,
        )
        .unwrap();
        // Act
        let cd = probe(&root).unwrap();
        // Assert
        assert_eq!(cd.meta.instance_id.as_deref(), Some("legacy-id"));
        assert_eq!(cd.meta.hostname.as_deref(), Some("legacy-vm"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_instance_id_fallback_aaa() {
        // Arrange: no uuid in meta_data
        let root = tmpdir("e");
        write_latest(&root, r#"{"hostname": "no-id-vm"}"#, None);
        // Act
        let cd = probe(&root).unwrap();
        // Assert: fallback id is stable FNV hash
        let id = cd.instance_id();
        assert!(id.starts_with("cd-"));
        // Calling again gives same value
        assert_eq!(cd.instance_id(), id);
        let _ = fs::remove_dir_all(&root);
    }
}
