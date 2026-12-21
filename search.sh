#!/bin/bash
# Kept for one version: per-dictionary search objects now call `bd search` themselves; this
# serves one the user edited, which `upgrade` leaves alone: ./search.sh "<query>" "<id>".
cd "$(dirname "$0")" || exit 1
# A downloaded workflow's binary is quarantined; clear it once so Gatekeeper lets it run.
[ -e .dequarantined ] || { xattr -dr com.apple.quarantine . 2>/dev/null; touch .dequarantined; }
exec ./bd search "$2" "$1"
