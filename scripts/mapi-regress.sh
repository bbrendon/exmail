#!/usr/bin/env bash
# MAPI regression check without builds exmail (debug), replays curated LAB (Exchange SE) Outlook sessions
# against it and reports every response difference that is not an expected volatile one.
#
# Usage: scripts/mapi-regress.sh [-v] [--only case1,case2] [--no-build]
# Cases: $MAPI_REGRESS_DIR/cases/<name>/{case.txt,lab.txt} (default MAPI_REGRESS_DIR = scratch/mapi-regress of the main
# checkout; git-ignored: the dumps hold mailbox content). Layout and comparison rules: tests/live/mapi_regress.py.
# Expected differences: tests/live/mapi_regress.ignore (global) and the case's `ignore =` file.
# Exit status: 0 = all cases OK, 1 = real differences, 2 = no cases / build failed.
set -uo pipefail
ROOT=$(git rev-parse --show-toplevel)
cd "$ROOT"
# the main checkout holds scratch/ and the e2e virtualenv (a worktree has neither)
COMMON=$(git rev-parse --path-format=absolute --git-common-dir)
MAIN=$(dirname "$COMMON")
DIR=${MAPI_REGRESS_DIR:-$MAIN/scratch/mapi-regress}
PY=${PYTHON:-$MAIN/tests/e2e/.venv/bin/python}
[ -x "$PY" ] || PY=python3
build=1
args=()
for a in "$@"; do
    case "$a" in
        --no-build) build=0 ;;
        *) args+=("$a") ;;
    esac
done
if [ $build = 1 ]; then cargo build -q -p exmail || { echo "build failed"; exit 2; }; fi
exec "$PY" tests/live/mapi_regress.py --bin "${CARGO_TARGET_DIR:-$ROOT/target}/debug/exmail" --cases "$DIR/cases" --out "$DIR/out" "${args[@]}"
