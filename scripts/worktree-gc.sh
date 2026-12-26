#!/usr/bin/env bash
# Remove agent worktrees whose work is merged into main, and the scratch build folders that only they used.
# scripts/verify-subset.sh runs it with --remove after every check of main that passed; every removal is a line in
# target/worktree-gc.log (time, worktree or build folder, path, branch, HEAD, size).
# Usage: scripts/worktree-gc.sh             list what would be removed and why the others stay (changes nothing)
#        scripts/worktree-gc.sh --remove    remove them
# Options: --grace-hours N (default 24), --scratch DIR (default /srv/scratch/claude-agents, may be repeated).
#
# A worktree goes only when all of this holds; anything unclear keeps it:
#   1. it is not the main checkout, not a verify slot (target/verify-wt*), and not locked (git worktree lock);
#   2. its HEAD is an ancestor of main: every commit is merged;
#   3. `git status --porcelain` is empty: no modified, staged or untracked file (an untracked symlink is not work);
#   4. every git-ignored file in it can be made again (build output, node_modules, test results, Python caches)
#      or is a symlink; one other ignored file (a capture, a config with keys) keeps the worktree;
#   5. no process works in it: none has its working directory there or names it in its command line or
#      environment, and no cargo run holds the lock of its target folder;
#   6. the grace period is over, counted from the latest of: main took its HEAD (the merge), a file in it last
#      changed, and its HEAD last moved. An agent that has just merged can go on.
# The branch always stays. Checks 2 to 5 run again right before the removal.
#
# A scratch build folder (<scratch>/<name>/target, or <scratch>/<name> itself when it is a build folder) names the
# checkouts it was built from in debug/*.d and in the
# compiled ex-core. It goes when it names at least one agent worktree, every worktree it
# names is gone or goes in this run, it does not name the main checkout, and no cargo run or process uses it.
# Nothing else in the scratch folder is touched.
set -uo pipefail
MAIN=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)") || exit 1
cd "$MAIN" || exit 1
remove=0 grace_h=24 scratch=()
while (( $# )); do
    case $1 in
        --remove) remove=1 ;;
        --dry-run) remove=0 ;;
        --grace-hours) grace_h=$2; shift ;;
        --scratch) scratch+=("$2"); shift ;;
        *) echo "usage: $0 [--remove] [--grace-hours N] [--scratch DIR]..." >&2; exit 2 ;;
    esac
    shift
