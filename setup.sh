#!/bin/bash
cd "$(dirname "$0")" || exit 1

set -uo pipefail

chmod +x ./bd || exit 1

# A downloaded workflow is quarantined; clear that so Gatekeeper lets `bd` and the pane run.
xattr -dr com.apple.quarantine . 2> /dev/null || true

./bd prepare-workflow "$@" || echo "setup.sh: bd prepare-workflow failed; continuing" >&2
defaults write com.runningwithcrayons.Alfred experimental.presssecretary -bool YES
open ./AlfredExtraPane.app
