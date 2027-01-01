//! Datasource discovery — NoCloud seed directory.
//!
//! Mirrors cloud-init's `DataSourceNoCloud`: user-data/meta-data are read from
//! a seed directory (kernel cmdline `ds=nocloud;s=/path`, config, or the
//! default `/var/lib/cloud/seed/nocloud`).

use crate::userdata::{load_user_data, CloudConfig, UserDataError};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Errors raised while probing a datasource.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DataSourceError {
    /// No user-data file was found.
    #[error("no user-data found in datasource")]
    NoUserData,
    /// The seed path does not exist or is not a directory.
    #[error("datasource path is not a directory: {0}")]
    NotADirectory(PathBuf),
    /// user-data parse/read failure.
    #[error("user-data error: {0}")]
    UserData(#[from] UserDataError),
    /// meta-data could not be read.
    #[error("meta-data read error: {0}")]
    Io(#[from] std::io::Error),
}

/// Candidate user-data file names, in precedence order (NoCloud semantics).
const USER_DATA_NAMES: &[&str] = &[
    "user-data",
    "user-data.txt",
    "meta-data/user-data",
    "nocloud-net/user-data",
];

/// Candidate meta-data file names.
const META_DATA_NAMES: &[&str] = &[
    "meta-data",
    "meta-data.yaml",
    "meta-data.txt",
    "meta-data/meta-data.yaml",
];

/// A located datasource: parsed user-data plus raw meta-data key/values.
#[derive(Debug)]
pub struct DataSource {
    /// Parsed cloud-config.
    pub config: CloudConfig,
    /// `meta-data` instance id (`instance-id`), if present.
    pub instance_id: Option<String>,
    /// Local hostname hint from meta-data (`local-hostname`).
    pub local_hostname: Option<String>,
    /// Seed directory the data came from.
    pub seed_dir: PathBuf,
    /// All meta-data keys found (for `--json` reporting).
    pub meta: BTreeMap<String, String>,
    /// SSH public keys to inject into the default user's `authorized_keys`
    /// at first boot.  Sourced from NoCloud `public-keys` or ConfigDrive
    /// `meta_data.json`'s `public_keys` map.
    pub ssh_public_keys: Vec<String>,
}

fn first_existing(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    names.iter().map(|n| dir.join(n)).find(|p| p.is_file())
}

/// Parse simple `key: value` meta-data (NoCloud meta-data is YAML; we accept
/// the flat key/value subset cloud-init instances actually emit).
pub fn parse_meta_data(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            map.insert(
                k.trim().to_string(),
                v.trim().trim_matches('"').trim_matches('\'').to_string(),
            );
        }
    }
    map
}

/// Probe `dir` as a NoCloud seed and load user-data + meta-data.
pub fn probe(dir: &Path) -> Result<DataSource, DataSourceError> {
    if !dir.is_dir() {
        return Err(DataSourceError::NotADirectory(dir.to_path_buf()));
    }
    let ud_path = first_existing(dir, USER_DATA_NAMES).ok_or(DataSourceError::NoUserData)?;
    let config = load_user_data(&ud_path)?;

    let mut meta = BTreeMap::new();
    if let Some(md_path) = first_existing(dir, META_DATA_NAMES) {
        if let Ok(text) = std::fs::read_to_string(&md_path) {
            meta = parse_meta_data(&text);
        }
    }
    let instance_id = meta.get("instance-id").cloned();
    let local_hostname = meta.get("local-hostname").cloned();

    // NoCloud meta-data may carry SSH public keys as `public-keys: ssh-rsa ...`
    // (single value) or multiline `public-keys:\n  - ssh-rsa ...` entries.
    // We capture any value whose key starts with "public-keys".
    let ssh_public_keys: Vec<String> = meta
        .iter()
        .filter(|(k, _)| k.starts_with("public-keys") || k.starts_with("authorized-keys"))
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty() && (v.starts_with("ssh-") || v.starts_with("ecdsa-")))
        .collect();

    Ok(DataSource {
        config,
        instance_id,
        local_hostname,
        seed_dir: dir.to_path_buf(),
        meta,
        ssh_public_keys,
    })
}

/// Resolve the effective instance id used for per-instance semantics:
/// meta-data `instance-id`, else a hash of the seed dir path.
pub fn instance_id(ds: &DataSource) -> String {
    ds.instance_id.clone().unwrap_or_else(|| {
        // Stable fallback: FNV-1a of the seed path.
        let mut h: u64 = 0xcbf29ce484222325;
        for b in ds.seed_dir.to_string_lossy().as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        format!("seed-{h:016x}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ci-ds-{}-{}", std::process::id(), tag));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finds_user_data_and_meta() {
        // Arrange
        let d = tmpdir("basic");
        fs::write(d.join("user-data"), "#cloud-config\nhostname: vm1\n").unwrap();
        fs::write(
            d.join("meta-data"),
            "instance-id: iid-123\nlocal-hostname: vm1\n",
        )
        .unwrap();
        // Act
        let ds = probe(&d).unwrap();
        // Assert
        assert_eq!(ds.config.hostname.as_deref(), Some("vm1"));
        assert_eq!(ds.instance_id.as_deref(), Some("iid-123"));
        assert_eq!(instance_id(&ds), "iid-123");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn errors_without_user_data() {
        // Arrange
        let d = tmpdir("empty");
        // Act
        let res = probe(&d);
        // Assert
        assert!(matches!(res, Err(DataSourceError::NoUserData)));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn instance_id_falls_back_to_seed_hash() {
        // Arrange
        let d = tmpdir("noid");
        fs::write(d.join("user-data"), "#cloud-config\n").unwrap();
        // Act
        let ds = probe(&d).unwrap();
        // Assert
        assert!(instance_id(&ds).starts_with("seed-"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn datasource_captures_public_keys_from_meta_data_aaa() {
        // Arrange: meta-data with public-keys entry
        let d = tmpdir("sshkeys");
        fs::write(d.join("user-data"), "#cloud-config\nhostname: vm\n").unwrap();
        fs::write(
            d.join("meta-data"),
            "instance-id: iid-ssh\npublic-keys: ssh-ed25519 AAAA test-meta-key\n",
        )
        .unwrap();
        // Act
        let ds = probe(&d).unwrap();
        // Assert
        assert_eq!(ds.ssh_public_keys, vec!["ssh-ed25519 AAAA test-meta-key"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn datasource_no_ssh_keys_when_meta_absent_aaa() {
        // Arrange: meta-data without public-keys
        let d = tmpdir("nosshkeys");
        fs::write(d.join("user-data"), "#cloud-config\nhostname: vm\n").unwrap();
        fs::write(d.join("meta-data"), "instance-id: iid-nk\n").unwrap();
        // Act
        let ds = probe(&d).unwrap();
        // Assert
        assert!(ds.ssh_public_keys.is_empty());
        let _ = fs::remove_dir_all(&d);
    }
}
