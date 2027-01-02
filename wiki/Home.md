# SigmaOS-cloud-init

First-boot cloud provisioning — NoCloud datasource, cloud-config modules, per-instance semantics

**Status:** Implemented · stability `beta` · rust · GPL-3.0-or-later

## Component Contract

- **Provides:** `cloud-init`, `cloud-config`, `nocloud`, `first-boot-provisioning`, `network-config`, `growpart`, `resizefs`, `ntp-config`, `packages-install`
- **Depends on:** none declared
- **Test evidence:** `cargo test --offline: 47 lib + 5 integration tests green; fmt/clippy clean; CLI dry-run verified; new modules cc_packages/cc_ntp/cc_network_config/cc_growpart/cc_resizefs/cc_final_message covered`
- **Next milestone:** Additional datasources (ConfigDrive, OpenNebula); disk_setup/fs_setup modules; WiFi config via wpa_supplicant

## Modules

- `datasource`
- `engine`
- `plan`
- `runner`
- `userdata`

## Overview

First-boot provisioning engine for SigmaOS — a SigmaOS-native implementation of
the cloud-init NoCloud subset: `#cloud-config` user-data parsing, seed-directory
datasource discovery, per-module action planning, and idempotent apply with
cloud-init-compatible per-instance / per-boot frequency semantics.

- **Category:** System Services
- **Engine:** cloud-init
- **Tier:** 2
- **Language:** Rust
- **Provides:** cloud-init, cloud-config, nocloud, first-boot-provisioning

Part of the [SigmaOS](https://github.com/AaryanSinghChauhan09/SigmaOS)
multi-repository component ecosystem.

## What it does

- **Datasource (`datasource.rs`)** — probes a NoCloud seed directory for
  `user-data`/`meta-data` (with `user-data.txt`, nested, and nocloud-net
  variants), extracts `instance-id`/`local-hostname`, and derives a stable
  seed-hash instance id when meta-data is absent.
- **Parser (`userdata.rs`)** — `#cloud-config` YAML → typed `CloudConfig`:
  `hostname`/`fqdn`/`preserve_hostname`/`manage_etc_hosts`, `locale`,
  `timezone`, `users` (gecos, groups, sudo, ssh keys, lock_passwd),
  `ssh_pwauth`, `ssh_deletekeys`, `package_update`/`package_upgrade`,
  `write_files` (incl. `encoding: b64`), `runcmd`/`bootcmd` (list, string, and
  `cmd:` forms). Unknown keys are ignored for forward compatibility.
- **Plan IR (`plan.rs`)** — `Action` enum (`WriteFile`, `Run`, `SetHostname`,
  `ManageHosts`, `SetLocale`, `SetTimezone`, `RegenerateSshHostKeys`,
  `SetSshPasswordAuth`, `Skipped`) rendered as text or JSON.
- **Runner (`runner.rs`)** — `Runner` trait with `SysRunner` (atomic
  temp+rename writes, octal modes) and `FakeRunner` (in-memory fs + command
  log) so every module is testable without touching the host.
- **Engine (`engine.rs`)** — `cc_*` module pipeline: `cc_bootcmd` (per-boot),
  `cc_set_hostname`, `cc_locale`, `cc_users`, `cc_ssh`, `cc_package_update`,
  `cc_write_files`, `cc_runcmd` (per-instance, marker files under
  `/var/lib/sigmaos-cloud-init/instances/<iid>/`).

## CLI

```sh
sigmaos-cloud-init init <seed-dir> [--apply] [--json] [--state-dir DIR]
```

Dry-run is the default — without `--apply` only the plan is printed.

## Build & Test

```sh
cargo build
cargo test
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
```

## Contract

This component declares its interface in `COMPONENT.toml`:

- `provides` — capabilities other components may depend on
- `depends_on` — component names this component requires

## License

GPL-3.0-or-later — see [LICENSE](../LICENSE).

## See Also

- [SigmaOS](https://github.com/AaryanSinghChauhan09/SigmaOS) — fleet connector & registry
- [SigmaOS-meta](https://github.com/AaryanSinghChauhan09/SigmaOS-meta) — fleet status & agent guide
- [SigmaOS-ISO](https://github.com/AaryanSinghChauhan09/SigmaOS-ISO) — bootable images + installers

## Links

- [Repository](https://github.com/AaryanSinghChauhan09/SigmaOS-cloud-init)
- [README](../README.md) · [AGENTS](../AGENTS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [SigmaOS Fleet Registry](https://github.com/AaryanSinghChauhan09/SigmaOS)
- [SigmaOS Documentation](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki)
