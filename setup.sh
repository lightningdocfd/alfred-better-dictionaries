#!/bin/bash
cd "$(dirname "$0")" || exit 1

set -uo pipefail

# Keep a copy of the original 'factory-version' workflow; concurrent first runs
# copy to a private temp name and `mv -n` it into place, so the first one wins.
# Factory reset passes --no-orig: a copy made then would be of the edited plist.
if [ "${1:-}" != "--no-orig" ] && [ ! -f info.plist.orig ]; then
  tmp=$(mktemp "info.plist.orig.XXXXXX") && cp info.plist "$tmp" \
    && mv -n "$tmp" info.plist.orig
  [ -z "${tmp:-}" ] || rm -f "$tmp"
fi

chmod +x ./bd

function deQuarantine {
  # If the extended attribute doesn't exist, don't bother
  # printing the error "No such xattr...", as those messages
  # can be mistaken as "errors".
  xattr -d com.apple.quarantine "$1" 2> /dev/null || true
}

deQuarantine ./AlfredExtraPane.app
deQuarantine ./bd

mkdir -p "${alfred_workflow_data:-/dev/null}" 2> /dev/null || true

defaults write com.runningwithcrayons.Alfred experimental.presssecretary -bool YES
open ./AlfredExtraPane.app

# Stop a search server left over from versions before 0.5, only if this workflow has a trace of it
if [ -e alfred-dict-server ] || [ -e "${alfred_workflow_data:-/nonexistent}/server.pid" ]; then
  killall -q alfred-dict-server 2> /dev/null || true
fi
