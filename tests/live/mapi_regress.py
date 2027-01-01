#!/usr/bin/env python3
"""MAPI regression check: replays recorded LAB (Exchange SE) Outlook sessions against a locally started exmail and
classifies every difference between the lab's answers and exmail's. Driven by scripts/mapi-regress.sh.

  tests/e2e/.venv/bin/python tests/live/mapi_regress.py --bin target/debug/exmail --cases scratch/mapi-regress/cases
         [--ignore tests/live/mapi_regress.ignore] [--only NAME] [--out DIR] [--port N] [-v]

Case = directory <cases>/<name>/ with
  case.txt     manifest, "key = value" lines:  title = ...   dump = <file or directory of one session dump>
               from = N, to = N  (optional: only the request buffers N..M-1 of the dump, 0-based; `from` must
               be a request that starts with a Logon)   ignore = <file>  (optional per-case ignore rules)
  <dump>       the lab session in the raw MAPI dump format (tests/live/mitm_to_dump.py)

Comparison. Both transcripts (mapi_replay.decode_session for the lab, mapi_replay.replay for exmail) are cut into
one block per ROP. A block's answer is a result line plus "units": the property row of a GetProps, each folder or
message of a FastTransfer stream (a message with its attachments/recipients is one unit), and each stream marker.
Units are paired by key (marker + display name/subject) not by position, so the order of folders or the lab's own
messages do not matter. Each pair is compared tag by tag. Findings are
  result       the ROP's result line differs (ecNotFound against ok, a different status...)
  lab-only /   a unit (folder, message, marker) exists only on one side
  local-only
  missing /    a property the lab sent that exmail did not / the other way round
  extra
  value        same property, different (normalised) value
and then filtered by the ignore rules (see mapi_regress.ignore). What is left is a real difference.
"""

import argparse
import difflib
import fnmatch
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mapi_replay as R  # noqa: E402

TOP = re.compile(r"^(\d\d:\d\d:\d\d\.\d+) (\S+)(?: (.*))?$")
PROP = re.compile(r"^([0-9A-F]{8}) (\S+) = (.*)$")
MARK = re.compile(r"^\[(\w+)\]$")
MSG_PARTS = {"IncrSyncMessage", "StartRecip", "EndToRecip", "NewAttach", "EndAttach", "StartEmbed", "EndEmbed",
             "IncrSyncProgressPerMsg", "StartMessage", "EndMessage", "StartFAIMsg", "StartTopFld", "EndFolder"}


def norm_value(v):
    """Reduces a printed value to what must be equal across two servers: binary values keep their length only (their
    bytes hold ids, GUIDs, change numbers), ids/times/GUIDs are already masked by mapi_replay.Norm."""
    v = re.sub(r"<<[A-Z]+>>", "<<GUID>>", v)
    v = re.sub(r"<(REPL|MBX|G)>", "<GUID>", v)
    v = re.sub(r"\bbin\[(\d+)\][0-9a-fA-F<>A-Z]*", r"bin[\1]", v)
    v = re.sub(r"pcl\[len=\d+\][0-9a-fA-F]*", "pcl", v)
    v = re.sub(r"entryid\[len=\d+ [^\]]*\]", "entryid", v)
    return v


def norm_result(s):
    """The ROP result line without the numbers that only say how the stream was cut into buffers."""
    s = re.sub(r"TransferBufferSize=\d+", "", s)
    s = re.sub(r"(InProgressCount|TotalStepCount|replid)=\d+", "", s)
    s = re.sub(r" rest=[0-9a-f]*", "", s)  # ROPs the decoder does not know: the bytes hold ids
    s = re.sub(r"TransferStatus=\d\((Done|Partial|NoRoom)\)", lambda m: "TransferStatus=ok" if m.group(1) != "NoRoom" else m.group(0), s)
    return re.sub(r"\s+", " ", s).strip()


def blocks(lines):
    """Transcript -> [(index, rop name, info, result line, [units])]. A unit is (label, key, {tag: (name, value)})."""
    out = []
    cur = None
    for l in lines:
        m = TOP.match(l)
        if m and not l.startswith(" "):
            cur = {"i": len(out), "rop": m.group(2), "info": m.group(3) or "", "res": "", "units": [], "raw": []}
            out.append(cur)
            continue
        if cur is None:
            continue
        s = l.strip()
        if not s:
            continue
        if not cur["res"] and "->" in s or s.startswith("(no response)") or s.startswith("<<<"):
            cur["res"] = cur["res"] or s
            if s.startswith("<<<") and cur["res"] != s:
                cur["raw"].append(s)
            continue
        mm = MARK.match(s)
        if mm:
            cur["units"].append([mm.group(1), {}])
            continue
        pm = PROP.match(s)
        if pm:
            if not cur["units"]:
                cur["units"].append(["row", {}])
            cur["units"][-1][1][pm.group(1)] = (pm.group(2), pm.group(3))
            continue
        cur["raw"].append(s)
    for b in out:
        b["units"] = group_units(b["units"])
    return out


