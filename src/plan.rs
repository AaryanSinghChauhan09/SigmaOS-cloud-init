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
