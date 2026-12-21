#!/bin/bash
# Kept for one version: per-dictionary search objects now call `bd search` themselves; this
# serves one the user edited, which `upgrade` leaves alone: ./search.sh "<query>" "<id>".
cd "$(dirname "$0")" || exit 1
exec ./bd search "$2" "$1"
