#!/usr/bin/env bash
# Build the Apple-silicon workflow: ./build.sh  ->  <name>.arm64.alfredworkflow
# Needs only Rust (rustup, toolchain pinned in bd/rust-toolchain.toml). The extra pane is rebuilt
# into AlfredExtraPane.app every time from a pinned release zip, cached and checked against its
# SHA-256, then repaired with Apple's lipo, strip, plutil and codesign, so build on macOS.
set -euo pipefail
cd "$(dirname "$0")"

PANE_VERSION=0.2.14
PANE_URL="https://github.com/mr-pennyworth/alfred-extra-pane/releases/download/${PANE_VERSION}/AlfredExtraPane.app.zip"
PANE_SHA256=093be1cda8b2092c125d89f278f2379559b51e0224ff8375d3726a27f0c0cd83

# The package is arm64 whatever builds it. `bd package` runs on this machine and copies itself,
# so a host that is not Apple silicon (the Intel CI runner) also builds a bd it can run.
TARGET=aarch64-apple-darwin
HOST=$(rustc -vV | sed -n 's/^host: //p')
if [ "$HOST" = "$TARGET" ]; then
  (cd bd && cargo build --release --locked --target-dir target)
  packager=bd/target/release/bd
  shipped=$packager
else
  (cd bd && cargo build --release --locked --target-dir target)
  (cd bd && cargo build --release --locked --target-dir target --target "$TARGET")
  packager=bd/target/release/bd
  shipped=bd/target/$TARGET/release/bd
fi

tmp=$(mktemp -d)
partial=""
trap 'rm -rf "$tmp" ${partial:+"$partial"}' EXIT

# Replace the local pane only once the new one is wholly beside it, on the same volume.
install_pane() {
  rm -rf AlfredExtraPane.app.new AlfredExtraPane.app.old
  cp -R "$1" AlfredExtraPane.app.new
  # renames only, so the pane is never left half deleted
  [ ! -d AlfredExtraPane.app ] || mv AlfredExtraPane.app AlfredExtraPane.app.old
  mv AlfredExtraPane.app.new AlfredExtraPane.app
  rm -rf AlfredExtraPane.app.old
}

# Only the checked zip is trusted, never an app already on disk.
pane_zip=bd/target/pane/AlfredExtraPane-${PANE_VERSION}.zip
sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
if [ ! -f "$pane_zip" ] || [ "$(sha256 "$pane_zip")" != "$PANE_SHA256" ]; then
  curl -qfsSL "$PANE_URL" -o "$tmp/aep.zip"
  actual=$(sha256 "$tmp/aep.zip")
  if [ "$actual" != "$PANE_SHA256" ]; then
    echo "AlfredExtraPane ${PANE_VERSION} checksum mismatch: expected ${PANE_SHA256}, got ${actual}" >&2
    exit 1
  fi
  mkdir -p bd/target/pane
  mv "$tmp/aep.zip" "$pane_zip"
fi

# Repair and slim a fresh copy of the pane, so a failed step leaves the previous one in place.
unzip -q "$pane_zip" -d "$tmp/pane"
app="$tmp/pane/AlfredExtraPane.app"

# The pane only looks for Alfred 4/5 in /Applications; point its Alfred 4 slot at Alfred 6 (same
# length), or it reports "installed Alfred version is v0.0.0" on Alfred 6.
exe="$app/Contents/MacOS/AlfredExtraPane"
if grep -aq "/Applications/Alfred 4.app" "$exe"; then
  perl -0777 -pi -e 's#/Applications/Alfred 4\.app#/Applications/Alfred 6.app#g' "$exe"
fi

# The release zip holds no symlinks, so Sparkle is stored three times and fails verification.
# Keep Versions/B and link everything else to it, as a framework is laid out.
fw="$app/Contents/Frameworks/Sparkle.framework"
if [ ! -d "$fw/Versions/B" ]; then
  echo "AlfredExtraPane: $fw/Versions/B is missing from the release zip" >&2
  exit 1
fi
rm -rf "$fw/Versions/Current"
ln -s B "$fw/Versions/Current"
for item in "$fw/Versions/B"/*; do
  name=${item##*/}
  [ "$name" = _CodeSignature ] && continue
  rm -rf "${fw:?}/$name"
  ln -s "Versions/Current/$name" "$fw/$name"
done

# Apple silicon only: drop the other architecture, then local symbols.
while IFS= read -r -d '' bin; do
  case "$(file -b "$bin")" in
    *Mach-O*) ;;
    *) continue ;;
  esac
  read -r archs <<<"$(lipo -archs "$bin")" # read drops the trailing space lipo may print
  if [ "$archs" != arm64 ]; then
    lipo "$bin" -thin arm64 -output "$tmp/thin"
    cat "$tmp/thin" >"$bin" # keeps the file mode
  fi
  strip -x "$bin"
done < <(find "$app" -type f -print0)

# The pane's updater must never install anything: a saved preference or "Check for Updates" can
# still start it, so give it a dead feed and a public key whose private half was discarded.
info="$app/Contents/Info.plist"
plutil -replace SUEnableAutomaticChecks -bool NO "$info"
plutil -replace SUAllowsAutomaticUpdates -bool NO "$info"
plutil -replace SUFeedURL -string https://updates.invalid/appcast.xml "$info"
plutil -replace SUPublicEDKey -string o5x8lmKT/kIcPP4s8hlKaB4D9N04U92vjwFYYB99XWE= "$info"

# Every change above breaks the signatures: re-sign from the inside out, the bundle last.
for code in \
  "$app/Contents/Frameworks"/*.dylib \
  "$fw/Versions/B/XPCServices"/*.xpc \
  "$fw/Versions/B/Autoupdate" \
  "$fw/Versions/B/Updater.app" \
  "$fw" \
  "$app"; do
  codesign --force --sign - "$code"
done
codesign --verify --deep --strict "$app"
install_pane "$app"

# bd package only empties a folder it built (marked .bd-package) and refuses any other
NAME=$("$packager" package . wfbuild)
cp "$shipped" wfbuild/bd
# Zip beside the old archive and rename over it, so a failed build keeps the previous one.
partial="$NAME.arm64.alfredworkflow.$$.partial"
rm -f "$partial"
(cd wfbuild && zip -qry "../$partial" . -x .bd-package)
mv -f "$partial" "$NAME.arm64.alfredworkflow"
echo "Built: $NAME.arm64.alfredworkflow"
