#!/usr/bin/env bash
# Upgrade the installed workflow in place (keeps dictionaries, keywords, hotkeys,
# no re-import) and build the search index for already-imported dictionaries.
#   ./upgrade.sh [workflow folder] [--no-migrate] [--keep-backup]
set -euo pipefail
# stay where the caller is, so that a relative workflow folder is found from there
repo=$(CDPATH='' cd -- "$(dirname "$0")" && pwd)
(cd "$repo/bd" && cargo build --release --locked --target-dir target)
exec "$repo/bd/target/release/bd" upgrade "$repo" "$@"
