#!/usr/bin/env bash
# Verify a subset of uncommitted changes in a clean worktree of HEAD (other agents' unfinished work left out).
# Usage: scripts/verify-subset.sh <path or path=file>...   Leaves the worktree's Cargo.lock at $WT/Cargo.lock for committing.
# One run at a time on the machine (a lock), always in the same checkout path and the main checkout's target/verify,
# so every run reuses the previous run's build instead of compiling the workspace again.
set -uo pipefail
ROOT=$(git rev-parse --show-toplevel); cd "$ROOT"
# The main checkout: it holds the e2e venv (git-ignored) and the shared build directory.
MAIN=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")
PY=$ROOT/tests/e2e/.venv/bin/python
[[ -x "$PY" ]] || PY=$MAIN/tests/e2e/.venv/bin/python
OUT=${WT:-/tmp/exmail/wt-verify}
mkdir -p "$MAIN/target"
# VERIFY_SLOTS runs at a time, each in its own slot: a fixed checkout path and build directory per slot (cargo's
# fingerprints hold absolute paths, a new path would rebuild every workspace crate), so each slot reuses its previous
# build. Slot 1 keeps the original lock and paths, so older copies of this script still share it safely.
SLOTS=${VERIFY_SLOTS:-2}; SLOT=
while [[ -z "$SLOT" ]]; do
    for i in $(seq 1 "$SLOTS"); do
        sfx=$([[ $i == 1 ]] || echo "-$i")
        exec 9>"$MAIN/target/verify$sfx.lock"
        if flock -n 9; then SLOT=$i; break; fi
        exec 9>&-
    done
    [[ -n "$SLOT" ]] || sleep 5
done
SECONDS=0
WT=$MAIN/target/verify-wt$sfx
git worktree remove --force "$WT" 2>/dev/null; rm -rf "$WT"; git worktree prune
git worktree add -q --detach "$WT" HEAD
# An argument `path=file` puts `file` at `path` instead of the working-tree copy (to verify part of a file that
# another job is still editing).
for f in "$@" Cargo.lock; do
    if [[ "$f" == *=* ]]; then mkdir -p "$WT/$(dirname "${f%%=*}")"; cp "${f#*=}" "$WT/${f%%=*}"; continue; fi
    mkdir -p "$WT/$(dirname "$f")"
    rsync -rl --exclude target --exclude node_modules --exclude dist --exclude test-results --exclude playwright-report "$f" "$WT/$(dirname "$f")/"
