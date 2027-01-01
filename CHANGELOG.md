# Changelog

## Unreleased

### Added
- **`cc_bootconfig` module** — ARM SBC boot parameters and device-tree config:
  - **`rpi` target**: appends `extra_args` to `/boot/cmdline.txt` (deduplicates
    existing tokens) and writes `dtoverlay=` + key=value params to `/boot/config.txt`.
  - **`extlinux` target**: appends `extra_args` and `fdtoverlay=<name>.dtbo` tokens
    to the first `APPEND` line of `/boot/extlinux/extlinux.conf`; creates a
    minimal stub if the file is absent.
  - **`uboot` target**: writes `fdtoverlays=` + `setenv bootargs` stanza to
    `/boot/uEnv.txt`; replaces existing `fdtoverlays=` line in-place.
- `BootconfigEntry` struct exported from lib; parser validates target, rejects
  unknown targets with a clear error message.
- 12 new AAA tests (6 engine + 6 userdata); total: 66 lib + 5 integration.

### Changed

- build-deb.sh: SIGMAOS_DEB_ARCH cross-arch support (arm64/armhf/riscv64) (2027-01-01, `14b0fef`)
- sync skills/ mirror with .agents canonical (2027-01-01, `96088f1`)
- --help/--version exit 0 (GNU convention) (2026-12-30, `8b948a1`)
- normalize payload permissions for lintian (dirs 755, files 644, bin dirs 755) (2026-12-30, `1873bca`)
- normalize copyright to DEP-5 short form (License-Reference) (2026-12-30, `29cde2a`)
- add sigmaos-cloud-init .deb builder for trixie-sigmaos overlay (2026-12-30, `c6c356f`)
- regen supplementary skills — overlay .deb packaging contract (2026-12-30, `d84dc0e`)
