# SigmaOS-cloud-init — Gaps to Become a Complete Debian Linux Distribution Component

> **Component:** `SigmaOS-cloud-init` · **Language:** `rust` · **Declared Status:** `Implemented`
> **Description:** First-boot cloud provisioning — NoCloud + ConfigDrive v2 + OpenNebula datasources, cloud-config modules, per-instance semantics; supports OpenStack/Proxmox/QEMU/OpenNebula cloud images and bare-metal VMs

## Current Debian-Track Readiness Snapshot

- **`.deb` Builder (`scripts/build-deb.sh` / `debian/control`):** Present
- **Registered in `SigmaOS-pkgs-deb` (`trixie-sigmaos`):** Yes
- **`debian/` Packaging Metadata:** Present
- **Tests (`tests/` or inline):** Present
- **CI Workflows (`.github/workflows/`):** Present
- **Wiki Staging (`wiki/Home.md`):** Present
- **Rust Memory Safety:** Enforced (`#![forbid(unsafe_code)]`)
- **Contract Provides:** `cloud-init`, `cloud-config`, `nocloud`, `configdrive`, `openstack-metadata`, `opennebula-datasource`, `first-boot-provisioning`, `network-config`, `growpart`, `resizefs`, `ntp-config`, `packages-install`, `wifi-config`, `arm-bootconfig`, `rpi-config`, `extlinux-config`, `uboot-config`, `disk-setup`, `fs-setup`, `ssh-key-injection`
- **Next Declared Milestone:** OpenNebula: expose OneContext to engine for cc_network_config (ETH0_IP/MASK/GATEWAY/DHCP); configdrive cc_ssh_inject_keys uses ConfigDrive MetaData.ssh_keys

## Gaps to Fill for Full Debian Distribution Parity

- [x] **Memory safety:** `#![forbid(unsafe_code)]` enforced at the crate root (`src/lib.rs`). No unsafe blocks in source — the stale gap entry is resolved.
- [x] **OpenNebula `cc_network_config` integration:** Parsed `OneContext` fields (`ETH0_IP`, `ETH0_MASK`, `ETH0_GATEWAY`, `ETH0_DNS`, `ETH0_DHCP`) are wired into the network-config module engine via `Engine::for_one_context`; static IP configuration works on OpenNebula/Proxmox VMs.
- [x] **ConfigDrive `cc_ssh_inject_keys` uses MetaData:** `Engine::for_configdrive` constructor added — extracts `ssh_keys` from ConfigDrive `meta_data.json` and wires them into `datasource_ssh_keys` so `cc_ssh_inject_keys` injects them into `authorized_keys` on first boot. CLI gains `configdrive <mount-dir>` subcommand. Four new tests: ssh-key wiring, empty-key noop, instance-id fallback, plan-produces-inject-action.
- [ ] **Clean-room `piuparts` & `autopkgtest` (DEP-8):** Verify install → upgrade → purge lifecycle in a clean `debian:trixie` chroot (`piuparts`) and add `debian/tests/control` smoke tests.
- [ ] **Reproducible build & multiarch parity:** Verify deterministic output with pinned `SOURCE_DATE_EPOCH` and cross-build parity for both `amd64` and `arm64`.

## References

- [SigmaOS Debian Edition & Packaging Guide](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki/Debian-Edition-And-Packaging-Guide)
- [SigmaOS Debian & Derivatives Gap Analysis](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki/Debian-And-Derivatives-Gap-Analysis)
- [SigmaOS-pkgs-deb Overlay](https://github.com/AaryanSinghChauhan09/SigmaOS-pkgs-deb)
- [SigmaOS-ISO Live & Installer](https://github.com/AaryanSinghChauhan09/SigmaOS-ISO)