def group_units(units):
    """A message and its recipients/attachments become one unit keyed by subject and message class; markers keep their name; a folder
    is keyed by display name."""
    res = []
    cur = None
    for label, props in units:
        if label == "IncrSyncChg" and "674A0014" in props:  # PidTagMid: a message header
            cur = {"label": "message", "props": dict(props), "markers": []}
            res.append(cur)
            continue
        if cur is not None and label in MSG_PARTS:
            cur["markers"].append(label)
            for t, v in props.items():
                cur["props"].setdefault(t, v)
            continue
        cur = None
        res.append({"label": label, "props": props, "markers": []})
    for u in res:
        p = u["props"]
        if u["label"] == "message":
            # subject plus message class: the FAI messages of a mailbox (rules, views, configuration) often have no
            # subject, and two unrelated messages must not be compared with each other just because both lack one
            u["key"] = "message:" + (p.get("0037001F", ("", ""))[1]) + "|" + (p.get("001A001F", ("", ""))[1])
        elif "3001001F" in p:
            u["key"] = u["label"] + ":" + p["3001001F"][1]
        else:
            u["key"] = u["label"]
    return res


def pair_units(a, b):
    """Pairs lab units with local ones: same key, nth occurrence with nth occurrence."""
    def index(us):
        d, seen = {}, {}
        for u in us:
            n = seen.get(u["key"], 0)
            seen[u["key"]] = n + 1
            d[(u["key"], n)] = u
        return d
    ia, ib = index(a), index(b)
    pairs = [(k, ia.get(k), ib.get(k)) for k in list(ia) + [k for k in ib if k not in ia]]
    return pairs


def compare(lab, loc):
    """-> [finding dict] for one case."""
    out = []
    desync = False

    def add(b, kind, obj="", field="", lab_v="", loc_v=""):
        out.append({"i": b["i"], "rop": b["rop"], "kind": kind, "obj": obj, "field": field, "lab": lab_v, "local": loc_v})
    for i in range(max(len(lab), len(loc))):
        if i >= len(loc):
            add(lab[i], "result", field="result", lab_v=lab[i]["res"], loc_v="(replay stopped before this ROP)")
            break
        if i >= len(lab):
            break
        a, b = lab[i], loc[i]
        if a["rop"] != b["rop"]:
            add(a, "result", field="rop", lab_v=a["rop"], loc_v=b["rop"])
            break
        if norm_result(a["res"]) != norm_result(b["res"]):
            ok_lab = "-> ok" in a["res"] or a["res"].startswith("(no response)")
            # A null object (0x4B9) answers every ROP that addresses a handle the replay never got, whatever the lab said
            # (the lab may answer ecNotSupported / ecNotFound to the same ROP: OpenStream on a folder, a missing property).
            null_obj = re.search(r"0x000004B9|ecNullObject", b["res"])
            # (0x80040803 ecSyncNoParent is the "not found" of an imported folder change whose parent the replay lacks.)
            if desync and (null_obj or (ok_lab and re.search(r"ecNotFound|0x80040803", b["res"]))):
                # follow-on of the first failure: the replay no longer holds the handle/object the lab session did
                add(a, "cascade", field="result", lab_v=a["res"], loc_v=b["res"])
            else:
                add(a, "result", field="result", lab_v=a["res"], loc_v=b["res"])
                if ok_lab and "-> ok" not in b["res"]:
                    desync = True
            continue  # an error answer has no content to compare
        for key, ua, ub in pair_units(a["units"], b["units"]):
            if ub is None:
                add(a, "lab-only", obj=key[0])
                continue
            if ua is None:
                add(a, "local-only", obj=key[0])
                continue
            if ua["markers"] != ub["markers"] and ua["label"] == "message":
                add(a, "value", obj=key[0], field="markers", lab_v=",".join(ua["markers"]), loc_v=",".join(ub["markers"]))
            for t in sorted(set(ua["props"]) | set(ub["props"])):
                pa, pb = ua["props"].get(t), ub["props"].get(t)
                name = (pa or pb)[0]
                if pb is None:
                    add(a, "missing", key[0], "%s %s" % (t, name), pa[1][:60])
                elif pa is None:
                    add(a, "extra", key[0], "%s %s" % (t, name), "", pb[1][:60])
                elif norm_value(pa[1]) != norm_value(pb[1]):
                    add(a, "value", key[0], "%s %s" % (t, name), pa[1][:60], pb[1][:60])
    return out


# ---- ignore rules ---------------------------------------------------------------------------------------------
def load_rules(path):
    """Lines of `key=glob key=glob ...` (keys: case i rop kind obj field lab local; i = the ROP's number in the replay); `#` lines are the reason."""
    rules = []
    if path and os.path.exists(path):
        for n, l in enumerate(open(path), 1):
            l = l.split("#", 1)[0].strip() if l.lstrip().startswith("#") else l.strip()
            if not l:
                continue
            if not l:
                continue
            r = {"line": n, "src": os.path.basename(path), "hits": 0}
            for kv in l.split(None):
                k, _, v = kv.partition("=")
                r[k] = v
            rules.append(r)
    return rules