done
(( ${#scratch[@]} )) || scratch=(/srv/scratch/claude-agents)
LOG=$MAIN/target/worktree-gc.log
mkdir -p "$MAIN/target"
exec 8>"$MAIN/target/worktree-gc.lock"
flock -n 8 || { echo "worktree-gc: another run is in progress"; exit 0; }
now=$(date +%s)
main_head=$(git rev-parse main) || exit 1

# Ignored paths that can be made again. Directories end in "/" (git ls-files --directory).
rebuildable='^(target/|\.snap-out/target/|(.*/)?node_modules/|webmail/(dist|test-results|playwright-report)/|(.*/)?__pycache__/|.*\.pyc|(.*/)?\.pytest_cache/)$'

# The processes of this user with their working directory, command line and environment, read once.
procs=$(mktemp); trap 'rm -f "$procs"' EXIT
for p in /proc/[0-9]*; do
    [[ $p == "/proc/$$" || $p == "/proc/$BASHPID" ]] && continue
    cwd=$(readlink "$p/cwd" 2>/dev/null) || continue
    printf '%s\0%s\0' "$cwd" "$(tr '\0' ' ' < "$p/cmdline" 2>/dev/null)"
    tr '\0' ' ' < "$p/environ" 2>/dev/null
    printf '\n'
done > "$procs" 2>/dev/null
# 0 when a process works in the directory $1.
in_use() { grep -qaF -e "$1/" -e "$1 " "$procs" || grep -qaE "$(printf '%s' "$1" | sed 's/[.[\*^$()+?{|]/\\&/g')(\x00|\$)" "$procs"; }
# 0 when a cargo run holds the build folder $1.
cargo_busy() {
    local l
    for l in "$1"/debug/.cargo-lock "$1"/release/.cargo-lock "$1"/.cargo-lock; do
        [[ -e $l ]] || continue
        flock -n "$l" true 2>/dev/null || return 0
    done
    return 1
}

# Why the worktree $1 (HEAD $2) must stay, on stdout; nothing when it can go. Checks 2 to 5.
keep_reason() {
    local wt=$1 head=$2 st ig
    [[ -d $wt ]] || { echo "its folder is missing (git worktree prune removes the entry)"; return; }
    git merge-base --is-ancestor "$head" "$main_head" 2>/dev/null || { echo "not merged into main"; return; }
    st=$(git -C "$wt" status --porcelain 2>&1) || { echo "git status failed"; return; }
    # An untracked symlink (node_modules or the e2e venv of the main checkout) holds no work.
    st=$(while IFS= read -r l; do [[ $l == '?? '* && -L "$wt/${l:3}" ]] || { [[ -z $l ]] || echo "$l"; }; done <<<"$st")
    [[ -z $st ]] || { echo "uncommitted work: $(wc -l <<<"$st") files, e.g. $(head -n 1 <<<"$st" | cut -c4-)"; return; }
    ig=$(git -C "$wt" ls-files --others --ignored --exclude-standard --directory 2>/dev/null | grep -vE "$rebuildable" |
        while IFS= read -r f; do [[ -L "$wt/${f%/}" ]] || { echo "$f"; break; }; done)
    [[ -z $ig ]] || { echo "an ignored file that cannot be made again: $ig"; return; }
    in_use "$wt" && { echo "a process is working in it"; return; }
    cargo_busy "$wt/target" && { echo "a cargo run holds its target folder"; return; }
}

# When the grace period of the worktree $1 (HEAD $2) started: the latest of the merge into main, the last change
# of a file in it (build output and installed packages aside) and the last move of its HEAD.
since() {
    local wt=$1 head=$2 m t r f
    m=$(git rev-list --first-parent --ancestry-path "$head..$main_head" 2>/dev/null | tail -n 1)
    t=$(git show -s --format=%ct "${m:-$head}")
    r=$(git -C "$wt" reflog show -1 --date=unix --format=%gd HEAD 2>/dev/null | tr -dc 0-9)
    f=$(find "$wt" \( -name target -o -name node_modules -o -name .git -o -name __pycache__ -o -name .venv \) -prune \
        -o -type f -printf '%T@\n' 2>/dev/null | sort -n | tail -n 1 | cut -d. -f1)
    [[ -n $f ]] || f=$now      # unknown: the grace period starts now
    (( ${r:-0} > t )) && t=$r
    (( f > t )) && t=$f
    echo "$t"
}

going=() kept=0 freed=0
wt='' head='' branch='' locked=0
flush() {
    [[ -n $wt ]] || return
    local w=$wt h=$head b=${branch:-detached} why age s
    wt=
    [[ $w == "$MAIN" || $w == "$MAIN"/target/* ]] && return
    if (( locked )); then why="locked"
    else
        why=$(keep_reason "$w" "$h")
        if [[ -z $why ]]; then
            s=$(since "$w" "$h"); age=$(( (now - s) / 3600 ))
            (( now - s >= grace_h * 3600 )) || why="merged or last changed $age h ago, grace period $grace_h h"
        fi
    fi
    if [[ -n $why ]]; then kept=$((kept + 1)); printf 'keep    %-58s %s\n' "${w#"$MAIN"/}" "$why"; return; fi
    s=$(du -sm "$w" 2>/dev/null | cut -f1)
    if (( remove )); then
        why=$(keep_reason "$w" "$h")        # again, right before the removal
        if [[ -n $why ]]; then kept=$((kept + 1)); printf 'keep    %-58s %s\n' "${w#"$MAIN"/}" "$why"; return; fi
        if git worktree remove --force "$w" 2>/dev/null; then
            printf '%s\tworktree\t%s\t%s\t%s\t%s MB\n' "$(date +%F_%T)" "$w" "$b" "$h" "$s" >> "$LOG"
        else
            kept=$((kept + 1)); printf 'keep    %-58s %s\n' "${w#"$MAIN"/}" "git worktree remove failed"; return
        fi
    fi
    going+=("$w"); freed=$((freed + s))
    printf 'remove  %-58s %s, branch %s kept, %s MB\n' "${w#"$MAIN"/}" "${h:0:8}" "$b" "$s"
}
while IFS= read -r line; do
    case $line in
        "worktree "*) flush; wt=${line#worktree }; head=; branch=; locked=0 ;;
        "HEAD "*) head=${line#HEAD } ;;
        "branch "*) branch=${line#branch refs/heads/} ;;
        locked*) locked=1 ;;
    esac
done < <(git worktree list --porcelain; echo "worktree ")
(( remove )) && git worktree prune

# Scratch build folders.
esc_main=$(printf '%s' "$MAIN" | sed 's/[.[\*^$()+?{|]/\\&/g')
for root in "${scratch[@]}"; do
    for tag in "$root"/*/CACHEDIR.TAG "$root"/*/target/CACHEDIR.TAG; do
        [[ -f $tag ]] || continue
        t=$(dirname "$tag"); [[ -d $t/debug || -d $t/release ]] || continue
        named=$(cat "$t"/debug/*.d "$t"/release/*.d "$t"/debug/build/ex-core/*/out/*.rmeta 2>/dev/null | grep -aoE "$esc_main/(\.claude/worktrees/[A-Za-z0-9._-]+/)?(crates|Cargo)" | sort -u)
        why=
        if [[ -z $named ]]; then why="it does not say which checkout it was built from"
        elif grep -qE "^$esc_main/(crates|Cargo)\$" <<<"$named"; then why="built from the main checkout"
        else
            while IFS= read -r n; do
                w=${n%/*}
                [[ -e $w ]] || continue
                hit=0; for g in "${going[@]:-}"; do [[ $g == "$w" ]] && hit=1; done
                (( hit )) || { why="used by the worktree ${w#"$MAIN"/}, which stays"; break; }
            done <<<"$named"
        fi
        [[ -n $why ]] || { cargo_busy "$t" && why="a cargo run holds it"; }
        [[ -n $why ]] || { in_use "$t" && why="a process is using it"; }
        if [[ -n $why ]]; then kept=$((kept + 1)); printf 'keep    %-58s %s\n' "$t" "$why"; continue; fi
        s=$(du -sm "$t" 2>/dev/null | cut -f1)
        if (( remove )); then
            rm -rf "$t" && printf '%s\tbuild folder\t%s\t\t\t%s MB\n' "$(date +%F_%T)" "$t" "$s" >> "$LOG"
        fi
        freed=$((freed + s))
        printf 'remove  %-58s build folder of removed worktrees, %s MB\n' "$t" "$s"
    done
done
if (( remove )); then echo "worktree-gc: removed ${#going[@]} worktrees, kept $kept, freed $freed MB (log: $LOG)"
else echo "worktree-gc: dry run, nothing changed; would free $freed MB, keep $kept. Remove with: scripts/worktree-gc.sh --remove"; fi
