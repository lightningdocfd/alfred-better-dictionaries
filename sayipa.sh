#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
# A downloaded workflow's binary is quarantined; clear it once so Gatekeeper lets it run.
if [ ! -e .dequarantined ] && xattr -dr com.apple.quarantine . 2>/dev/null; then
  touch .dequarantined || true
fi
exec ./bd say-ipa "$@"
