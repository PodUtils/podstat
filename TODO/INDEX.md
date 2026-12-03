# Index

Each entry of the work record, one row each, sorted by id. The entry is in
the area file that its row links.

`TODO/PROGRESS.md` has the only work order. `TODO/RULES.md` gives the
rules of the record. `TODO/issues.md` maps each GitHub issue to its
entries.

## Values

**Priority.**

- **P0**: correctness fails, data is lost, or the process stops.
- **P1**: foundation or blocking work.
- **P2**: core feature or design requirement.
- **P3**: follow-on capability or ask.

**Effort.** S is less than one day. M is some days. L is one week.

**Status.** `open`, `partial`, `blocked`, or `done` (`TODO/RULES.md`).

**Milestone.** `M0` to `M4`, as in `TODO/ROADMAP.md`.

**Category.** `defect`, `feature`, `measurement`, `release`, `chore`,
`research`, or `docs`.

## Entries

**7 entries: 6 open, 0 partial, 0 blocked, 1 done.**

| Priority | open | partial | blocked | done | total |
| --- | --- | --- | --- | --- | --- |
| P0 | 0 | 0 | 0 | 0 | 0 |
| P1 | 1 | 0 | 0 | 1 | 2 |
| P2 | 5 | 0 | 0 | 0 | 5 |
| P3 | 0 | 0 | 0 | 0 | 0 |
| **All** | 6 | 0 | 0 | 1 | 7 |

| ID | Priority | Effort | Milestone | Category | Status | Item |
| --- | --- | --- | --- | --- | --- | --- |
| [T-001](bootstrap.md) | P1 | M | M0 | chore | done | Bootstrap podstat workspace, static musl CI, release workflows, manual, lab, and installer |
| [T-002](prober.md) | P2 | M | M1 | feature | open | Dual-clock node state evaluator for heartbeat silence and stalled progress age (GitHub #1) |
| [T-003](prober.md) | P2 | L | M2 | feature | open | Outside HTTPS and node prober, heartbeat monitor, and alert sinks for cfb A-X-09 (GitHub #2) |
| [T-004](telemetry.md) | P1 | M | M3 | feature | open | Pure-Rust Linux telemetry collectors, kernel watchdog, and structured hostinfo (GitHub #3) |
| [T-005](telemetry.md) | P2 | M | M3 | feature | open | Noisy-neighbor low-IPC, memory-latency, and fsync canary with podstat bench (GitHub #3) |
| [T-006](telemetry.md) | P2 | L | M3 | feature | open | Bounded SQLite WAL rollup store, streaming quantiles, vnstat importer, daemon, and CLI (GitHub #3) |
| [T-007](telemetry.md) | P2 | M | M4 | release | open | Hostile-host verification, real-VPS battle-hardening, blind QA, and v0.1.0-beta.1 release (GitHub #3) |
