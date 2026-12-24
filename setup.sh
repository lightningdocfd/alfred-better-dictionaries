#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"

chmod +x ./bd

# Clear the download quarantine before running bd.
xattr -dr com.apple.quarantine . 2> /dev/null || true

./bd prepare-workflow "$@" || echo "setup.sh: bd prepare-workflow failed; continuing" >&2
