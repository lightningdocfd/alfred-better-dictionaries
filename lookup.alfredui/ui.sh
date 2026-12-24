#!/bin/bash
set -euo pipefail
cd ..
if [ ! -e .dequarantined ] || xattr -p com.apple.quarantine ./bd >/dev/null 2>&1; then
  if xattr -dr com.apple.quarantine . 2>/dev/null; then
    touch .dequarantined || true
  fi
fi
if [ ! -e .setup-done ] && ./setup.sh >/dev/null 2>&1; then
  touch .setup-done || true
fi
if action=$(./bd ui "${1:-}") && [ -n "$action" ]; then
  printf '%s\n' "$action"
else
  cat <<'JSON'
{"update":{"ids":{"results":{"data":{"type":"basic","src":[{"uid":"row-1","title.text":"Dictionary lookup failed","subtitle.text":"Check that the workflow is installed correctly.","page":"about:blank","open":"","pron":""}]},"select":"row-1"},"preview":{"src":"about:blank"}}},"pulse":{"interval":0}}
JSON
fi
