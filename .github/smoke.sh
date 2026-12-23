#!/usr/bin/env bash
# Check a packaged workflow: smoke.sh <file.alfredworkflow> [bd to run]
# The second argument stands in for the packaged arm64 bd on a machine that cannot run it.
set -euo pipefail
cd "$(dirname "$0")/.."
WF=$1
RUN=${2:-}
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
unzip -q "$WF" -d "$T/wf"
# `[ ]`, not `[[ ]]`: macOS's bash 3.2 carries on past a failing `[[ ]]` under set -e
[ "$(lipo -archs "$T/wf/bd" | xargs)" = arm64 ]
# every program in the package is arm64 only and validly signed
while IFS= read -r -d '' bin; do
  case "$(file -b "$bin")" in *Mach-O*) [ "$(lipo -archs "$bin" | xargs)" = arm64 ] ;; esac
done < <(find "$T/wf" -type f -print0)
codesign --verify "$T/wf/bd"
codesign --verify --deep --strict "$T/wf/AlfredExtraPane.app"
[ -z "$RUN" ] || cp "$RUN" "$T/wf/bd"
"$T/wf/bd" version
plutil -lint "$T/wf/info.plist"
test -d "$T/wf/AlfredExtraPane.app"
test ! -e "$T/wf/.bd-package"
for f in lookup.sh search.sh sayipa.sh setup.sh; do bash -n "$T/wf/$f"; done
# no Python/uv left in the package
if [ -n "$(find "$T/wf" -maxdepth 1 \( -name '*uv*' -o -name '*pyapp*' -o -name '*.py' \) -print -quit)" ]; then
  echo "Python/uv leftovers in package"; exit 1
fi
# empty-data lookup prints valid Alfred JSON
# (the fresh markers stop it setting up the runner's own dictionaries or opening the pane)
mkdir -p "$T/wfdata"
touch "$T/wfdata/setup.tried" "$T/wfdata/pane.opened"
alfred_workflow_data="$T/wfdata" BD_WORKFLOW_DIR="$T/wf" "$T/wf/bd" lookup "" | plutil -extract items.0 json -o - -
test ! -s "$T/wfdata/setup.tried"  # a setup run would write its attempt count here
# import a made-up dictionary (which also adds its keyword to info.plist) and search it
export alfred_workflow_data="$T/fixture-data" BD_WORKFLOW_DIR="$T/wf"
python3 .github/fixtures/make_dictionary.py "$T"
"$T/wf/bd" import "$T/MadeUp.dictionary"
plutil -lint "$T/wf/info.plist"
touch "$alfred_workflow_data/setup.done" "$alfred_workflow_data/pane.opened"
"$T/wf/bd" lookup glimmerwick > "$T/exact.json"
"$T/wf/bd" lookup snorbitted > "$T/inflected.json"
"$T/wf/bd" search com-example-betterdict-madeup plonkery > "$T/keyword.json"
python3 - "$T" <<'PY'
import json, pathlib, sys

def first(name, title, text):
    row = json.loads(pathlib.Path(sys.argv[1], name).read_text())["items"][0]
    assert row["title"] == title and text in row["subtitle"], row
    assert title in pathlib.Path(row["arg"]).read_text(), row
    return row

row = first("exact.json", "glimmerwick", "only shines on Tuesdays")
assert "[Made Up Dictionary]" in row["subtitle"], row
first("inflected.json", "snorbit", "fold a map")
first("keyword.json", "plonkery", "left-handed teaspoons")
PY
