#!/bin/bash
set -euo pipefail
cd ..
if [ ! -e .dequarantined ] && xattr -dr com.apple.quarantine . 2>/dev/null; then
  touch .dequarantined || true
fi
[ -e .setup-done ] || { ./setup.sh >/dev/null 2>&1 && touch .setup-done; }
exec ./bd ui "$1"
