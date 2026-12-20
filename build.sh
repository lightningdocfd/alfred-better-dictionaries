#!/usr/bin/env bash
# Build the Apple-silicon workflow: ./build.sh  ->  <name>.arm64.alfredworkflow
# Needs only Rust (rustup) and, for the extra pane, AlfredExtraPane.app in this folder
# (downloaded from a pinned release and verified against a SHA-256 when missing).
set -euo pipefail
cd "$(dirname "$0")"

PANE_VERSION=0.2.14
PANE_URL="https://github.com/mr-pennyworth/alfred-extra-pane/releases/download/${PANE_VERSION}/AlfredExtraPane.app.zip"
PANE_SHA256=093be1cda8b2092c125d89f278f2379559b51e0224ff8375d3726a27f0c0cd83

(cd bd && cargo build --release --locked --target-dir target)

if [ ! -d AlfredExtraPane.app ]; then
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  curl -fsSL "$PANE_URL" -o "$tmp/aep.zip"
  actual=$(shasum -a 256 "$tmp/aep.zip" | cut -d' ' -f1)
  if [ "$actual" != "$PANE_SHA256" ]; then
    echo "AlfredExtraPane ${PANE_VERSION} checksum mismatch: expected ${PANE_SHA256}, got ${actual}" >&2
    exit 1
  fi
  unzip -q "$tmp/aep.zip" -d "$tmp/x"
  mv "$tmp/x/AlfredExtraPane.app" .
fi
# The pane only looks for Alfred 4/5 in /Applications; point its Alfred 4 slot at Alfred 6 (same
# length) and re-sign, or it reports "installed Alfred version is v0.0.0" on Alfred 6.
PANE=AlfredExtraPane.app/Contents/MacOS/AlfredExtraPane
if grep -aq "/Applications/Alfred 4.app" "$PANE"; then
  perl -0777 -pi -e 's#/Applications/Alfred 4\.app#/Applications/Alfred 6.app#g' "$PANE"
  codesign --force --sign - "$PANE"
fi
rm -f ./*.alfredworkflow
# bd package only empties a folder it built (marked .bd-package); wfbuild is always ours
[ -e wfbuild/.bd-package ] || rm -rf wfbuild
NAME=$(bd/target/release/bd package . wfbuild)
(cd wfbuild && zip -qr "../$NAME.arm64.alfredworkflow" . -x .bd-package)
echo "Built: $NAME.arm64.alfredworkflow"
