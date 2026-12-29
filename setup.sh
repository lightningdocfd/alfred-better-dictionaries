#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"

chmod +x ./bd

# Clear the download quarantine before running bd.
xattr -dr com.apple.quarantine . 2> /dev/null || true

# A failure is this script's exit status, so the lookup scripts leave .setup-done out and retry.
./bd prepare-workflow "$@"
