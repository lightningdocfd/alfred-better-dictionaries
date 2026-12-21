#!/bin/bash
# Kept for one version: the workflow's objects now call `bd` themselves; this serves an object
# that still runs the script (one `upgrade` did not patch).
cd "$(dirname "$0")" || exit 1
[ -e .setup-done ] || { ./setup.sh >/dev/null 2>&1 && touch .setup-done; }
exec ./bd lookup "$1"
