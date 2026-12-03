Repository bootstrap, workspace scaffolding, CI gates, manual, lab, and
installer tasks for `podstat`.

# T-001: Bootstrap podstat workspace, static musl CI, release workflows, manual, lab, and installer

**Source:** Skeleton setup (2026-12-01)
**Category:** chore
**Milestone:** M0
**Priority:** P1
**Effort:** M
**Status:** done

## Problem

`podstat` needs a modular Cargo workspace, a `podstat-todo` CLI wrapper,
a static musl CI workflow, `cargo deny` checks, release and dedicated
publish workflows (`crates-io = false`), a `pod-manual` command model,
`pod-lab` profile checks, and a POSIX installer built on
`PodUtils/podcrates`.

## Premise

* Read: `AGENTS.md`, `docs/decisions.md`, and `PodUtils/podcrates` at
  `v0.87.0` (`59a87c93e40e61e7764b585f416639f4a27ff490`).
* `PodUtils/podcrates` provides `pod-todo`, `pod-core`, `pod-manual`,
  `pod-lab`, `pod-release`, `pod-unit`, `pod-control`, `pod-hostprobe`,
  `PodUtils/podcrates:scripts/check-static.sh`, and the POSIX installer
  core.
* Not measured: binary size and musl cross-build duration.

## Approach

Create a modular, pluggable Rust workspace (edition 2024,
rust-toolchain.toml, rustfmt.toml, deny.toml) with member crates
podstat-todo, podstat-schema, podstat-core, podstat-sysinfo,
podstat-bench, podstat-store, podstat-probe, and podstat. Pin all
`PodUtils/podcrates` dependencies to git tag `v0.87.0`. Wire `podstat`
to `pod-manual` and `pod-core`. Add CI workflows for fmt, clippy, tests,
file-size checks, static musl checks (`x86_64` and `aarch64`),
`cargo deny`, release (`SHA256SUMS`, `SHA256SUMS.sigstore.json`,
`release-index.json`, `ghcr.io/podutils/podstat`, POSIX installer), and
dedicated publish with `crates-io = false`.

## Prove

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo todo check
```

## Done

2026-12-03. Created the modular Rust 2024 workspace (`podstat-schema`, `podstat-core`, `podstat-sysinfo`, `podstat-bench`, `podstat-store`, `podstat-probe`, `podstat`, `podstat-todo`), pinned `PodUtils/podcrates` `v0.87.0`, added `pod-manual` checks, `deny.toml`, static musl CI (`gate.yml`, `deny.yml`, `release.yml`, `publish.yml`), `action.yml`, and POSIX installer (`scripts/install/podstat.sh`). Verified `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings`, `cargo test --locked --workspace --all-features`, `cargo todo check`, `cargo deny --locked check`, `scripts/check-size.py`, `mandoc`/`groff` manpage lint, and static `x86_64`/`aarch64` musl release builds (`check-static.sh` passed).
