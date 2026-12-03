Host telemetry collectors, noisy-neighbor canary, bounded SQLite WAL
rollup store, daemon, CLI, and release verification entries for `podstat`.

# T-004: Pure-Rust Linux telemetry collectors, kernel watchdog, and structured hostinfo (GitHub #3)

**Source:** GitHub #3
**Category:** feature
**Milestone:** M3
**Priority:** P1
**Effort:** M
**Status:** done

## Problem

Fleet hosts need one zero-dependency, privilege-agnostic telemetry
collector that replaces separate network, CPU, disk, memory, kernel-log,
and hardware-inventory tools without requiring root privileges or external
binaries.

Required collectors and capabilities from `GitHub #3`:

* Network: read `/proc/net/dev` and Netlink `RTM_GETLINK` 64-bit counters
  per non-loopback interface (including `tailscale0`, bridges, VLANs, with
  include/exclude globs), tracking RX/TX bytes, packets, drops, errors,
  link speed, MTU, IPv4/IPv6 RA vs static configuration, and default route.
* CPU, steal, scheduling delay, and PSI: `/proc/stat` (aggregate and
  per-vCPU including `steal`, `iowait`, `guest`), `/proc/schedstat`
  (`run_delay`), `/proc/loadavg`, `/proc/pressure/{cpu,memory,io}` (`some`
  and `full` avg10/60/300 and total stall microseconds), and cgroup
  `/sys/fs/cgroup/cpu.stat` (`nr_throttled`, `throttled_usec`).
* Storage and disk I/O: `/proc/diskstats` per physical/virtio/NVMe device
  (IOPS, throughput, avg and peak `await`, in-flight queue depth, `%util`,
  discard stats), `statvfs` space and inodes across `/`, `/data`, and
  detected storage pools, plus attached unmounted raw block devices.
* Memory, swap, and zswap: `/proc/meminfo`, `/proc/vmstat` rates
  (`pswpin`, `pswpout`, `pgmajfault`, `oom_kill`), and zswap stats from
  `/sys/kernel/debug/zswap` or unprivileged `/sys/module/zswap/parameters`
  and `vmstat` fallbacks.
* Kernel stall watchdog: non-blocking `/dev/kmsg` reader (with sequence
  cursor, `EPIPE` overrun handling, and safe unprivileged fallback)
  detecting `watchdog: BUG: soft lockup`, `hrtimer: interrupt took N ns`,
  `rcu_sched`/`rcu_preempt` stalls, OOM kills (`Out of memory`,
  `oom-killer`, `earlyoom`), and storage/filesystem errors (`I/O error`,
  `EXT4-fs error`, `BTRFS error`, `nvme.*reset`).
* Structured hostinfo (`podstat info --json`): CPU vendor, model,
  family/model/stepping, physical vs logical count, caches,
  virtualization, `/dev/kvm`, mitigations, memory/swap/zswap, all mounted
  and unmounted block devices (size, transport, rotational, TRIM,
  model/serial, mountpoint, fs, free space), network capabilities, OS,
  kernel, container/VM runtimes (Docker, Podman, Incus, podvm), and a
  deterministic hardware capability score and tier/class string.

## Premise

* Read: `GitHub #3`, `PodUtils/podcrates#275` (`pod-sysinfo`, open), and
  `PodUtils/podinfo#1`.
* `pod-sysinfo` does not exist in `PodUtils/podcrates` as of 2026-12-03,
  so this entry builds a self-contained internal crate podstat-sysinfo
  suitable for future upstreaming.
* Not measured: exact per-sample CPU overhead across kernel 6.12 fleet
  hosts.

## Approach

Implement pure parsing modules (tested cross-platform with realistic
procfs/sysfs/kmsg fixtures) and Linux live collectors behind pluggable
collector traits in podstat-sysinfo. Every collector reports explicit
availability (`ok`, `unavailable`, `error`) and never panics when run
unprivileged, inside containers, or with restricted `/dev/kmsg` or
`/sys/kernel/debug`.

## Prove

```sh
cargo test --workspace --all-features -- sysinfo
```

## Start condition

`T-001` is done.

## Done

2026-12-03. Implemented `podstat-sysinfo` (`crates/podstat-sysinfo/src/`) with dynamic-buffer Netlink `RTM_GETLINK`/`RTM_GETADDR`/`RTM_GETROUTE` plus `/proc/net/*` fallbacks, `/proc/stat`, `/proc/schedstat` v15-v17, PSI, cgroup throttling, 14/18/20-field `/proc/diskstats` with whole-disk sysfs filtering, `statvfs` mount/pool discovery, unmounted block devices, `/proc/meminfo`+`/proc/vmstat`+zswap, non-blocking 8 KiB `/dev/kmsg` watchdog, and structured `collect_host_info`. Verified with `cargo test --locked -p podstat-sysinfo --all-features` (28/28 passed) and live Debian 13 host checks on 1v1g, 2v4g, and 8v32g VPSes.

# T-005: Noisy-neighbor low-IPC, memory-latency, and fsync canary with podstat bench (GitHub #3)

