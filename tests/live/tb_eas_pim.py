#!/usr/bin/env python3
"""Same-client PIM comparison through Thunderbird + TbSync (scripts/tbeas.sh): on one TbSync account, create a
contact, a recurring event with a changed occurrence, an all-day event and a task, sync, change two of them,
sync, then reconnect the account so the server sends everything back from SyncKey 0, and finally delete what
the run made. Writes the raw event log and, per step, the ActiveSync XML that concerns the run's items (masked).
Run it once against the lab account and once against the exmail account, then `diff -r` the two directories.

    python3 tests/live/tb_eas_pim.py --account 2 --out scratch/tb-eas/pim-lab
    python3 tests/live/tb_eas_pim.py --account 1 --out scratch/tb-eas/pim-exmail
    diff -r scratch/tb-eas/pim-lab scratch/tb-eas/pim-exmail

The output holds mailbox content: keep it under scratch/.
"""
import argparse
import json
import os
import re
import time
import urllib.request
import xml.dom.minidom as md
import xml.etree.ElementTree as ET

BRIDGE = "http://127.0.0.1:47654/rpc"
TAG = "tbcmp"
# Values that differ per server or per run.
MASK = {"SyncKey", "ServerId", "CollectionId", "ClientId", "UID", "DtStamp", "Estimate", "NativeBodyType",
        "EstimatedDataSize", "Timezone", "InstanceId", "OrganizerName", "OrganizerEmail", "Email1Address"}