done
# The web mail client (webmail/): built and tested with npm only when one of its files changed. Until then the
# crates are built and tested with the committed placeholder page (no webmail/dist), as in any checkout without npm.
webmail=0
for f in "$@"; do [[ "${f%%=*}" == webmail || "${f%%=*}" == webmail/* ]] && webmail=1; done
# Fresh mtimes for the copied files only: the shared target dir must not treat them as older than its previous builds.
find "$WT" -path "$WT/.git" -prune -o -type f -newer "$WT/.git" -print0 | xargs -0 -r touch
cd "$WT"; export CARGO_TARGET_DIR=$MAIN/target/verify$sfx
# A run's own job counts, not the caller's: agents limit their own builds (e.g. CARGO_BUILD_JOBS=6), and that limit
# must not slow the verify runs everyone queues for. Other jobs still build meanwhile, so not every core.
export RUST_TEST_THREADS=${VERIFY_TEST_THREADS:-16} CARGO_BUILD_JOBS=${VERIFY_JOBS:-16}
# The e2e folders of this run go under a private TMPDIR: with two slots, the other run's e2e folders are in use.
e2e_tmp=$(mktemp -d /tmp/verify-e2e.XXXXXX)
# Only the crates the change can affect (the changed ones and every crate depending on them); a change to the
# workspace manifest, the lock file or the toolchain tests everything, a docs-only change no crate.
mapfile -t affected < <(python3 "$WT/scripts/verify-affected.py" "$@")
if [[ "${affected[0]:-}" == ALL ]]; then scope=(--workspace); else scope=(); for p in "${affected[@]}"; do scope+=(-p "$p"); done; fi
echo "slot $SLOT; tests: ${scope[*]:-none}"
if (( ${#scope[@]} )); then
    # cargo-nextest: every test in its own process, all test binaries at once (6-7x faster than cargo test here,
    # and a test cannot pass only because another test in the same process set shared state). Doc tests, which
    # nextest does not run, separately.
    t=$( { cargo nextest run "${scope[@]}" --no-fail-fast --no-tests=pass --test-threads "$RUST_TEST_THREADS" 2>&1
           mapfile -t libs < <(python3 "$WT/scripts/verify-affected.py" --libs "$@")
           if (( ${#libs[@]} )); then cargo test -q $(printf -- '-p %s ' "${libs[@]}") --doc 2>&1; fi; } \
        | grep -vE '^ +(PASS|SKIP|START|SLOW) ' | grep -E 'Summary \[|test result|panicked|^error' \
        | awk '/Summary \[/{if (match($0, /[0-9]+ passed/)) p+=substr($0, RSTART, RLENGTH)+0; if (match($0, /[0-9]+ failed/)) f+=substr($0, RSTART, RLENGTH)+0; next}
               /test result/{p+=$4; f+=$6; next} {print} END {print "tests: " p " passed, " f " failed"}')
else
    t="tests: 0 passed, 0 failed (no crate changed)"
fi
echo "$t"; t_test=$SECONDS
c=$(cargo clippy -q --workspace --all-targets 2>&1 | grep -cE '^(warning|error)')
echo "clippy findings: $c"; t_clippy=$SECONDS
# After the crate tests (which use the placeholder): install, build (webmail/dist, embedded by the e2e build of
# exmail below) and unit-test the client. npm needs the network, so outside the e2e network namespace.
if (( webmail )); then
    w=$( (cd webmail && timeout 900 npm ci --no-audit --no-fund --loglevel=error && timeout 600 npm run build && timeout 300 npm test) 2>&1 \
        | grep -E 'Tests +[0-9]|Test Files|FAIL|ERR!|error TS|[Ee]rror:' | tail -n 20)
    w_status=$?
    echo "webmail npm: ${w:-no result line}"
fi
# Own network namespace: other jobs' test servers on the fixed e2e ports can't interfere.
e=$(cargo build -q -p exmail && TMPDIR=$e2e_tmp unshare -rn bash -c 'ip link set lo up; timeout 300 "$0" tests/e2e/run.py "$1/debug/exmail"' "$PY" "$CARGO_TARGET_DIR" 2>&1 | grep -E 'FAIL|passed|Traceback' || echo "e2e: no result line")
echo "$e"
# The client end to end (webmail/tests/e2e) against the exmail just built, which embeds webmail/dist. Its own free
# port, outside the namespace: Chromium refuses to run as the namespace's root without --no-sandbox.
ok_web=1
if (( webmail )); then
    if [[ ${w_status:-1} == 0 && -f webmail/dist/index.html ]]; then
        pw=$( (cd webmail && EXMAIL_BIN=$CARGO_TARGET_DIR/debug/exmail TMPDIR=$e2e_tmp timeout 900 npx playwright test) 2>&1 \
            | grep -E '[0-9]+ (passed|failed|flaky)|Error:|✘' | head -n 20)
        echo "webmail e2e: ${pw:-no result line}"
        [[ "$pw" =~ [0-9]+\ passed && ! "$pw" =~ (failed|flaky|Error:|✘) ]] || ok_web=0
    else
        echo "webmail e2e: skipped, npm build or unit tests failed"; ok_web=0
    fi
fi
echo "seconds: tests $t_test, clippy $((t_clippy - t_test)), e2e $((SECONDS - t_clippy)), total $SECONDS"
# Remove only this run's e2e folders.
rm -rf "$e2e_tmp"
# The caller's $WT keeps the Cargo.lock of the verified tree.
mkdir -p "$OUT" && cp "$WT/Cargo.lock" "$OUT/Cargo.lock"
# One verdict line at the end, so a failure printed above cannot be missed.
ok_e2e=0; if [[ "$e" =~ ^([0-9]+)/([0-9]+)\ passed ]] && [[ ${BASH_REMATCH[1]} == "${BASH_REMATCH[2]}" ]]; then ok_e2e=1; fi
if [[ "$t" == *" 0 failed"* && "$t" != *panicked* && "$t" != *"error"* && "$c" == 0 && $ok_e2e == 1 && $ok_web == 1 ]]; then
    echo "VERDICT: PASS"
else
    echo "VERDICT: FAIL"; exit 1
fi
