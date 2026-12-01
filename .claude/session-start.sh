#!/bin/sh
# SPDX-License-Identifier: 0BSD
root=${CLAUDE_PROJECT_DIR:-"$(dirname -- "$0")/.."}
root=$(CDPATH='' cd -- "$root" && pwd -P) || exit 1
if ! sh "$root/scripts/session-start.sh"; then
    echo "session-start: see docs/hosted-sessions.md and run sh scripts/session-start.sh again" >&2
fi
if [ "${CLAUDE_CODE_REMOTE:-}" = true ] && [ -n "${CLAUDE_ENV_FILE:-}" ]; then
    quoted_root=$(printf '%s' "$root" | sed "s/'/'\\\\''/g")
    {
        printf "podstat_project_directory='%s'\n" "$quoted_root"
        cat <<'ENV'
podstat_previous_directory=$PWD
if cd -- "$podstat_project_directory"; then
    . ./scripts/cloud-env.sh
    cd -- "$podstat_previous_directory"
fi
unset podstat_project_directory podstat_previous_directory
ENV
    } >> "$CLAUDE_ENV_FILE"
fi
