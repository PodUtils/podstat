# Session handoff

## Current state

`podstat` `v0.1.0-beta.1` is complete across all 8 workspace crates
(`podstat-schema`, `podstat-core`, `podstat-sysinfo`, `podstat-bench`,
`podstat-store`, `podstat-probe`, `podstat`, `podstat-todo`). All entries
(`T-001` to `T-007`) are `done`, `PodUtils/podcrates` is pinned at
`v0.87.0` (`59a87c93e40e61e7764b585f416639f4a27ff490`), and `COORD-161`
(`scripts/test-machine.sh` and `scripts/test-machine-test.sh`) is adopted
at `5def3ef529ddb969b051db96fba1a9540f7fba79`.

## Open GitHub issues

| Issue | Kind | Subject | Entries |
| --- | --- | --- | --- |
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
4. Check `PodUtils/podstat#4` (`COORD-001`) for any `podcrates` response.

## Upstream crates in PodUtils/podcrates (v0.87.0)

Pin all shared `pod-*` dependencies by git tag (`v0.87.0` or newer) from
`PodUtils/podcrates`:

* Tooling and CLI: `pod-todo`, `pod-core`, `pod-manual`, `pod-lab`,
  `pod-release`, `pod-unit`, `pod-control`, `pod-hostprobe`, `pod-testkit`.
* Networking and timing: `pod-tls`, `pod-proxy`, `pod-dns`, `pod-session`,
  `pod-time`.

## Open blockers and questions

None.
