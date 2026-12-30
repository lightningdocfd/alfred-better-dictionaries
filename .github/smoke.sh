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
[ -z "$RUN" ] || cp "$RUN" "$T/wf/bd"
"$T/wf/bd" version
plutil -lint "$T/wf/info.plist"
test -f "$T/wf/lookup.alfredui/ui.json"
test -x "$T/wf/lookup.alfredui/ui.sh"
test ! -e "$T/wf/AlfredExtraPane.app"
test ! -e "$T/wf/extra-pane-config.json"
test ! -e "$T/wf/.bd-package"
for f in lookup.sh search.sh sayipa.sh setup.sh lookup.alfredui/ui.sh; do bash -n "$T/wf/$f"; done
# no Python/uv left in the package
if [ -n "$(find "$T/wf" -maxdepth 1 \( -name '*uv*' -o -name '*pyapp*' -o -name '*.py' \) -print -quit)" ]; then
  echo "Python/uv leftovers in package"; exit 1
fi
# A fresh retry marker keeps this lookup from importing the runner's dictionaries.
mkdir -p "$T/wfdata"
touch "$T/wfdata/setup.tried" "$T/wf/.setup-ok"
alfred_workflow_data="$T/wfdata" BD_WORKFLOW_DIR="$T/wf" "$T/wf/bd" ui "" |
  tee "$T/initial.json" | plutil -extract update.ids.results.data.src.0 json -o - -
(
  cd "$T/wf/lookup.alfredui"
  alfred_workflow_data="$T/wfdata" BD_WORKFLOW_DIR="$T/wf" ./ui.sh ' d: "café" '
) > "$T/changed.json"
test ! -s "$T/wfdata/setup.tried"
# import a made-up dictionary (which also adds its keyword to info.plist) and search it
export alfred_workflow_data="$T/fixture-data" BD_WORKFLOW_DIR="$T/wf"
python3 .github/fixtures/make_dictionary.py "$T"
"$T/wf/bd" import "$T/MadeUp.dictionary"
plutil -lint "$T/wf/info.plist"
touch "$alfred_workflow_data/setup.done" "$alfred_workflow_data/setup.tried"
(cd "$T/wf/lookup.alfredui" && ./ui.sh glimmerwick) > "$T/exact.json"
"$T/wf/bd" ui snorbitted > "$T/inflected.json"
dict_id=com-example-betterdict-madeup "$T/wf/bd" ui plonkery > "$T/scoped.json"
"$T/wf/bd" search com-example-betterdict-madeup plonkery > "$T/legacy.json"
python3 - "$T" <<'PY'
import fcntl, json, os, pathlib, subprocess, sys

def response(name):
    return json.loads(pathlib.Path(sys.argv[1], name).read_text())

setup_pulse = {
    "src": "./ui.sh", "args": ["{var:bd_query}", "{var:bd_rows}"], "intervalmode": "regular", "interval": 1,
}
for name, query in [("initial.json", ""), ("changed.json", ' d: "café" ')]:
    result = response(name)
    assert result["variables"]["bd_query"] == query, result
    assert result["pulse"] == setup_pulse, result

def first(name, query, title, text):
    result = response(name)
    assert result["variables"]["bd_query"] == query, result
    assert result["pulse"]["interval"] == 0, result
    row = result["update"]["ids"]["results"]["data"]["src"][0]
    assert row["title.text"] == title and text in row["subtitle.text"], row
    assert title in pathlib.Path(row["page"]).read_text(), row
    assert title in pathlib.Path(row["open"]).read_text(), row

first("exact.json", "glimmerwick", "glimmerwick", "only shines on Tuesdays")
first("inflected.json", "snorbitted", "snorbit", "fold a map")
first("scoped.json", "plonkery", "plonkery", "left-handed teaspoons")
legacy = response("legacy.json")["items"][0]
assert legacy["title"] == "plonkery" and "left-handed teaspoons" in legacy["subtitle"], legacy

def run_bd(*args, scope=""):
    bd = pathlib.Path(os.environ["BD_WORKFLOW_DIR"], "bd")
    return json.loads(subprocess.check_output([bd, *args], env=dict(os.environ, dict_id=scope)))

scopes = [("exact.json", "glimmerwick", ""), ("scoped.json", "plonkery", "com-example-betterdict-madeup")]
lookup = run_bd("lookup", "glimmerwick")
with pathlib.Path(os.environ["alfred_workflow_data"], "setup.lock").open("r+") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    for name, query, scope in scopes:
        expected = response(name)
        expected["pulse"] = setup_pulse
        result = run_bd("ui", query, scope=scope)
        assert result == expected, result
    assert run_bd("lookup", "glimmerwick") == lookup
for name, query, scope in scopes:
    result = run_bd("ui", query, scope=scope)
    assert result == response(name), result
PY
