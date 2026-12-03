Dual-clock liveness/stall evaluation, outside probing, multi-vantage
agreement, and alert delivery entries for `podstat`.

# T-002: Dual-clock node state evaluator for heartbeat silence and stalled progress age (GitHub #1)

**Source:** GitHub #1
**Category:** feature
**Milestone:** M1
**Priority:** P2
**Effort:** M
**Status:** done

## Problem

A node whose heartbeat task stays alive while its log shipper, snapshot
uploader, or command pipeline stalls looks healthy to a prober that checks
heartbeat intervals alone. `podstat` must separate liveness from forward
progress so operators receive distinct alerts with independent thresholds.

GitHub #1 (restated from `sqlpxc/airhand` at `3c5f86326a6624446e0170823265c398d560d6f6`, MIT) defines the model:

* Heartbeat payload carries `node`, `seq`, `sent_at`, and an optional
  monotonic `progress` map (seconds since oldest unacknowledged item, or
  0 when idle) such as `logs_oldest_unacked_s`,
  `snapshot_oldest_unacked_s`, and `commands_oldest_unacked_s`.
* Evaluate two independent conditions per node:
  * `silent = now - last_heartbeat_seen > dead_after(rtt_floor,
    heartbeat_interval)`, where `dead_after` is `max(1 s, 4 * rtt,
    interval_mult * heartbeat_interval)`.
  * `stalled = progress[k] > threshold[k]` for each configured key `k`.
* Produce distinct states: `Silent` (takes precedence), `Stalled(k)`, or
  `Ok`, plus an explicit `progress_unknown` marker when a node sends no
  `progress` map.
* Support an outside canary check that ships a known record id and checks
  the sink directly without trusting agent self-reports.

## Premise

* Read: `GitHub #1` (dual-clock design note and acceptance criteria).
* Unverified: exact overhead of maintaining oldest-unacked ages in
  `podlog`, `podsnap`, and `podrepl` (all skeleton repositories).

## Approach

Implement a pure sans-IO evaluator crate/module with deterministic clock
injection and table-driven tests verifying every acceptance criterion:

1. Arriving heartbeats with `logs_oldest_unacked_s` above threshold yield
   `Stalled(logs)`, never `Ok`.
2. Missing heartbeats past `dead_after` yield `Silent` regardless of last
   progress values.
3. Progress returning to 0 transitions back to `Ok` on the next
   heartbeat.
4. `dead_after` computes `max(1 s, 4 * rtt)` floored by the configured
   heartbeat interval multiple (20 ms RTT gives at least 1 s, 500 ms RTT
   gives at least 2 s, and never below `interval_mult * heartbeat_interval`).
5. Heartbeats without a `progress` map evaluate silence only and report
   progress as unknown.
6. Outside canary verifier trait with loopback test stand-in.

## Prove

```sh
cargo test --workspace --all-features -- dual_clock
```

## Start condition

`T-001` is done.

## Done

2026-12-03. Implemented sans-IO dual-clock evaluator (`crates/podstat-core/src/dual_clock.rs`) with RTT-scaled `dead_after` floored by `interval_mult * heartbeat_interval`, `Silent` > `Stalled(k)` > `Ok` precedence, `progress_unknown` handling, never-pinged checks, and `CanaryVerifier`. Verified with `cargo test --locked --workspace --all-features -- dual_clock` (all tests passed).

# T-003: Outside HTTPS and node prober, heartbeat monitor, and alert sinks for cfb A-X-09 (GitHub #2)

**Source:** GitHub #2
**Category:** feature
**Milestone:** M2
**Priority:** P2
**Effort:** L
**Status:** done

## Problem

Under cfb ask `A-X-09` (CFB-072 and CFB-080, moved from
`PodUtils/podcrates#35` and renamed from `podwatch` to `podstat` on
2026-11-12), operators need an external watchdog and heartbeat prober
running outside Cloudflare from two or more places (such as scheduled
GitHub Actions and external servers).

Required capabilities and acceptance from `GitHub #2`:

* CLI: `podstat run --config FILE --state FILE --json`, plus a GitHub
  Action wrapper.
* Probe targets: HTTPS endpoints (via `pod-tls` and `pod-proxy`) and node
  reachability through `podssh`.
* Heartbeat and never-pinged check: a missed heartbeat fires within 2
  periods; never-pinged targets alert cleanly.
* Stateful deduplication: persist probe/alert state in `--state FILE` so
  a probe failing 3 consecutive times opens one alert (email, GitHub
  issue, or webhook) and closes it automatically on recovery.
* Multi-vantage agreement: when two or more runners disagree on a target,
  report the disagreement explicitly.

## Premise

* Read: `GitHub #2` (cfb ask `A-X-09`, P2, with 2026-11-12 rename
  correction `podstat run`) and `GitHub #1` (dual-clock model).
* Under the owner ruling "Test accounts" (2026-11-09), CI uses offline
  loopback stand-ins (`pod-testkit`), never live Cloudflare or GitHub
  secrets.

## Approach

1. Define versioned TOML config and JSON state schemas covering HTTPS
   targets, `podssh` reachability targets, heartbeat expectations,
   dual-clock stall thresholds (`T-002`), vantage metadata, and alert
   sinks (webhook, GitHub issue API, SMTP/email).
2. Implement probe runners using `PodUtils/podcrates` (`pod-tls`,
   `pod-proxy`, `pod-dns`, `pod-time`) with strict timeouts and fail-safe
   error classification.
3. Implement consecutive-failure hysteresis (open after N=3 failures,
   close on recovery), missed-heartbeat detection within 2 periods,
   never-pinged detection, and multi-vantage disagreement detection.
4. Provide `podstat run --config FILE --state FILE --json` and a minimal
   composite GitHub Action wrapper with pinned versions.
5. Prove every acceptance criterion against loopback HTTP, fake GitHub
   API, fake webhook, and synthetic multi-vantage state inputs.

## Prove

```sh
cargo test --workspace --all-features -- prober
```

## Start condition

`T-002` is done.

## Done

2026-12-03. Implemented `podstat-probe` (`crates/podstat-probe/src/`) with concurrent HTTPS (`pod-tls`, `pod-proxy`, `pod-dns`) and `podssh` probers, restart-safe heartbeat ingestion, multi-vantage disagreement detection, persisted `AlertEngine` hysteresis (`open_after_failures = 3`, `close_after_ok`), webhook/GitHub issue/pure-Rust SMTP alert sinks, state lockfile, `podstat run --config FILE --state FILE --json`, and `action.yml`. Verified with `cargo test --locked -p podstat-probe --all-features` (17/17 loopback tests passed) and live binary end-to-end QA.
