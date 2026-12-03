# Session handoff

## Current state

`podstat` is transitioning from skeleton to full implementation (`T-001`
to `T-007`). `PodUtils/podcrates` is pinned at `v0.87.0`
(`59a87c93e40e61e7764b585f416639f4a27ff490`), and `COORD-161`
(`scripts/test-machine.sh` and `scripts/test-machine-test.sh`) is adopted
at `5def3ef529ddb969b051db96fba1a9540f7fba79`.

## Open GitHub issues

| Issue | Kind | Subject | Entries |
| --- | --- | --- | --- |
| #1 | report | airhand 11: dual-clock heartbeat silence and progress stall model | `T-002` |
| #2 | tracker | cfb asks: A-X-09 outside prober and heartbeat (from `PodUtils/podcrates#35`) | `T-002`, `T-003` |
| #3 | report | low-footprint host telemetry daemon and vnstat replacement | `T-004`, `T-005`, `T-006`, `T-007` |
| #4 | coord | COORD-001: adopt v0.87.0, COORD-161, and note podstat-sysinfo (to podcrates) | |

## First steps for a new session

1. Read `AGENTS.md`, `TODO/PROGRESS.md`, `docs/decisions.md`,
   `docs/hosted-sessions.md`, and `docs/maintenance.md`.
2. Run `sh scripts/session-start.sh` (on Gemini / Antigravity Cloud, run
   `sh scripts/session-start.sh --no-watchers` and start daemon tasks
   `--run-watcher watch` and `--run-watcher runs`). Load
   `. ./scripts/cloud-env.sh`.
3. Read `.work/watch.log` and `.work/runs.log` for incoming COORD
   messages or CI runs.
4. Follow the work order in `TODO/PROGRESS.md`, starting with `T-001`.

## Upstream crates in PodUtils/podcrates (v0.87.0)

Pin all shared `pod-*` dependencies by git tag (`v0.87.0` or newer) from
`PodUtils/podcrates`:

* Tooling and CLI: `pod-todo`, `pod-core`, `pod-manual`, `pod-lab`,
  `pod-release`, `pod-unit`, `pod-control`, `pod-hostprobe`, `pod-testkit`.
* Networking and timing: `pod-tls`, `pod-proxy`, `pod-dns`, `pod-session`,
  `pod-time`.

## Open blockers and questions

None. All entries (`T-001` to `T-007`) are ready for execution.
