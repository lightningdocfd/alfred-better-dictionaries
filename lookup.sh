#!/bin/bash
# Kept for one version: the workflow's objects now call `bd` themselves; this serves an object
# that still runs the script (one `upgrade` did not patch).
set -euo pipefail
cd "$(dirname "$0")"
if [ ! -e .setup-ok ] && ./setup.sh >/dev/null 2>&1; then
  touch .setup-ok || true
fi
exec ./bd lookup "${1:-}"
