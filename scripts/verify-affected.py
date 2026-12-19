#!/usr/bin/env python3
"""Which workspace packages a change can affect: the changed crates and every crate that depends on them.

Usage (in the tree to verify): verify-affected.py <changed path>...
Prints `ALL` when a change can affect every crate (workspace manifest, lock file, toolchain, cargo config),
otherwise the affected package names, one per line (nothing when no crate is touched, e.g. only docs).
"""
import json, os, subprocess, sys

# Files outside a crate that a crate's tests read (include_str!/CARGO_MANIFEST_DIR paths): prefix -> package.
EXTERNAL = {"analysis/schemas/activesync/": "ex-wbxml", "webmail/": "ex-webmail"}
GLOBAL = ("Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", ".cargo/", "clippy.toml")

def main(paths):
    libs_only = bool(paths) and paths[0] == "--libs"   # only packages with a library target (for doc tests)
    if libs_only:
        paths = paths[1:]
    meta = json.loads(subprocess.run(["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"],
                                     check=True, capture_output=True, text=True).stdout)
    root = meta["workspace_root"]
    pkgs = {p["name"]: os.path.relpath(os.path.dirname(p["manifest_path"]), root) for p in meta["packages"]}
    has_lib = {p["name"] for p in meta["packages"] if any("lib" in t["kind"] for t in p["targets"])}
    # Reverse dependencies inside the workspace, normal, build and dev dependencies alike (tests use dev ones).
    users = {n: set() for n in pkgs}
    for p in meta["packages"]:
        for d in p["dependencies"]:
            if d["name"] in users and d.get("path"):
                users[d["name"]].add(p["name"])
    touched = set()
    for raw in paths:
        path = os.path.normpath(raw.split("=", 1)[0])
        if path in GLOBAL or any(path.startswith(g) for g in GLOBAL if g.endswith("/")):
            if libs_only:
                print("\n".join(sorted(has_lib))); return
            print("ALL"); return
        for prefix, name in EXTERNAL.items():
            if path.startswith(prefix):
                touched.add(name)
        for name, d in pkgs.items():
            if path == d or path.startswith(d + os.sep) or d.startswith(path + os.sep):
                touched.add(name)
    todo, seen = list(touched), set(touched)
    while todo:
        for u in users[todo.pop()]:
            if u not in seen:
                seen.add(u); todo.append(u)
    if seen == set(pkgs) and not libs_only:
        print("ALL"); return
    for n in sorted(seen):
        if libs_only and n not in has_lib:
            continue
        print(n)

main(sys.argv[1:])
