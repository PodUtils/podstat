# Roadmap

The milestones of `podstat`, in order. Open work is recorded in `TODO/`.

## M0: Bootstrap

Create the modular Rust workspace (edition 2024), `podstat-todo` member
crate, versioned schema crate, static musl CI, dependency audit, release
and publish workflows (`crates-io = false`), `pod-manual`, `pod-lab`,
`COORD-161` test-machine scripts, and POSIX installer (`T-001`).

## M1: Dual-clock liveness and stall evaluator

Implement the pure sans-IO state machine evaluating heartbeat silence
(`Silent`) and per-key unacknowledged work age (`Stalled(k)`), RTT-scaled
silence floors, unknown-progress handling, and outside canary verification
(`T-002`).

## M2: Outside prober, multi-vantage check, and alert sinks

Implement `podstat run --config FILE --state FILE --json`, HTTPS and
`podssh` node reachability probing, multi-vantage disagreement reporting,
stateful alerting (email, GitHub issue, webhook) with close on recovery,
and the GitHub Action wrapper for cfb ask `A-X-09` (`T-003`).

## M3: Host telemetry daemon, canary, hostinfo, and CLI

Implement pure-Rust Linux telemetry collectors and structured hostinfo
(`T-004`), noisy-neighbor low-IPC/memory-latency/fsync canary and
`podstat bench` (`T-005`), and the bounded SQLite WAL rollup store,
streaming quantiles, `vnstat` importer, low-footprint daemon,
`vnstat`/`sysstat`-grade CLI, Prometheus/control-socket exporters,
`pod-unit` service install, and unified heartbeat integration (`T-006`).

## M4: Release, hostile-host verification, and real-VPS battle-hardening

Verify static musl binaries in `pod-lab` host profiles, battle-harden on
real fleet VPS hosts and throwaway KVM VMs (1v1g RSS/CPU soak, accelerated
24h/1-year DB size proof, noisy-neighbor and kernel-stall fault injection,
unprivileged runs), run blind QA, and publish `v0.1.0-beta.1` with
`SHA256SUMS`, `SHA256SUMS.sigstore.json`, `release-index.json`, POSIX
installer, and `ghcr.io/podutils/podstat` (`T-007`).
