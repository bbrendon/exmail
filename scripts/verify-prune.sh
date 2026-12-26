#!/usr/bin/env bash
# Deletes the builds that the last runs of scripts/verify-subset.sh in a slot did not use, from the slot's build
# directory. Cargo never removes a build it no longer needs (another feature set, an older dependency version, a
# crate that is gone), and the slots grew to 100 GB.
# Usage: verify-prune.sh <build directory> [<file listing the builds this run used>]
# The caller holds the slot's lock, so nothing else reads or writes the build directory meanwhile.
#
# By use, not by file times: verify-subset.sh asks cargo which builds its commands use (the artifact paths of
# `--message-format=json`) and passes the list. The lists of the last KEEP runs are kept in <build directory>/.live;
# a build under debug/build/<crate>/<hash> that is in none of them goes. Deleting too much only costs a rebuild.
# A run that passes no list (it failed, or built no tests) deletes nothing.
set -uo pipefail
shopt -s nullglob
KEEP=${VERIFY_PRUNE_KEEP:-6}
B=$1/debug/build; L=$1/.live; new=${2:-}
[[ -d "$B" && ! -L "$B" ]] || exit 0
mkdir -p "$L"
I=$1/debug/incremental
if [[ -n "$new" && -s "$new" ]]; then
    # A run number, not a time: the lists are ordered by the runs that wrote them.
    last=$(ls "$L" | grep -E '^[0-9]+$' | sort -n | tail -n 1); run=$(( ${last:-0} + 1 ))
    grep -E '^[^/]+/[0-9a-f]{16}$' "$new" | sort -u > "$L/$run"
    # The incremental compilation state (debug/incremental/<crate>-<id>/s-<session>): rustc writes a new session
    # directory whenever it compiles the crate, so "<state> <sessions>" changes with every use.
    [[ -d "$I" && ! -L "$I" ]] && (cd "$I" && for d in */; do echo "${d%/} $(echo "$d"s-* | tr ' ' ',')"; done) | sort > "$L/inc.$run"
fi
mapfile -t lists < <(ls "$L" | grep -E '^[0-9]+$' | sort -n)
(( ${#lists[@]} )) || exit 0
# Older lists go.
while (( ${#lists[@]} > KEEP )); do rm -f "$L/${lists[0]}" "$L/inc.${lists[0]}"; lists=("${lists[@]:1}"); done
# Nothing is deleted on thin evidence: only after a run that passed a list in, with at least two lists, and when
# the newest one names a plausible number of builds (a workspace build has several hundred).
[[ -n "$new" ]] || exit 0
(( ${#lists[@]} >= 2 )) || { echo "pruned 0 builds (first list of this slot)"; exit 0; }
(( $(wc -l < "$L/${lists[-1]}") >= 300 )) || { echo "pruned 0 builds (short list)"; exit 0; }
used=$(mktemp); have=$(mktemp); trap 'rm -f "$used" "$have"' EXIT
(cd "$L" && sort -u "${lists[@]}") > "$used"
# Only builds with a fingerprint: cargo also makes empty <crate>/<hash>/out directories that are no build.
(cd "$B" && for d in */*/fingerprint/; do echo "${d%/fingerprint/}"; done) | grep -E '^[^/]+/[0-9a-f]{16}$' | sort > "$have"
n=$(comm -23 "$have" "$used" | tee "$have.del" | wc -l)
(cd "$B" && xargs -a "$have.del" -r -P 4 -n 20 rm -rf --)
rm -f "$have.del"
# An incremental state that no run compiled since the oldest kept list (the same sessions then and now) goes, once
# the full number of lists exists. If its crate is compiled again after all, that one compile starts from nothing.
m=0
if (( ${#lists[@]} >= KEEP )) && [[ -s "$L/inc.${lists[0]}" && -s "$L/inc.${lists[-1]}" ]]; then
    m=$(comm -12 "$L/inc.${lists[0]}" "$L/inc.${lists[-1]}" | cut -d' ' -f1 | grep -E '^[A-Za-z0-9_]+-[a-z0-9]+$' | tee "$have.del" | wc -l)
    (cd "$I" && xargs -a "$have.del" -r -n 20 rm -rf --)
    rm -f "$have.del"
fi
echo "pruned $n builds and $m incremental states that the last ${#lists[@]} runs did not use; $(wc -l < "$used") builds kept"
