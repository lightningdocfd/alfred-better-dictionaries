#!/bin/bash
# Still shipped: `upgrade` turns the stock lookup filters into keywords, so this serves an object
# that still runs the script (one `upgrade` did not patch).
set -euo pipefail
cd "$(dirname "$0")"
if [ ! -e .setup-ok ] && ./setup.sh >/dev/null 2>&1; then
  touch .setup-ok || true
fi
exec ./bd lookup "${1:-}"