def matches(rule, f, case):
    for k in ("case", "i", "rop", "kind", "obj", "field", "lab", "local"):
        if k in rule:
            v = case if k == "case" else str(f[k]) if k == "i" else f[k]
            if not fnmatch.fnmatchcase(v, rule[k].replace("_", " ") if k in ("field", "obj", "lab", "local") else rule[k]):
                return False
    return True


def read_manifest(d):
    m = {}
    for l in open(os.path.join(d, "case.txt")):
        l = l.strip()
        if l and not l.startswith("#") and "=" in l:
            k, _, v = l.partition("=")
            m[k.strip()] = v.strip()
    return m


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--cases", required=True)
    ap.add_argument("--ignore", default=os.path.join(os.path.dirname(os.path.abspath(__file__)), "mapi_regress.ignore"))
    ap.add_argument("--only")
    ap.add_argument("--out", default="scratch/mapi-regress/out")
    ap.add_argument("--port", type=int, default=19443)
    ap.add_argument("-v", action="store_true", help="list every real difference (default: first 25 per case)")
    a = ap.parse_args()
    import mapi_diff
    names = sorted(n for n in os.listdir(a.cases) if os.path.exists(os.path.join(a.cases, n, "case.txt")))
    if a.only:
        names = [n for n in names if n in a.only.split(",")]
    if not names:
        print("no cases under %s (see tests/live/mapi_regress.py for the layout)" % a.cases)
        return 2
    global_rules = load_rules(a.ignore)
    bad = 0
    for name in names:
        d = os.path.join(a.cases, name)
        man = read_manifest(d)
        dump = os.path.join(d, man["dump"])
        _, items = R.parse_dump(dump)
        if "from" in man or "to" in man:
            reqs = [i for i, it in enumerate(items) if it[1] == "REQ"]
            f, t = int(man.get("from", 0)), int(man.get("to", len(reqs)))
            items = items[reqs[f]: (reqs[t] if t < len(reqs) else len(items))]
        rules = global_rules + load_rules(os.path.join(d, man["ignore"]) if "ignore" in man else None)
        lab_lines = R.decode_session(items, False)
        with mapi_diff.LocalServer(a.bin, a.port) as t:
            loc_lines = R.replay(t, items, False, 0x40000)
        od = os.path.join(a.out, name)
        os.makedirs(od, exist_ok=True)
        open(os.path.join(od, "lab.txt"), "w").write("\n".join(lab_lines) + "\n")
        open(os.path.join(od, "local.txt"), "w").write("\n".join(loc_lines) + "\n")
        finds = compare(blocks(lab_lines), blocks(loc_lines))
        real, ign = [], 0
        for f in finds:
            hit = next((r for r in rules if matches(r, f, name)), None)
            if hit:
                hit["hits"] += 1
                ign += 1
            else:
                real.append(f)
        # the same finding repeated for every folder/message is reported once with a count
        agg = {}
        for f in real:
            k = (f["rop"], f["kind"], f["obj"].split(":")[0] if f["obj"].startswith("message") else f["obj"], f["field"], f["lab"], f["local"])
            agg.setdefault(k, []).append(f["i"])
        with open(os.path.join(od, "findings.txt"), "w") as fh:
            for k, ix in agg.items():
                fh.write("%s\n" % fmt(k, ix))
        title = man.get("title", "")
        if not real:
            print("OK    %-22s %s (%d ROPs, %d expected differences suppressed)" % (name, title, len(blocks(lab_lines)), ign))
            continue
        bad += 1
        print("FAIL  %-22s %s (%d real, %d suppressed)" % (name, title, len(real), ign))
        for n, (k, ix) in enumerate(agg.items()):
            if n >= 25 and not a.v:
                print("      ... %d more distinct differences: %s" % (len(agg) - n, os.path.join(od, "findings.txt")))
                break
            print("      " + fmt(k, ix))
    unused = [r for r in global_rules if r["hits"] == 0]
    if unused and a.v:
        for r in unused:
            print("note: ignore rule %s:%d never matched" % (r["src"], r["line"]))
    print("%d of %d case(s) have real differences" % (bad, len(names)))
    return 1 if bad else 0


def fmt(k, ix):
    rop, kind, obj, field, lab, loc = k
    s = "%s %s" % (rop, kind)
    if obj:
        s += " [%s]" % obj
    if field:
        s += " %s" % field
    if lab or loc:
        s += ": lab=%r exmail=%r" % (lab, loc)
    return s + (" (x%d, first at ROP #%d)" % (len(ix), ix[0]) if len(ix) > 1 else " (ROP #%d)" % ix[0])


if __name__ == "__main__":
    sys.exit(main())
