# SigmaOS-cloud-init — Status, Connections & AI Agent Rules

> **Last Inspected:** 2026-12-25 · **License:** `GPL-3.0-or-later` · **Maturity:** `Scaffold`

## 1. Current Working Status

- **Description:** SigmaOS SigmaOS-cloud-init component
- **Category / Domain:** `system` (Init System & Service Supervision)
- **Primary Language:** `Rust` · **Source Files:** 7 (1989 non-empty LOC) · **Dedicated Test Files:** 1
- **Rust Safety Guard (`#![forbid(unsafe_code)]`):** Yes

## 2. Connections

- **Provides:** `component`
- **Depends On:** None declared

## 3. AI Agent Rules & Competitor Parity

- Read `.agents/skills/sigmaos-cloud-init-maintenance/SKILL.md` before making changes.
- **Comparable Open-Source OS Benchmarks:** Devuan init-freedom, systemd unit/socket activation, OpenRC dependency graphs, runit/s6 lightweight supervision, FreeBSD rc.d.
- Follow SigmaOS engineering standards: no stubs, SigmaOS identity only, single `main` branch, zero hardcoded secrets, AAA + FIRST tests.

<!-- sigmaos-whats-next:begin -->

## What's next

- **Declared maturity:** `Implemented`
- **Next milestone:** Additional datasources (ConfigDrive, OpenNebula), network-config, additional cc_* modules
- **Test evidence:** cargo test --offline: 28 lib + 5 integration tests green; fmt/clippy clean; CLI dry-run verified
- Declared next milestone: Additional datasources (ConfigDrive, OpenNebula), network-config, additional cc_* modules
- Harden edge cases, extend differential tests against the reference behavior, and wire the component into the ISO image / dependent suites.
- Agent entry points: `AGENTS.md` (rules), `STATUS.md` (current state + fleet connections), `COMPONENT.toml` (contract), `wiki/` (full docs).

<!-- sigmaos-whats-next:end -->
