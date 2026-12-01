# podstat

Outside prober and heartbeat monitor for `PodUtils` (renamed from
`podwatch` on 2026-11-12). `podstat` probes HTTPS endpoints and node
reachability (through `podssh`) from two or more locations, evaluates
both heartbeat silence and oldest unacknowledged work age, alerts once by
email, GitHub issue, or webhook, and closes alerts on recovery.

## Status

Skeleton: design and work record only; no release exists (`T-001` to
`T-003`).

## Planned capabilities

* **Dual-clock liveness and stall model (`GitHub #1`, `T-002`):** judge
  each node on two independent clocks: heartbeat silence (`dead_after`
  scaled by RTT and floored by the heartbeat interval) and per-subsystem
  progress stall (`logs_oldest_unacked_s`, `snapshot_oldest_unacked_s`,
  `commands_oldest_unacked_s`), producing distinct `Silent`, `Stalled(k)`,
  and `Ok` states plus an outside canary check.
* **Outside prober, multi-vantage check, and alert sinks (`GitHub #2`,
  `T-003`):** probe HTTPS endpoints and node reachability through
  `podssh` from two or more places (such as scheduled GitHub Actions and
  external servers), detect never-pinged nodes and vantage disagreements,
  persist alert state to open once and close on recovery via email,
  GitHub issue, or webhook (`podstat run --config FILE --state FILE
  --json` and a GitHub Action wrapper; cfb ask `A-X-09`).
* **Static single-binary delivery (`T-001`):** statically linked musl
  binary on Linux with `pod-manual` help and manpages, `pod-lab` host
  verification, a hermetic POSIX installer, `SHA256SUMS.sigstore.json`,
  and `ghcr.io/podutils/podstat`.

## Relationship to PodUtils

* `PodUtils/podcrates`: supplies shared `pod-*` crates pinned by git tag
  (`v0.86.0` as of 2026-12-01), including `pod-core`, `pod-todo`,
  `pod-manual`, `pod-lab`, `pod-release`, `pod-tls`, `pod-proxy`,
  `pod-dns`, `pod-session`, `pod-time`, and `pod-testkit`.
* Key sibling repositories: `podssh` (node reachability probes),
  `podnode`, `podlog`, `podsnap`, and `podrepl` (agents emitting
  heartbeats and progress ages), and `pods` (umbrella installer).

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
