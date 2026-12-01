# Roadmap

The milestones of `podstat`, in order. Open work is recorded in `TODO/`.

## M0: Bootstrap

Create the Rust workspace (edition 2024), `podstat-todo` member crate,
static musl CI, dependency audit, release and publish workflows
(`crates-io = false`), `pod-manual`, `pod-lab`, and POSIX installer
(`T-001`).

## M1: Dual-clock liveness and stall evaluator

Implement the pure state machine evaluating heartbeat silence (`Silent`)
and per-key unacknowledged work age (`Stalled(k)`), RTT-scaled silence
floors, unknown-progress handling, and outside canary verification
(`T-002`).

## M2: Outside prober, multi-vantage check, and alert sinks

Implement `podstat run --config FILE --state FILE --json`, HTTPS and
`podssh` node reachability probing, multi-vantage disagreement reporting,
stateful alerting (email, GitHub issue, webhook) with close on recovery,
and the GitHub Action wrapper for cfb ask `A-X-09` (`T-003`).

## M3: Release and QA

Verify static musl binaries in `pod-lab` host profiles, run blind QA, and
publish the first beta with `SHA256SUMS`, `SHA256SUMS.sigstore.json`,
`release-index.json`, POSIX installer, and `ghcr.io/podutils/podstat`.
