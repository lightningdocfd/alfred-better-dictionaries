#!/bin/bash
# Kept for one version: per-dictionary search objects now call `bd search` themselves; this
# serves one the user edited, which `upgrade` leaves alone: ./search.sh "<query>" "<id>".
set -euo pipefail
cd "$(dirname "$0")"
# A downloaded workflow's binary is quarantined; clear it once so Gatekeeper lets it run.
if [ ! -e .dequarantined ] && xattr -dr com.apple.quarantine . 2>/dev/null; then
  touch .dequarantined || true
fi
exec ./bd search "${2:-}" "${1:-}"
