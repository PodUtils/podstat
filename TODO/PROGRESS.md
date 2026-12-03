# Progress

`TODO/INDEX.md` holds 7 entries: 6 open, 0 partial, 0 blocked, 1 done.

## State

- `T-001` done: modular Rust 2024 workspace bootstrapped with `PodUtils/podcrates` `v0.87.0`, `pod-manual`, `deny.toml`, static musl CI (`x86_64` and `aarch64`), release and publish workflows, `action.yml`, and POSIX installer.
- `PodUtils/podcrates` pin at `v0.87.0` (`59a87c93e40e61e7764b585f416639f4a27ff490`); `COORD-161` test-machine scripts adopted at `5def3ef529ddb969b051db96fba1a9540f7fba79`.
- Workflow dispatch probe passed (`issue-sync.yml` run `47044194483`).
- Open GitHub issues mapped: `#1` (`T-002`), `#2` (`T-002`, `T-003`), `#3` (`T-004`, `T-005`, `T-006`, `T-007`), and `#4` (`COORD-001`).

## Work order

1. `T-002`: Dual-clock node state evaluator for heartbeat silence and stalled progress age (`GitHub #1`).
2. `T-003`: Outside HTTPS and node prober, heartbeat monitor, and alert sinks for cfb ask `A-X-09` (`GitHub #2`).
3. `T-004`: Pure-Rust Linux telemetry collectors, kernel watchdog, and structured hostinfo (`GitHub #3`).
4. `T-005`: Noisy-neighbor low-IPC, memory-latency, and fsync canary with `podstat bench` (`GitHub #3`).
5. `T-006`: Bounded SQLite WAL rollup store, streaming quantiles, `vnstat` importer, daemon, and CLI (`GitHub #3`).
6. `T-007`: Hostile-host verification, real-VPS battle-hardening, blind QA, and `v0.1.0-beta.1` release (`GitHub #3`).

## Questions for the owner

None.
