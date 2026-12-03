# podstat

Low-footprint static Rust host telemetry daemon, `vnstat` and `sysstat`
replacement, and dual-clock outside prober for `PodUtils`.

`podstat` combines two connected planes in one static binary with modular,
pluggable crates and versioned schemas:

1. **Host telemetry daemon and CLI (`GitHub #3`, `T-004` to `T-006`):**
   * **Network (`vnstat` replacement):** 64-bit interface counters from
     `/proc/net/dev` and Netlink `RTM_GETLINK` with `5m` (48h), `hour`
     (7d), `day` (60d), `month` (5y), `year`, and `top` rollups in SQLite
     WAL (`< 20 MiB`/year), live traffic mode (`podstat -l`), monthly
     bandwidth quotas, and `vnstat` SQLite import.
   * **CPU, steal, scheduling delay, and PSI:** `/proc/stat` (aggregate
     and per-vCPU), `/proc/schedstat` (`run_delay`), `/proc/loadavg`,
     Linux PSI (`/proc/pressure/{cpu,memory,io}`), and cgroup throttling
     with both averages and `p95`/`p99`/`max` per bucket.
   * **Noisy-neighbor / low-IPC canary and `podstat bench`:** deterministic
     single-thread compute/IPC probe, multi-thread scaling check, working-set
     pointer-chasing memory-latency ring (median and `p95`/`p50` spread),
     and 4 KiB `O_DIRECT`/`fdatasync` latency probe with baseline tracking
     and low-duty-cycle idle gating (`< 20%` CPU, `<= 50 ms` cap).
   * **Storage, memory, and zswap:** `/proc/diskstats` IOPS/await/queue/util,
     `statvfs` space and inodes across mounts and detected storage pools,
     unmounted block devices, `/proc/meminfo`, `/proc/vmstat`, and zswap
     metrics with unprivileged fallbacks.
   * **Kernel stall watchdog (`--health`):** non-blocking `/dev/kmsg`
     watcher (with safe unprivileged fallback) for `soft lockup`,
     `hrtimer`, RCU stalls, OOM kills, and storage/filesystem errors.
   * **Structured hostinfo (`podstat info --json`):** CPU, virtualization,
     `/dev/kvm`, mitigations, memory/zswap, mounted and unmounted block
     devices with transport/TRIM, network capabilities, runtimes, and a
     deterministic hardware tier/score.
   * **Pluggable daemon and exporters:** `< 10 MiB` RSS idle, `< 0.1%`
     average CPU, zero-config defaults, `--json` on every command,
     Prometheus/OpenMetrics export, local control/snapshot endpoint for
     future fleet hubs, `pod-unit` service setup, and unified heartbeat
     emission carrying `#1` progress ages and health summaries.
2. **Dual-clock liveness evaluator and outside prober (`GitHub #1`,
   `GitHub #2`, `T-002`, `T-003`):**
   * Evaluates heartbeat silence (`dead_after` scaled by RTT and floored by
     the heartbeat interval) independently from per-subsystem progress
     stalls (`logs_oldest_unacked_s`, `snapshot_oldest_unacked_s`,
     `commands_oldest_unacked_s`), producing `Silent`, `Stalled(k)`, or
     `Ok` plus `progress_unknown` and outside canary checks.
   * Probes HTTPS endpoints (via `pod-tls`, `pod-proxy`, `pod-dns`) and
     node reachability (through `podssh`) from two or more locations,
     detects never-pinged nodes and vantage disagreements, alerts once
     after 3 failures by email, GitHub issue, or webhook, and closes on
     recovery (`podstat run --config FILE --state FILE --json` and a
     GitHub Action wrapper; cfb ask `A-X-09`).

## Status

`v0.1.0-beta.1`: all initial milestones (`T-001` to `T-007`, `GitHub #1`
to `GitHub #3`) are implemented and verified. See `TODO/PROGRESS.md` and
`docs/releases/v0.1.0-beta.1.md`.

## Relationship to PodUtils

* `PodUtils/podcrates`: supplies shared `pod-*` crates pinned by git tag
  (`v0.87.0` as of 2026-12-03), including `pod-core`, `pod-todo`,
  `pod-manual`, `pod-lab`, `pod-release`, `pod-unit`, `pod-control`,
  `pod-hostprobe`, `pod-tls`, `pod-proxy`, `pod-dns`, `pod-session`,
  `pod-time`, and `pod-testkit`.
* Key sibling repositories: `podssh` (node reachability probes),
  `podinfo` (host qualification), `podnode`, `podlog`, `podsnap`, and
  `podrepl` (agents emitting heartbeats and progress ages), and `pods`
  (umbrella installer).

## Documents

* [AGENTS.md](AGENTS.md)
* [docs/HANDOFF.md](docs/HANDOFF.md)
* [docs/decisions.md](docs/decisions.md)
* [docs/hosted-sessions.md](docs/hosted-sessions.md)
* [docs/maintenance.md](docs/maintenance.md)
* [TODO/PROGRESS.md](TODO/PROGRESS.md)
* [TODO/ROADMAP.md](TODO/ROADMAP.md)
* [SECURITY.md](SECURITY.md)

## License

0BSD ([LICENSE](LICENSE)).
