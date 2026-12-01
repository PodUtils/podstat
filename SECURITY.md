# Security

## Report a vulnerability

Do not open a public issue for a vulnerability. Use the private report of
GitHub: open <https://github.com/PodUtils/podstat/security/advisories/new>
and write these items:

* the component and its version (or the commit);
* the steps that show the fault;
* what an attacker can do, and what the attacker must have first.

The maintainer replies in the report. A fix comes in a new release, and
the report becomes a public advisory after the release.

## Supported versions

Only the latest release and `main` get fixes.

## Dependencies

* Check dependencies for advisories, licences, bans, and allowed sources
  with cargo deny on each push once the workspace exists (`T-001`).
* An advisory stops CI. Update or replace the affected dependency. If no
  fixed version exists and no code uses the affected path, record an
  explicit ignore entry with the reason and the review date.
