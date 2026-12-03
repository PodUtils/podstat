#!/bin/sh
# SPDX-License-Identifier: 0BSD
# The installer of podstat.
# A release publishes it as podstat-install.sh, with the core inline and the
# pins of the release (scripts/install/pins.py stamp). This copy of the tree
# has no pins: it refuses to install.
#
#   sh podstat-install.sh [--prefix DIR] [--dry-run] [--offline FILE]
INST_NAME=podstat
INST_ENV=PODSTAT
INST_REPO=PodUtils/podstat

# BEGIN PINS (scripts/install/pins.py writes this block; do not edit it)
INST_VERSION=""
INST_TARGETS=""
# END PINS

# BEGIN CORE (scripts/install/pins.py puts scripts/install/core.sh here)
# shellcheck source=scripts/install/core.sh
. "$(dirname "$0")/core.sh"
# shellcheck source=scripts/install/core-net.sh
. "$(dirname "$0")/core-net.sh"
# END CORE

inst_selfcheck() {
    if "$1/podstat$inst_exe" --version > /dev/null 2>&1; then
        inst_say "self-check: podstat --version: ok"
        return 0
    fi
    "$1/podstat$inst_exe" --version 2>&1 | tail -n 5 >&2
    return 1
}

inst_main "$@"