def rpc(cmd, args=None, timeout=600):
    body = json.dumps({"cmd": cmd, "args": args or {}, "timeoutMs": timeout * 1000}).encode()
    req = urllib.request.Request(BRIDGE, body, {"Authorization": "Bearer tbsync", "Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout + 10) as r:
        res = json.load(r)
    if not res.get("ok"):
        raise RuntimeError(f"{cmd}: {res.get('error')}")
    return res.get("result")


def target(acc):
    rpc("setTarget", {"accountId": acc})


def select_pim(acc):
    """Select the first Calendar, Contacts and Tasks folder of the account (the default folders)."""
    seen = set()
    for f in rpc("getFolders", {"accountId": acc})["folders"]:
        kind = f["targetType"]
        if kind in ("calendars", "contacts", "tasks") and kind not in seen:
            seen.add(kind)
            if not f["selected"]:
                rpc("setFolderSelected", {"accountId": acc, "folderId": f["folderId"], "selected": True})
    target(acc)


def ics(*components):
    return "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//tbcmp//EN\r\n" + "".join(components) + "END:VCALENDAR\r\n"


TZ = ("BEGIN:VTIMEZONE\r\nTZID:America/Los_Angeles\r\nBEGIN:DAYLIGHT\r\nTZOFFSETFROM:-0800\r\nTZOFFSETTO:-0700\r\n"
      "TZNAME:PDT\r\nDTSTART:19700308T020000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU\r\nEND:DAYLIGHT\r\n"
      "BEGIN:STANDARD\r\nTZOFFSETFROM:-0700\r\nTZOFFSETTO:-0800\r\nTZNAME:PST\r\nDTSTART:19701101T020000\r\n"
      "RRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n")


def scenario(run):
    uid = f"{TAG}-{run}"
    series = ics(TZ,
                 f"BEGIN:VEVENT\r\nUID:{uid}-series\r\nSUMMARY:{TAG} weekly review\r\nLOCATION:Room 4\r\n"
                 "DESCRIPTION:Agenda: numbers\\nthen actions\r\nDTSTART;TZID=America/Los_Angeles:20270104T100000\r\n"
                 "DTEND;TZID=America/Los_Angeles:20270104T103000\r\nRRULE:FREQ=WEEKLY;BYDAY=MO;COUNT=6\r\n"
                 "EXDATE;TZID=America/Los_Angeles:20270118T100000\r\nCATEGORIES:Blue category\r\n"
                 "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nDESCRIPTION:r\r\nEND:VALARM\r\nEND:VEVENT\r\n",
                 f"BEGIN:VEVENT\r\nUID:{uid}-series\r\nRECURRENCE-ID;TZID=America/Los_Angeles:20270111T100000\r\n"
                 f"SUMMARY:{TAG} weekly review (moved)\r\nLOCATION:Room 9\r\n"
                 "DTSTART;TZID=America/Los_Angeles:20270111T140000\r\nDTEND;TZID=America/Los_Angeles:20270111T150000\r\n"
                 "END:VEVENT\r\n")
    allday = ics(f"BEGIN:VEVENT\r\nUID:{uid}-allday\r\nSUMMARY:{TAG} offsite\r\nDTSTART;VALUE=DATE:20270201\r\n"
                 "DTEND;VALUE=DATE:20270203\r\nTRANSP:TRANSPARENT\r\nCLASS:PRIVATE\r\nEND:VEVENT\r\n")
    task = ics(f"BEGIN:VTODO\r\nUID:{uid}-task\r\nSUMMARY:{TAG} file the report\r\nDESCRIPTION:two pages\r\n"
               "DTSTART;VALUE=DATE:20270105\r\nDUE;VALUE=DATE:20270108\r\nPRIORITY:1\r\nSTATUS:NEEDS-ACTION\r\n"
               "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:20270107T160000Z\r\nDESCRIPTION:r\r\n"
               "END:VALARM\r\nEND:VTODO\r\n")
    card = ("BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Ada Tbcmp\r\nN:Tbcmp;Ada;;Dr.;\r\nORG:Analytical Engines;Research\r\n"
            "TITLE:Lead\r\nEMAIL;TYPE=work:ada.tbcmp@example.com\r\nTEL;TYPE=work:+1 555 0100\r\n"
            "TEL;TYPE=cell:+1 555 0199\r\nADR;TYPE=work:;;1 Main St;Springfield;IL;62701;USA\r\nBDAY:19801210\r\n"
            f"NOTE:{TAG} contact\r\nURL:https://example.com/ada\r\nEND:VCARD\r\n")
    return series, allday, task, card


def pretty(el):
    for e in el.iter():
        local = e.tag.split("}")[-1]
        if local in MASK and (e.text or "").strip():
            e.text = "*"
    s = ET.tostring(el, encoding="unicode")
    s = re.sub(r' xmlns(:\w+)?="[^"]*"', "", s)
    s = re.sub(r"<(/?)ns\d+:", r"<\1", s)
    return md.parseString(s).toprettyxml(indent=" ").split("\n", 1)[1]


def parse(details):
    try:
        return ET.fromstring(details.encode())
    except ET.ParseError:
        return None


def ours(el):
    return TAG in ET.tostring(el, encoding="unicode").lower() or "ada" in ET.tostring(el, encoding="unicode").lower()


def extract(entries, out):
    """Per step: what the client sent about the run's items, and the server's answer for them."""
    os.makedirs(out, exist_ok=True)
    n = 0
    step = "0"
    for e in entries:
        m = re.match(r"\[eas:net\] (send|receive) (\S+)", e["message"])
        if e["message"].startswith("[tbcmp] "):
            step = e["message"][8:]
            continue
        if not m:
            continue
        doc = parse(e.get("details") or "")
        if doc is None:
            continue
        parts = []
        for tag in ("Add", "Change", "Delete", "Fetch"):
            for el in doc.iter():
                if el.tag.split("}")[-1] == tag and (ours(el) or (m.group(1) == "receive" and el.find(".//{*}Status") is not None and "Responses" in ET.tostring(doc, encoding="unicode"))):
                    parts.append(pretty(el))
        for el in doc.iter():
            if el.tag.split("}")[-1] == "Status" and m.group(1) == "receive":
                parts.append(f"<Status>{el.text}</Status>\n")
        if parts and any(p.startswith("<") and not p.startswith("<Status>") for p in parts):
            n += 1
            with open(f"{out}/{step}-{n:02d}-{m.group(2)}-{m.group(1)}.xml", "w") as f:
                f.write("".join(parts))


def mark():
    """The event log has no write verb: a step starts after the newest entry so far."""
    log = rpc("getEventLog")["entries"]
    return log[-1]["seq"] if log else -1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--account", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    acc = a.account
    run = str(int(time.time()) % 100000)
    series, allday, task, card = scenario(run)
    select_pim(acc)
    rpc("setLogLevel", {"level": 3})
    rpc("clearEventLog")
    steps = []

    steps.append(("1-create", mark()))
    sid = rpc("items.create", {"ical": series})["id"]
    aid = rpc("items.create", {"ical": allday})["id"]
    tid = rpc("items.create", {"ical": task, "type": "task", "resource": "tasks"})["id"]
    cid = rpc("contacts.create", {"vCard": card})
    cid = cid.get("id") if isinstance(cid, dict) else cid
    rpc("syncAccount", {"accountId": acc})

    steps.append(("2-change", mark()))
    rpc("items.update", {"id": aid, "ical": allday.replace(f"{TAG} offsite", f"{TAG} offsite (2 days)")})
    rpc("contacts.update", {"id": cid, "vCard": card.replace("TITLE:Lead", "TITLE:Principal")})
    rpc("syncAccount", {"accountId": acc})

    steps.append(("3-resync", mark()))
    rpc("setAccountEnabled", {"accountId": acc, "enabled": False})
    rpc("setAccountEnabled", {"accountId": acc, "enabled": True})
    select_pim(acc)
    rpc("syncAccount", {"accountId": acc})

    entries = rpc("getEventLog")["entries"]
    os.makedirs(a.out, exist_ok=True)
    json.dump(entries, open(f"{a.out}/raw.json", "w"), indent=1)
    # Insert a "[tbcmp] <step>" marker wherever the next step's entries begin.
    out_entries, last = [], 0
    for e in entries:
        idx = sum(1 for _, b in steps if e["seq"] > b)
        if idx != last:
            out_entries.append({"message": f"[tbcmp] {steps[idx - 1][0]}", "seq": -1})
            last = idx
        out_entries.append(e)
    extract(out_entries, a.out)

    # Clean up: the reconnect replaced the local copies, so find them again by their text.
    select_pim(acc)
    for item in rpc("items.query", {}) or []:
        if TAG in json.dumps(item):
            rpc("items.remove", {"id": item["id"]})
    for item in rpc("items.query", {"resource": "tasks", "type": "task"}) or []:
        if TAG in json.dumps(item):
            rpc("items.remove", {"id": item["id"], "resource": "tasks"})
    for c in rpc("contacts.query", {}) or []:
        if "tbcmp" in json.dumps(c).lower():
            rpc("contacts.remove", {"id": c["id"]})
    rpc("syncAccount", {"accountId": acc})
    print(f"wrote {a.out}; errors:", [e["message"] for e in rpc("getEventLog")["entries"] if e["level"] in ("error", "warning")][:10])


if __name__ == "__main__":
    main()
