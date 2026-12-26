#!/usr/bin/env python3
"""Report on the commit checks from target/verify-runs.tsv (analysis/121-build-time-and-disk.md).

Usage: scripts/verify-report.py [--since YYYY-MM-DD]
Prints: typical and worst check times per day, the free disk space over time and the size of the slots now, and
which crates cause the most rebuilding (the crates of the checked files, and the crates that differed between a
slot's consecutive trees, each with the crates that depend on them).
"""
import collections, json, os, subprocess, sys

def run(*cmd):
    return subprocess.run(cmd, capture_output=True, text=True)

def main():
    since = sys.argv[sys.argv.index("--since") + 1] if "--since" in sys.argv else ""
    main_dir = os.path.dirname(run("git", "rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip())
    cols = ["time", "slot", "head", "affected", "tests_s", "clippy_s", "e2e_s", "total_s", "verdict", "ex_store_builds",
            "free_gb", "mode", "branch", "checkout", "prev", "touched"]
    rows = []
    for line in open(os.path.join(main_dir, "target/verify-runs.tsv")):
        f = line.rstrip("\n").split("\t")
        if len(f) < 9 or f[0][:10] < since or (len(f) > 13 and f[13] == "proof-wt"):   # the stale-code proof of 2026-12-25
            continue
        rows.append(dict(zip(cols, f + [""] * (len(cols) - len(f)))))
    if not rows:
        print("no runs"); return

    def pct(v, q):
        v = sorted(v); return v[min(len(v) - 1, int(len(v) * q))]

    print(f"{len(rows)} runs, {rows[0]['time']} to {rows[-1]['time']}\n")
    print("Check times in seconds (runs that passed); mode: how the slot's checkout was made")
    print(f"{'day':<11}{'mode':<9}{'runs':>5}{'typical':>9}{'9 in 10':>9}{'worst':>7}{'failed':>8}")
    groups = collections.defaultdict(list)
    for r in rows:
        groups[(r["time"][:10], r["mode"] or "(old)")].append(r)
    for (day, mode), g in sorted(groups.items()):
        ok = [int(r["total_s"]) for r in g if r["verdict"] == "PASS"]
        if ok:
            print(f"{day:<11}{mode:<9}{len(g):>5}{pct(ok, .5):>9}{pct(ok, .9):>9}{max(ok):>7}{len(g) - len(ok):>8}")
    worst = sorted((r for r in rows if r["verdict"] == "PASS"), key=lambda r: -int(r["total_s"]))[:5]
    print("\nThe five longest:")
    for r in worst:
        print(f"  {r['total_s']:>5} s  {r['time']}  slot {r['slot']} {r['mode'] or '-'}  tests {r['tests_s']} clippy {r['clippy_s']} "
              f"e2e {r['e2e_s']}  {r['branch'] or r['head']}  files in: {r['touched'] or '?'}")

    print("\nDisk: free GB at the first and last run of each day")
    days = collections.OrderedDict()
    for r in rows:
        if r["free_gb"].isdigit():
            days.setdefault(r["time"][:10], []).append(int(r["free_gb"]))
    for day, v in days.items():
        print(f"  {day}  {v[0]:>4} -> {v[-1]:>4}  (lowest {min(v)})")
    for d in sorted(os.listdir(os.path.join(main_dir, "target"))):
        p = os.path.join(main_dir, "target", d)
        if d.startswith("verify") and os.path.isdir(p) and "-wt" not in d:
            print(f"  slot folder {d}: {run('du', '-sh', p).stdout.split()[0]} now")

    meta = json.loads(run("cargo", "metadata", "--no-deps", "--format-version", "1", "--offline").stdout)
    root = meta["workspace_root"]
    by_dir = {os.path.basename(os.path.dirname(p["manifest_path"])): p["name"] for p in meta["packages"]}
    users = {p["name"]: set() for p in meta["packages"]}
    for p in meta["packages"]:
        for d in p["dependencies"]:
            if d["name"] in users and d.get("path"):
                users[d["name"]].add(p["name"])

    def reach(name):
        seen, todo = {name}, [name]
        while todo:
            for u in users.get(todo.pop(), ()):
                if u not in seen:
                    seen.add(u); todo.append(u)
        return len(seen)

    named = collections.Counter(); switch = collections.Counter(); with_cols = 0
    for r in rows:
        if not r["touched"]:
            continue
        with_cols += 1
        for d in r["touched"].split(","):
            if d in by_dir:
                named[by_dir[d]] += 1
        if r["prev"] not in ("", "none") and r["prev"] != r["head"][:8]:
            out = run("git", "diff", "--name-only", r["prev"], r["head"], "--", "crates")
            for d in {f.split("/")[1] for f in out.stdout.split("\n") if f.count("/") >= 2}:
                if d in by_dir:
                    switch[by_dir[d]] += 1
    print(f"\nCrates that cause rebuilding ({with_cols} runs with the columns for it; {len(users)} crates in the workspace)")
    print(f"{'crate':<18}{'rebuilds with it':>17}{'runs: file checked':>20}{'runs: slot tree differed':>26}{'crates rebuilt in all':>23}")
    total = {n: (named[n] + switch[n]) * reach(n) for n in users if named[n] + switch[n]}
    for n, t in sorted(total.items(), key=lambda kv: -kv[1])[:12]:
        print(f"{n:<18}{reach(n):>17}{named[n]:>20}{switch[n]:>26}{t:>23}")

if __name__ == "__main__":
    main()
