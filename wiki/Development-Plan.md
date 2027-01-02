# SigmaOS-cloud-init — Development Plan

> **Last Updated:** 2027-01-02 · **Domain:** Kernel, Bootloader & Hardware Abstraction · **Maturity:** `Implemented`

## 1. Current State & Contract

- **Description:** First-boot cloud provisioning — NoCloud + ConfigDrive v2 + OpenNebula datasources, cloud-config modules, per-instance semantics; supports OpenStack/Proxmox/QEMU/OpenNebula cloud images and bare-metal VMs
- **Language / Scope:** `Rust` (9 source files, 6068 non-empty LOC, 1 test files)
- **Provides:** `cloud-init`, `cloud-config`, `nocloud`, `configdrive`, `openstack-metadata`, `opennebula-datasource`, `first-boot-provisioning`, `network-config`, `growpart`, `resizefs`, `ntp-config`, `packages-install`, `wifi-config`, `arm-bootconfig`, `rpi-config`, `extlinux-config`, `uboot-config`, `disk-setup`, `fs-setup`, `ssh-key-injection`
- **Depends On:** None declared
- **Test Evidence:** cargo test --offline: 123 lib + 5 integration tests green; fmt/clippy clean; OpenNebula datasource: context.sh parse (double/single/unquoted/escape/comments/invalid-key), unquote_sh, probe (basic/ssh-key/authorized-keys-merge/inline-USERDATA/user-data-file/eth0-static/not-one-context/instance-id-fallback/no-cloud-config/dhcp-false) — 14 new tests; modules: cc_packages/cc_ntp/cc_network_config/cc_growpart/cc_resizefs/cc_final_message/cc_wifi/cc_bootconfig/cc_disk_setup/cc_fs_setup/cc_ssh_inject_keys covered; configdrive: probe/meta_data.json/SSH-keys/fallback-version/instance-id-fallback (9 tests); bootconfig: rpi cmdline.txt+config.txt, extlinux APPEND, uboot uEnv.txt; disk_setup: parted GPT/MBR mklabel+mkpart, overwrite guard; fs_setup: mkfs.ext4/btrfs/xfs/vfat/swap; cc_ssh_inject_keys: datasource SSH key injection into authorized_keys (dedup, invalid-username guard, fallback to 'ubuntu' user, noop on empty keys)

## 2. Open-Source OS Parity Benchmarks

External distributions are referenced strictly as engineering benchmarks; shipped `SigmaOS-cloud-init` code and docs remain 100% SigmaOS-branded (`GPL-3.0-or-later`).

- **Fleet Domain Benchmarks:** Arch/Linux LTS & hardened kernels, FreeBSD/OpenBSD kernel isolation, Redox/seL4 capability microkernel & Tock capsule patterns, systemd-boot/GRUB/Limine.
- **Debian / Stable Baseline:** Debian `linux-image` / `initramfs-tools` / GRUB2 `trixie` packaging & `usrmerge` layout
- **Cross-Distro Inspiration:** Arch `mkinitcpio`/UKI, CachyOS BORE/LTO scheduler tuning, Mint `mintdrivers`, Pop!_OS `kernelstub`/`system76-power`, and Gentoo `dist-kernel`
- **Domain Engineering Rule:** Validate partition UUIDs, kernel cmdlines, and initramfs hooks fail-fast; support swappable boot entries and power/GPU/scheduler profiles.

## 3. Phased Development Roadmap

### Phase 1 — Active Milestone
- OpenNebula: expose OneContext to engine for cc_network_config (ETH0_IP/MASK/GATEWAY/DHCP); configdrive cc_ssh_inject_keys uses ConfigDrive MetaData.ssh_keys

### Phase 2 — Open-Source OS Parity & Hardening
- Verify swappable kernel/bootloader contract in `COMPONENT.toml` and `tools-sigmaos.sh`.
- Add deterministic parser/config validation tests (including malformed boot entries and failure paths).
- Document hardware/QEMU boot verification evidence in `STATUS.md` and `wiki/`.

### Phase 3 — Fleet Integration & Release Readiness
- Keep `COMPONENT.toml` (`provides`/`depends_on`) and `tools-sigmaos.sh` synced with `SigmaOS/COMPONENTS.toml`.
- Maintain AAA + FIRST unit and `tests/` CLI integration tests (including deterministic failure-path tests).
- Sync `STATUS.md`, `CHANGELOG.md`, and `wiki/` to `origin/main` and `<repo>.wiki.git`.

## 4. Verification Gate

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo build
cargo test
```

## 5. See Also

- [Home](Home.md)
- [README](../README.md) · [STATUS](../STATUS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [Future Plan: Linux & BSD Parity](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki/Future-Plan-Linux-and-BSD-Parity)
- [Competitor Parity & Gap Matrix](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki/Competitor-Parity-And-Gap-Matrix)
