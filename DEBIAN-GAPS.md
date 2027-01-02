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

- [ ] **Eliminate `unsafe` FFI/raw-pointer usage:** Refactor `unsafe` blocks in `src/` to safe `std`/`rustix`/`nix` abstractions and enforce `#![forbid(unsafe_code)]` at crate roots.
- [ ] **Clean-room `piuparts` & `autopkgtest` (DEP-8):** Verify install -> upgrade -> purge lifecycle in a clean `debian:trixie` chroot (`piuparts`) and add `debian/tests/control` smoke tests.
- [ ] **Reproducible build & multiarch parity:** Verify deterministic output with pinned `SOURCE_DATE_EPOCH` and cross-build parity for both `amd64` and `arm64`.

## References

- [SigmaOS Debian Edition & Packaging Guide](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki/Debian-Edition-And-Packaging-Guide)
- [SigmaOS Debian & Derivatives Gap Analysis](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki/Debian-And-Derivatives-Gap-Analysis)
- [SigmaOS-pkgs-deb Overlay](https://github.com/AaryanSinghChauhan09/SigmaOS-pkgs-deb)
- [SigmaOS-ISO Live & Installer](https://github.com/AaryanSinghChauhan09/SigmaOS-ISO)
