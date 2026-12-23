#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"

chmod +x ./bd

# A downloaded workflow is quarantined; clear that so Gatekeeper lets `bd` and the pane run.
xattr -dr com.apple.quarantine . 2> /dev/null || true

./bd prepare-workflow "$@" || echo "setup.sh: bd prepare-workflow failed; continuing" >&2
defaults write com.runningwithcrayons.Alfred experimental.presssecretary -bool YES \
  || echo "setup.sh: defaults write failed; continuing" >&2
# The pane is optional: a missing one must not make every lookup repeat setup.
open -g ./AlfredExtraPane.app || true
