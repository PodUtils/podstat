# Session handoff

## Current state

`podstat` is a skeleton repository with its agent configuration, session
scripts, `.github/workflows/issue-sync.yml`, documentation, and `TODO/`
work record ready. No Rust workspace or release exists (`T-001` to
`T-003`).

## Open GitHub issues

| Issue | Kind | Subject | Entries |
| --- | --- | --- | --- |
| #1 | report | airhand 11: dual-clock heartbeat silence and progress stall model | `T-002` |
| #2 | tracker | cfb asks: A-X-09 outside prober and heartbeat (from `PodUtils/podcrates#35`) | `T-002`, `T-003` |

## First steps for a new session

1. Read `AGENTS.md`, `TODO/PROGRESS.md`, `docs/decisions.md`,
   `docs/hosted-sessions.md`, and `docs/maintenance.md`.
2. Run `sh scripts/session-start.sh` (on Gemini / Antigravity Cloud, run
   `sh scripts/session-start.sh --no-watchers` and start daemon tasks
   `--run-watcher watch` and `--run-watcher runs`). Load
   `. ./scripts/cloud-env.sh`.
3. Read `.work/watch.log` and `.work/runs.log` for incoming COORD
   messages or CI runs.
4. Start with `T-001` in `TODO/bootstrap.md`, then `T-002` and `T-003` in
   `TODO/prober.md`.

## Upstream crates in PodUtils/podcrates (v0.86.0)

Pin all shared `pod-*` dependencies by git tag (`v0.86.0` or newer) from
`PodUtils/podcrates`:

* Tooling and CLI: `pod-todo`, `pod-core`, `pod-manual`, `pod-lab`,
  `pod-release`, `pod-testkit`.
* Networking and timing: `pod-tls`, `pod-proxy`, `pod-dns`, `pod-session`,
  `pod-time`.

## Open blockers and questions

None. All entries (`T-001` to `T-003`) are `open` and ready for
implementation. Coordinate heartbeat `progress` schema with `podnode`,
`podlog`, `podsnap`, and `podrepl` via COORD once those repositories
define their heartbeat emitters.
