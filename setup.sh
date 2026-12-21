#!/bin/bash
cd "$(dirname "$0")" || exit 1

set -uo pipefail

chmod +x ./bd || exit 1

function deQuarantine {
  # Clear quarantine silently when the attribute is absent.
  xattr -d com.apple.quarantine "$1" 2> /dev/null || true
}

deQuarantine ./AlfredExtraPane.app
deQuarantine ./bd

./bd prepare-workflow "$@" || echo "setup.sh: bd prepare-workflow failed; continuing" >&2
defaults write com.runningwithcrayons.Alfred experimental.presssecretary -bool YES
open ./AlfredExtraPane.app
