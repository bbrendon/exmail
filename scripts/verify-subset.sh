#!/usr/bin/env bash
# Verify a subset of uncommitted changes in a clean checkout of HEAD (other agents' unfinished work left out).
# Usage: scripts/verify-subset.sh [--fresh] <path or path=file>...
# Leaves the checked tree's Cargo.lock at $WT/Cargo.lock for committing.
# VERIFY_SLOTS runs at a time on the machine, each in a slot: a checkout (target/verify-wt*) and a build folder
# (target/verify*) that stay. Git brings the slot's checkout to HEAD in place, so only files whose content differs
# get a new time and cargo rebuilds only the crates that changed since the slot's last run.
# --fresh makes the checkout anew instead: every file is new and cargo rebuilds every crate of the workspace.
# `scripts/vm.sh deploy` uses it. A pass of `--fresh Cargo.lock` (every test) on a tree that is exactly HEAD is
# recorded in target/verify-fresh-passes.tsv. VERIFY_SLOT=<n> waits for that slot instead of taking the first free one.
set -uo pipefail
fresh=0; if [[ ${1:-} == --fresh ]]; then fresh=1; shift; fi
ROOT=$(git rev-parse --show-toplevel); cd "$ROOT"
# The main checkout: it holds the e2e venv (git-ignored) and the shared build directory.
MAIN=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")
PY=$ROOT/tests/e2e/.venv/bin/python
[[ -x "$PY" ]] || PY=$MAIN/tests/e2e/.venv/bin/python
OUT=${WT:-/tmp/exmail/wt-verify}
# The output must not be redirected into the checkout (`> v.txt`): the file stays behind as untracked work, and
# scripts/worktree-gc.sh then never removes the worktree. A file under target/ or outside the checkout is fine.
out_file=$(readlink /proc/$$/fd/1 2>/dev/null)
if [[ -f $out_file && $out_file == "$ROOT"/* && $out_file != "$ROOT"/target/* ]] && ! git check-ignore -q "$out_file"; then
    [[ -s $out_file ]] || rm -f "$out_file"      # the empty file this redirect just made
    echo "verify-subset: the output file $out_file is inside the checkout; redirect it to your scratch directory instead (nothing was checked)" >&2
    exit 2
fi
mkdir -p "$MAIN/target"
# Slot 1 keeps the original lock and paths, so older copies of this script still share it safely.
SLOTS=${VERIFY_SLOTS:-2}; SLOT=
while [[ -z "$SLOT" ]]; do
    for i in ${VERIFY_SLOT:-$(seq 1 "$SLOTS")}; do
        sfx=$([[ $i == 1 ]] || echo "-$i")
        exec 9>"$MAIN/target/verify$sfx.lock"
        if flock -n 9; then SLOT=$i; break; fi
        exec 9>&-
    done
    [[ -n "$SLOT" ]] || sleep 5
done
SECONDS=0
WT=$MAIN/target/verify-wt$sfx
head=$(git rev-parse HEAD)
# The slot's checkout, brought to HEAD by git alone. Nothing here copies a file with its old time: cargo decides by
# file time, and a changed file that kept an old time would not be compiled again.
#  1. `git checkout -f` writes the files that differ from HEAD (new time), removes the ones HEAD does not have
#     and leaves the others alone;
#  2. `git clean -ffdx` removes every untracked and ignored leftover (webmail/dist, node_modules, files of an
#     interrupted run, ...). The build folder is outside the checkout and stays;
#  3. the proof: every file of the checkout is hashed into a new, empty index (so git's remembered file times play
#     no part), and the tree that gives must be HEAD's tree. If it is not, the checkout is made anew.
# The tree of the checkout's files as they are now, by content: all hashed into a new, empty index.
wt_tree() {
    local gd; gd=$(git -C "$WT" rev-parse --absolute-git-dir) && rm -f "$gd/verify-index" || return 1
    GIT_INDEX_FILE=$gd/verify-index git -C "$WT" add -A . 2>/dev/null && GIT_INDEX_FILE=$gd/verify-index git -C "$WT" write-tree
}
inplace() {
    (( fresh )) && return 1
    local tree
    [[ -e $WT/.git && $(git -C "$WT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null) == "$(git rev-parse --path-format=absolute --git-common-dir)" ]] || return 1
    git -C "$WT" checkout -q -f --detach "$head" 2>/dev/null && git -C "$WT" clean -q -ffdx || return 1
    tree=$(wt_tree) || return 1
    [[ $tree == "$(git rev-parse "$head^{tree}")" && $(git -C "$WT" rev-parse HEAD) == "$head" && -z $(git -C "$WT" status --porcelain --ignored 2>&1) ]]
}
# The tree the slot built last (for the run log: what differs from it is what this run has to rebuild).
prev=$(git -C "$WT" rev-parse --short=8 HEAD 2>/dev/null || echo none)
if inplace; then mode=inplace
else
    mode=fresh
    git worktree remove --force "$WT" 2>/dev/null; rm -rf "$WT"; git worktree prune
    git worktree add -q --detach "$WT" "$head" || { echo "verify-subset: no checkout at $WT"; echo "VERDICT: FAIL"; exit 1; }
fi
# The files to verify, from the working tree. rsync compares by content (-c) and writes only what differs, with
# the time of the write (never -t or -a); a path that is gone from the working tree goes from the checkout, and a
# directory is mirrored (--delete), so removed and renamed files are removed here too.
# An argument `path=file` puts `file` at `path` instead of the working-tree copy (to verify part of a file that
# another job is still editing).
for f in "$@" Cargo.lock; do
    if [[ "$f" == *=* ]]; then
        mkdir -p "$WT/$(dirname "${f%%=*}")"; cmp -s "${f#*=}" "$WT/${f%%=*}" || cp "${f#*=}" "$WT/${f%%=*}"; continue
    fi
    f=${f%/}
    if [[ ! -e $f && ! -L $f ]]; then rm -rf "${WT:?}/$f"; continue; fi
    mkdir -p "$WT/$(dirname "$f")"
    rsync -rlc --delete --exclude target --exclude node_modules --exclude dist --exclude test-results --exclude playwright-report "$f" "$WT/$(dirname "$f")/"
done
# Is the tree to check exactly the commit (no working file differed from it)? Only then can a pass be recorded
# for the commit (see the end).
exact=0; if (( fresh )) && [[ $(wt_tree) == "$(git rev-parse "$head^{tree}")" ]]; then exact=1; fi
# The web mail client (webmail/): built and tested with npm only when one of its files changed. Until then the
# crates are built and tested with the committed placeholder page (no webmail/dist), as in any checkout without npm.
webmail=0
for f in "$@"; do [[ "${f%%=*}" == webmail || "${f%%=*}" == webmail/* ]] && webmail=1; done
cd "$WT"; export CARGO_TARGET_DIR=$MAIN/target/verify$sfx
# A run's own job counts, not the caller's: agents limit their own builds (e.g. CARGO_BUILD_JOBS=6), and that limit
# must not slow the verify runs everyone queues for. Other jobs still build meanwhile, so not every core.
export RUST_TEST_THREADS=${VERIFY_TEST_THREADS:-16} CARGO_BUILD_JOBS=${VERIFY_JOBS:-16}
# The e2e folders of this run go under a private TMPDIR: with two slots, the other run's e2e folders are in use.
e2e_tmp=$(mktemp -d /tmp/verify-e2e.XXXXXX)
# Only the crates the change can affect (the changed ones and every crate depending on them); a change to the
# workspace manifest, the lock file or the toolchain tests everything, a docs-only change no crate.
mapfile -t affected < <(python3 "$WT/scripts/verify-affected.py" "$@")
# Every cargo call below selects the whole workspace with its dev-dependencies, and only the tests to run are
# narrowed (a nextest filter). Cargo resolves the features of shared dependencies (sqlx, tokio, hyper, ...) from the
# selected packages: with `-p <affected>` here, `--workspace` for clippy and `-p exmail` for the e2e binary, each
# selection built its own variant of those dependencies and of every crate above them, so a run recompiled most of
# the workspace instead of reusing the slot's build, and the slot grew by several GB per run.
if [[ "${affected[0]:-}" == ALL ]]; then scope=(--workspace)
elif (( ${#affected[@]} )); then scope=(--workspace -E "$(printf 'package(=%s) + ' "${affected[@]}" | sed 's/ + $//')")
else scope=(); fi
echo "slot $SLOT ($mode); tests: ${affected[*]:-none}"
if (( ${#scope[@]} )); then
    # cargo-nextest: every test in its own process, all test binaries at once (6-7x faster than cargo test here,
    # and a test cannot pass only because another test in the same process set shared state). Doc tests, which
    # nextest does not run, separately. Only their `test result` lines start a line: the indented one in the output of a
    # failed nextest test is that test again.
    t=$( { cargo nextest run "${scope[@]}" --no-fail-fast --no-tests=pass --test-threads "$RUST_TEST_THREADS" 2>&1
           cargo test -q --workspace --doc 2>&1; } \
        | grep -vE '^ +(PASS|SKIP|START|SLOW) ' | grep -E 'Summary \[|^test result|panicked|^ +(FAIL|TIMEOUT|SIG[A-Z]+) \[|^error' \
        | awk '/Summary \[/{if (match($0, /[0-9]+ passed/)) p+=substr($0, RSTART, RLENGTH)+0; if (match($0, /[0-9]+ failed/)) f+=substr($0, RSTART, RLENGTH)+0; next}
               /^test result/{p+=$4; f+=$6; next} {print} END {print "tests: " p " passed, " f " failed"}')
else
    t="tests: 0 passed, 0 failed (no crate changed)"
fi
echo "$t"; t_test=$SECONDS
c=$(cargo clippy -q --workspace --all-targets 2>&1 | grep -cE '^(warning|error)')
echo "clippy findings: $c"
t_clippy=$SECONDS
# (The packages scripts/vm.sh deploys are checked on their own, without the features of dev-dependencies, by
# `scripts/vm.sh deploy` before it builds, not here: that check compiled every changed crate once more per run.)
# After the crate tests (which use the placeholder): install, build (webmail/dist, embedded by the e2e build of
# exmail below) and unit-test the client. npm needs the network, so outside the e2e network namespace.
if (( webmail )); then
    w=$( (cd webmail && timeout 900 npm ci --no-audit --no-fund --loglevel=error && timeout 600 npm run build && timeout 300 npm test) 2>&1 \
        | grep -E 'Tests +[0-9]|Test Files|FAIL|ERR!|error TS|[Ee]rror:' | tail -n 20)
    w_status=$?
    echo "webmail npm: ${w:-no result line}"
fi
# The e2e binary: the workspace's binaries with the test targets selected, so the same features as the test run
# (already built by it), not a second build of everything for `-p exmail` alone.
# Own network namespace: other jobs' test servers on the fixed e2e ports can't interfere.
e=$(cargo build -q --workspace --bins --tests && TMPDIR=$e2e_tmp unshare -rn bash -c 'ip link set lo up; timeout 300 "$0" tests/e2e/run.py "$1/debug/exmail"' "$PY" "$CARGO_TARGET_DIR" 2>&1 | grep -E 'FAIL|passed|Traceback' || echo "e2e: no result line")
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
t_done=$SECONDS
echo "seconds: tests $t_test, clippy $((t_clippy - t_test)), e2e $((t_done - t_clippy)), total $t_done"
# Remove only this run's e2e folders.
rm -rf "$e2e_tmp"
# The caller's $WT keeps the Cargo.lock of the verified tree.
mkdir -p "$OUT" && cp "$WT/Cargo.lock" "$OUT/Cargo.lock"
# One verdict line at the end, so a failure printed above cannot be missed.
ok_e2e=0; if [[ "$e" =~ ^([0-9]+)/([0-9]+)\ passed ]] && [[ ${BASH_REMATCH[1]} == "${BASH_REMATCH[2]}" ]]; then ok_e2e=1; fi
verdict=FAIL
if [[ "$t" == *" 0 failed"* && "$t" != *panicked* && "$t" != *"error"* && "$c" == 0 && $ok_e2e == 1 && $ok_web == 1 ]]; then verdict=PASS; fi
# Builds that the last runs in this slot did not use go, so the build directory stops growing
# (scripts/verify-prune.sh). The builds this run used: cargo names every artifact of the three commands above, in
# seconds since all of them are built. Only after a run that passed and built the tests, so the list is complete.
used=
if [[ $verdict == PASS ]] && (( ${#scope[@]} )); then
    used=$(mktemp)
    { cargo test -q --workspace --no-run --message-format=json; cargo clippy -q --workspace --all-targets --message-format=json
      cargo build -q --workspace --bins --tests --message-format=json; } 2>/dev/null \
        | grep -oE 'debug/build/[^/"]+/[0-9a-f]{16}/' | sed -E 's|^debug/build/||; s|/$||' > "$used"
    # Programs and examples are named by their copy in debug/, a hard link into the build that made it.
    for f in "$CARGO_TARGET_DIR"/debug/* "$CARGO_TARGET_DIR"/debug/examples/*; do
        [[ -f "$f" && -x "$f" ]] && find "$CARGO_TARGET_DIR/debug/build" -mindepth 4 -maxdepth 4 -samefile "$f"
    done | sed -nE 's|.*/debug/build/([^/]+/[0-9a-f]{16})/.*|\1|p' >> "$used"
fi
"$ROOT/scripts/verify-prune.sh" "$CARGO_TARGET_DIR" $used || true
[[ -z "$used" ]] || rm -f "$used"
# One line per run in target/verify-runs.tsv (analysis/121-build-time-and-disk.md reads it): the times, how many
# the checkout mode, branch and checkout folder of the caller (which agent: many check uncommitted work on a HEAD
# that is a commit of main), the HEAD the slot built before and the crates of the named files, how many
# builds of ex-store's library the slot holds (2 is right: tests and binaries, clippy; more means
# the cargo calls of a run stopped sharing a build) and the free disk space.
# The crates the named files are in (scripts/verify-report.py: which crates cause the rebuilding).
touched=$(for f in "$@"; do f=${f%%=*}; [[ $f == crates/?* ]] && { f=${f#crates/}; echo "${f%%/*}"; }; done | sort -u | paste -sd, -)
variants=$(find "$CARGO_TARGET_DIR"/debug/build/ex-store/*/fingerprint -name lib-ex_store.json 2>/dev/null | wc -l)
printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$(date +%F_%T)" "$SLOT" "$(git rev-parse --short HEAD)" "${#affected[@]}" \
    "$t_test" "$((t_clippy - t_test))" "$((t_done - t_clippy))" "$t_done" "$verdict" \
    "$variants	$(df -BG --output=avail "$MAIN" | tail -n 1 | tr -dc 0-9)	$mode	$(git -C "$ROOT" symbolic-ref -q --short HEAD || echo detached)	$(basename "$ROOT")	$prev	${touched:--}" >> "$MAIN/target/verify-runs.tsv" 2>/dev/null || true
# A commit that passed with everything rebuilt and every test run: `--fresh`, the whole workspace, and a checked
# tree that is the commit itself. `scripts/vm.sh deploy` does not repeat the check for such a commit.
if [[ $verdict == PASS && $exact == 1 && $mode == fresh && ${affected[0]:-} == ALL ]]; then
    printf '%s\t%s\t%s\t%s\n' "$head" "$(date +%F_%T)" "$SLOT" "${t##*tests: }" >> "$MAIN/target/verify-fresh-passes.tsv"
    echo "recorded: $head passed a full --fresh check"
fi
# After a check of main that passed: agent worktrees that are merged, clean, idle and past their grace period go,
# with the scratch build folders only they used (scripts/worktree-gc.sh; every removal in target/worktree-gc.log).
if [[ $verdict == PASS && $ROOT == "$MAIN" && $(git -C "$ROOT" symbolic-ref -q --short HEAD) == main ]]; then
    "$ROOT/scripts/worktree-gc.sh" --remove 2>&1 | tee -a "$MAIN/target/worktree-gc.out" | tail -n 1 || true
fi
echo "VERDICT: $verdict"; [[ $verdict == PASS ]]
