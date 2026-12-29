#!/usr/bin/env bash
# Upgrade the installed workflow in place (keeps dictionaries, keywords, hotkeys,
# no re-import) and build the search index for already-imported dictionaries.
#   ./upgrade.sh [workflow folder] [--no-migrate] [--keep-backup]
set -euo pipefail
# stay where the caller is, so that relative paths are found from there. No $(...) around the
# checkout: it would drop a newline that ends the folder's name
case $0 in
/*) repo=${0%/*}/ ;; # not empty for a checkout at /
*/*) repo=./${0%/*} ;; # not an option to anything, whatever its name starts with
*) repo=. ;;
esac
(CDPATH='' cd -P -- "$repo/bd" && cargo build --release --locked --target-dir target)
exec "$repo/bd/target/release/bd" upgrade "$repo" "$@"