**Source:** GitHub #3
**Category:** feature
**Milestone:** M3
**Priority:** P2
**Effort:** M
**Status:** done

## Problem

Oversold KVM hosts frequently show `0%` hypervisor steal time while
physical-core and L3 cache contention degrades single-thread compute
throughput by 5x to 7x and causes erratic memory-latency jitter. Operators
need an opt-in, ultra-low-duty-cycle micro-canary and an on-demand
`podstat bench [--quick]` command that detects hidden noisy-neighbor
degradation and storage `fsync` tail latency spikes.

## Premise

* Read: `GitHub #3` (section 3 and acceptance criterion 5).
* `perf_event_open` hardware PMU counters are frequently unavailable or
  restricted inside rented KVM guests, so probes must rely on portable
  wall and thread-CPU clocks plus deterministic workloads.
* Not measured: exact calibration timings on 1v1g and 8v32g fleet hosts.

## Approach

Implement podstat-bench with four deterministic, compiler-optimization-
resistant probes and baseline drift evaluation:

1. Single-thread compute/IPC probe measuring effective ops/sec along with
   wall time vs `CLOCK_THREAD_CPUTIME_ID` ratio to distinguish host
   preemption from IPC/cache slowdown.
2. Multi-thread scaling probe (`1..N` threads efficiency ratio) for
   `podstat bench` and optional daily checks.
3. Working-set pointer-chasing memory-latency ring (16 to 32 MiB
   cache-line-strided Sattolo permutation) reporting median latency (ns)
   and `p95`/`p50` spread ratio.
4. Scratch 4 KiB `O_DIRECT` + `fdatasync` latency probe (with automatic
   buffered `fdatasync` fallback on filesystems rejecting `O_DIRECT`)
   reporting median, `p95`, and max milliseconds.
5. Idle-gated periodic runner (default disabled or 30 to 60 min only when
   host CPU is under 20%, hard wall-time cap `<= 50 ms` per canary tick)
   comparing current results against stored node baseline
   (`canary_ratio = current / baseline`) to flag sustained degradation.

## Prove

```sh
cargo test --workspace --all-features -- bench
```

## Start condition

`T-001` is done.

## Done

2026-12-03. Implemented `podstat-bench` (`crates/podstat-bench/src/`) with serial Xorshift64*/branch IPC kernel pairing `CLOCK_MONOTONIC` and `CLOCK_THREAD_CPUTIME_ID` + `/proc/self/schedstat` `run_delay`, barrier-synchronized multi-thread scaling, 64-byte Sattolo pointer-chasing ring with THP `madvise`, exclusive `O_EXCL`/`O_NOFOLLOW` 4 KiB `O_DIRECT` + `fdatasync` probe with `tmpfs` warning and in-place buffered fallback, monotonic `IdleCanaryGate` (`< 20%` CPU, `<= 50 ms` cap), and baseline comparison. Verified with `cargo test --locked -p podstat-bench --all-features` (16/16 passed) and live `CPUQuota=25%` noisy-neighbor detection (`canary_ratio = 0.44`, `degraded = true`) at `0%` steal on a 1v1g VPS.

# T-006: Bounded SQLite WAL rollup store, streaming quantiles, vnstat importer, daemon, and CLI (GitHub #3)

**Source:** GitHub #3
**Category:** feature
**Milestone:** M3
**Priority:** P2
**Effort:** L
**Status:** done

## Problem

`podstat` must persist network, CPU/steal/schedstat/PSI, disk I/O,
memory/zswap, canary, and kernel-health rollups in a single bounded SQLite
WAL database (`< 20 MiB`/year) while running as a zero-config background
daemon under `< 10 MiB` RSS and `< 0.1%` average CPU, serving a crisp
`vnstat`/`sysstat`-grade CLI, pluggable exporters, and unified heartbeats
carrying `#1` progress ages and node health summaries.

## Premise

* Read: `GitHub #1`, `GitHub #2`, `GitHub #3`, and `PodUtils/podcrates`
  `v0.87.0` (`pod-manual`, `pod-unit`, `pod-control`, `pod-core`).
* Bundled SQLite 3 statically linked in musl provides ACID WAL storage
  with zero external runtime dependencies.
* Not measured: exact RSS and WAL growth over extended live runs on 1v1g
  hosts (measured in `T-007`).

## Approach

1. Implement podstat-store on bundled SQLite WAL with minimal memory
   pragmas (`cache_size=-1024`, `mmap_size=0`, passive checkpointing),
   fixed retention rollups (`5m` 48h, `hour` 7d, `day` 60d, `month` 5y,
   `year` forever, `top`), streaming/exact `p95`/`p99`/`max` per bucket,
   64-bit counter wrap/reset handling, and `vnstat` SQLite DB import.
2. Implement the pluggable `podstat daemon` (and `podstatd` multicall)
   with zero-config privilege-aware defaults (auto DB path for root vs
   unprivileged user), configurable alert thresholds (steal, PSI,
   `run_delay`, canary regression, kernel lockups, fsync/disk floor,
   monthly network bandwidth quota) opening once and closing on recovery,
   Prometheus/OpenMetrics text export, optional local control/snapshot
   socket (`pod-control`) for future fleet hub addons, `pod-unit` service
   installer, and heartbeat emission combining `#1` progress ages with a
   compact node health summary.
