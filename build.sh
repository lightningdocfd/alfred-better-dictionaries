#!/usr/bin/env bash
# Build the Apple-silicon workflow: ./build.sh  ->  <name>.arm64.alfredworkflow
# Build on macOS with the Rust toolchain pinned in bd/rust-toolchain.toml.
set -euo pipefail
cd "$(dirname "$0")"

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

# bd package only empties a folder it built (marked .bd-package) and refuses any other
NAME=$("$packager" package . wfbuild)
cp "$shipped" wfbuild/bd
# Zip beside the old archive and rename over it, so a failed build keeps the previous one.
partial="$NAME.arm64.alfredworkflow.$$.partial"
trap 'rm -f "$partial"' EXIT
rm -f "$partial"
(cd wfbuild && zip -qry "../$partial" . -x .bd-package)
mv -f "$partial" "$NAME.arm64.alfredworkflow"
echo "Built: $NAME.arm64.alfredworkflow"
