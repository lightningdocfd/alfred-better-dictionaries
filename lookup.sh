#!/bin/bash
# Still shipped: `upgrade` turns the stock lookup filters into keywords, so this serves an object
# that still runs the script (one `upgrade` did not patch).
set -euo pipefail
cd "$(dirname "$0")"
[ -e .setup-done ] || { ./setup.sh >/dev/null 2>&1 && touch .setup-done; }
exec ./bd lookup "$1"