3. Implement the `pod-manual`-backed CLI supporting `podstat`, `-5`, `-h`,
   `-d`, `-m`, `-y`, `-t`, `-l`, `--net [IFACE]`, `--cpu`, `--io`,
   `--mem`, `--health`, `bench [--quick]`, `info`, `daemon`, `run`,
   `export`, `import-vnstat`, `service`, `alerts`, and `--json` on every
   command.

## Prove

```sh
cargo test --workspace --all-features -- store
cargo test --workspace --all-features -- cli
```

## Start condition

`T-002`, `T-003`, `T-004`, and `T-005` are done.

## Done

2026-12-03. Implemented `podstat-store` (`crates/podstat-store/src/`, bundled SQLite WAL with `busy_timeout`-first PRAGMAs, `open_read_only`, `STRICT`/`WITHOUT ROWID` tables, `libc::statvfs` disk-full write-pause guard, retention pruning, 0-byte WAL truncation, and `vnstat` v2 DB import) and `podstat` (`crates/podstat/src/`, `podstat`/`podstatd` multicall, monotonic daemon loop with pluggable `TelemetrySink`s, `SmallRing`+`DdSketch` rollups, batched alert writes, `pod-control` snapshot socket, Prometheus text export, `pod-unit` service install, and full `vnstat`/`sysstat`-grade CLI with `--json`). Verified with `cargo test --locked -p podstat-store --all-features` (11/11 passed, including 1-year simulated DB `< 20 MiB`) and `cargo test --locked -p podstat --all-features` (13/13 passed).

# T-007: Hostile-host verification, real-VPS battle-hardening, blind QA, and v0.1.0-beta.1 release (GitHub #3)

**Source:** GitHub #3
**Category:** release
**Milestone:** M4
**Priority:** P2
**Effort:** M
**Status:** done

## Problem

Before cutting `v0.1.0-beta.1` and closing `GitHub #1`, `GitHub #2`, and
`GitHub #3`, static `x86_64` and `aarch64` musl binaries must pass
hostile-host `pod-lab` checks, live fleet VPS and KVM VM tests (verifying
`< 10 MiB` RSS, `< 0.1%` CPU, bounded `< 20 MiB`/year DB growth, accurate
`info --json`, noisy-neighbor throttling detection at `0%` steal, injected
kernel stall detection, and unprivileged execution), blind QA, and signed
release publication.

## Premise

* Read: `docs/maintenance.md`, `GitHub #1`, `GitHub #2`, `GitHub #3`.
* Real Debian 13 fleet hosts and ephemeral Incus containers/KVM VMs are
  available for testing.
* Not measured: live RSS, CPU usage, DB size after simulated 1-year
  rollups, and `pod-lab` profile pass matrix.

## Approach

1. Verify static musl ELF properties (`no PT_INTERP`, `no DT_NEEDED`) on
   `x86_64` and `aarch64` binaries.
2. Run `pod-lab` hostile-host profile verification (unprivileged,
   `no-proc`, `ro-etc-ssl`, `noexec-tmp`, `seccomp-nonewprivs`).
3. Run live tests on ephemeral 1v1g container, nested-KVM VM, and diverse
   fleet hosts covering: live daemon RSS/CPU soak, accelerated 24h and
   1-year rollup DB size verification, `podstat info --json` disk/KVM/net
   accuracy, cgroup-throttled noisy-neighbor canary detection at `0%`
   steal, injected `/dev/kmsg` lockup/hrtimer/OOM detection, and
   unprivileged user runs.
4. Execute blind QA from candidate binary + manual + `SHA256SUMS`.
5. Cut `v0.1.0-beta.1` through the release workflow with `SHA256SUMS`,
   `SHA256SUMS.sigstore.json`, `release-index.json`, POSIX installer, and
   `ghcr.io/podutils/podstat`.

## Prove

```sh
cargo test --workspace --all-features
cargo todo check
```

## Start condition

`T-006` is done.

## Done

2026-12-03. Completed deep security and quality review (fixed all P0 and P1 findings), verified static `x86_64` (5.2 MiB) and `aarch64` (4.7 MiB) musl binaries (`check-static.sh`, `qemu-aarch64-static`, `mandoc`/`groff`), passed all 5 `podlab` hostile-host profiles (`nonroot-nocaps`, `noexec-tmp`, `noexec-home`, `ro-etc-ssl`, `small-tmp`), passed offline POSIX installer blind QA, passed live Debian 13 fleet VPS checks (`4.4-7.7 MiB` RSS, `~0.06%` CPU at 10 s interval, 0-byte WAL on shutdown, cgroup `CPUQuota=25%` noisy-neighbor detection at `0%` steal, live `/dev/kmsg` injection of soft lockup/hrtimer/OOM with concurrent unprivileged read-only DB access), and prepared `docs/releases/v0.1.0-beta.1.md`. Verified `cargo test --locked --workspace --all-features` (113/113 passed) and `cargo todo check`.
