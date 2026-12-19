"""Split a TbSync event log (scripts/tbeas.sh bridge getEventLog > log.json) into one file per ActiveSync request
and response: pretty XML with ids, keys and dates masked, headers sorted. Two runs (lab vs exmail) then compare
with `diff -r`.  The files hold mailbox content: keep them under scratch/.

    python3 tests/live/tb_eas_wire.py log.json OUTDIR
"""
import json, re, sys, os
import xml.dom.minidom as md
MASK = r"(SyncKey|ServerId|ParentId|CollectionId|ClientId|UID|DtStamp|StartTime|EndTime|Timezone|Estimate|FileReference|InstanceId|ConversationId|Date|date|request-id|x-[a-z-]+)"
def norm(s):
    if s is None: return ""
    s = s.strip()
    if s.startswith("<?xml"):
        try: s = md.parseString(s.encode()).toprettyxml(indent=" ")
        except Exception: pass
        s = re.sub(r"<(%s)>[^<]*</\1>" % MASK, r"<\1>*</\1>", s)
    else:
        s = "\n".join(sorted(l for l in s.splitlines() if not re.match(r"(date|request-id|x-[a-z-]+|set-cookie):", l, re.I)))
    return s
src, out = sys.argv[1], sys.argv[2]
os.makedirs(out, exist_ok=True)
es = json.load(open(src))["result"]["entries"]
n = 0
for e in es:
    m = re.match(r"\[eas:net\] (send|receive) (\S+)", e["message"])
    if not m: continue
    n += 1
    open(f"{out}/{n:03d}-{m.group(2)}-{m.group(1)}.txt", "w").write(e["message"] + "\n" + norm(e.get("details")) + "\n")
print(n, "wire entries")
