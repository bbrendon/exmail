#!/usr/bin/env python3
"""The properties of the same items in the same states over MAPI, the lab Exchange against exmail: which properties
GetPropertiesAll and an ICS contents download carry, and what GetPropertiesSpecific answers for the state properties
(a property nobody stored is ecNotFound, not a default).

Messages, contacts, tasks and appointments are made in a fixture folder by EWS CreateItem, their state is changed by
EWS UpdateItem or by MAPI as Outlook does it. The folder is deleted at the end.

Usage:
  tests/e2e/.venv/bin/python tests/live/mapi_message_props.py --lab --local BIN [--all]     (reatest1)
Credentials are read from analysis/raw/lab-credentials.txt by mapi_diff.py (EX_RAW_DIR) and never printed.
"""
import argparse
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mapi_diff as md  # noqa: E402
import mapi_recur as mr  # noqa: E402
from mapi_wire import *  # noqa: E402,F401,F403

FOLDER = "ZZDP-props"
G = {"common": "0820060000000000c000000000000046", "task": "0320060000000000c000000000000046", "appt": "0220060000000000c000000000000046",
     "public": "2903020000000000c000000000000046", "address": "0420060000000000c000000000000046"}
NAMED = [("FlagRequest", "common", 0x8530), ("ReminderSet", "common", 0x8503), ("ReminderDelta", "common", 0x8501), ("TaskStatus", "task", 0x8101),
         ("TaskComplete", "task", 0x811C), ("PercentComplete", "task", 0x8102), ("ToDoTitle", "common", 0x85A4), ("Private", "common", 0x8506),
         ("Keywords", "public", "Keywords")]
PROBE = [0x10800003, 0x10810003, 0x10820040, 0x10900003, 0x10910040, 0x10950003, 0x10960003, 0x0E2B0003, 0x00170003, 0x00260003, 0x00360003,
         0x0029000B, 0x0023000B, 0x0063000B, 0x0C17000B, 0x0E070003, 0x0057000B]


def ews_folder(ews, name):
    x = ews.call('<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape>'
                 '<m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="folder:DisplayName"/><t:FieldURIOrConstant><t:Constant Value="%s"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction>'
                 '<m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>' % name)
    return re.search(r'FolderId Id="([^"]+)"', x).group(1)


def create(ews, fid, kind, subject, extra=""):
    disp = {"CalendarItem": ' SendMeetingInvitations="SendToNone"', "Message": ' MessageDisposition="SaveOnly"'}.get(kind, ' MessageDisposition="SaveOnly"')
    head = '<t:Subject>%s</t:Subject><t:Body BodyType="Text">words</t:Body>' % subject
    x = ews.call('<m:CreateItem%s><m:SavedItemFolderId><t:FolderId Id="%s"/></m:SavedItemFolderId><m:Items><t:%s>%s%s</t:%s></m:Items></m:CreateItem>' % (disp, fid, kind, head, extra, kind))
    m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]+)"', x)
    if not m:
        sys.exit("CreateItem %s: %s" % (subject, x[-700:]))
    return m.groups()


def update(ews, item, kind, uri, element):
    x = ews.call('<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly" SendMeetingInvitationsOrCancellations="SendToNone"><m:ItemChanges><t:ItemChange><t:ItemId Id="%s"/>'
                 '<t:Updates><t:SetItemField><t:FieldURI FieldURI="%s"/><t:%s>%s</t:%s></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>' % (item[0], uri, kind, element, kind))
    if not ews.ok(x):
        sys.exit("UpdateItem %s: %s" % (uri, x[-700:]))


def flag(status):
    return "<t:Flag><t:FlagStatus>%s</t:FlagStatus></t:Flag>" % status


def items(s, f):
    t = s.slot()
    s.run(rop_get_contents(f, t, 0)).table_count(0x05)
    cols = [T["PR_SUBJECT"], T["PR_MID"]]
    s.run(rop_set_columns(t, cols)).skip_status(0x12)
    _, d = s.run(rop_query_rows(t, 200, 1)).query_rows(cols)
    s.free(t)
    return {str(dict(r)[cols[0]]): dict(r)[cols[1]] & 0xFFFFFFFFFFFFFFFF for r in d["rows"]}


def mapi_change(s, fid, mid, sets=(), deletes=()):
    m = s.slot()
    code = s.run(rop_open_message(0, m, fid, mid, 1)).head(0x03)[1]
    assert not code, ec_name(code)
    if sets:
        s.run(rop_set_props(m, list(sets))).set_props()
    if deletes:
        data = b"".join(p32(t) for t in deletes)
        s.run(p8(0x0B) + p8(0) + p8(m) + p16(len(deletes)) + data).head(0x0B)
    s.run(rop_save(m, m, 0x0A)).head(0x0C)
    s.free(m)


def stream_props(s, sc):
    """The message changes of a contents download: [{(label, type): value}]."""
    data = b""
    for _ in range(300):
        code, d = s.run(rop_ft_get_buffer(sc, 0x4000)).ft_buffer()
        assert not code, ec_name(code)
        data += d["data"]
        if d["status"] in (0, 3):
            break
    r = R(data)
    out, cur, depth = [], None, 0
    while r.left() >= 4:
        t = r.u32()
        pt, pid = t & 0xFFFF, t >> 16
        if t == 0x40150003:
            cur = {}
            out.append(cur)
            continue
        if t in (0x40120003, 0x40130003, 0x402F0003, 0x403A0003, 0x40140003):
            cur = None
            continue
        if t in (0x40030003, 0x40000003):
            depth += 1
            continue
        if t in (0x40040003, 0x400E0003):
            depth -= 1
            continue
        if t in md.MARKERS and pt == 3 and t not in (0x40170003, 0x40180003, 0x40210003, 0x40220003):
            continue
        if t in (0x4074000B, 0x4075000B):
            continue
        if t in (0x40170003, 0x40180003, 0x40210003, 0x40220003):
            r.take(r.u32())
            continue
        name = "0x%04X" % pid
        if pid >= 0x8000:
            g = bytes(r.take(16)).hex()
            name = "lid(%s:0x%04X)" % (g[:8], r.u32()) if r.u8() == 0 else "name(%s)" % r.cstr16().rstrip("\0")
        if pt in (PT_UNICODE, PT_STRING8, PT_BINARY):
            v = bytes(r.take(r.u32()))
        elif pt & MV:
            v = [bytes(r.take(r.u32())) if (pt & ~MV) in (PT_UNICODE, PT_STRING8, PT_BINARY) else read_value(r, pt & ~MV, rop=False) for _ in range(r.u32())]
        else:
            v = read_value(r, pt, rop=False)
        if cur is not None and depth == 0:
            cur[name] = (pt, v)
    return out


def download(s, f):
    sc = s.slot()
    code = s.run(rop_sync_configure(f, sc, 1, 0x01, 0x0001 | 0x0008 | 0x0020, b"", 0x07, [])).skip_status(0x70)
    assert not code, ec_name(code)
    for sp in (0x40170003, 0x67960102, 0x67DA0102, 0x67D20102):
        s.run(rop_sync_upload_begin(sc, sp, 0)).head(0x75)
        s.run(rop_sync_upload_end(sc)).head(0x77)
    out = stream_props(s, sc)
    s.free(sc)
    return {d["0x0037"][1].decode("utf-16-le").rstrip("\0"): d for d in out if "0x0037" in d}


def norm(pt, v):
    if pt == 0x0040:
        return "<time>"
    if isinstance(v, (bytes, bytearray)):
        return v.decode("utf-16-le").rstrip("\0")[:40] if pt == PT_UNICODE else "<bin>"
    if isinstance(v, list):
        return [norm(pt & ~MV, x) for x in v]
    if isinstance(v, tuple):
        return "<time>" if v[0] == "time" else str(v[0])
    return v


def probe(s, fid, mid, ids):
    m = s.slot()
    code = s.run(rop_open_message(0, m, fid, mid, 0)).head(0x03)[1]
    assert not code, ec_name(code)
    tags = PROBE + ids
    _, row = s.run(rop_get_props(m, tags)).get_props(tags)
    _, allp = s.run(rop_get_props_all(m)).get_props_all()
    nids = sorted({t >> 16 for t, _ in allp if t >> 16 >= 0x8000})
    names = mr.names_of(s, m, nids) if nids else {}
    s.free(m)
    labels = ["0x%04X" % (t >> 16) for t in PROBE] + [n for n, _, _ in NAMED]
    specific = {}
    for label, (_, v) in zip(labels, row):
        specific[label] = "-" if isinstance(v, tuple) and v[0] not in ("time",) else norm(0x40 if isinstance(v, tuple) else 0, v)
    every = {}
    for t, v in allp:
        n = names.get(t >> 16) or "0x%04X" % (t >> 16)
        every[n] = (t & 0xFFFF, v)
    return specific, every


def answered(s, fid, mid):
    """The property ids below 0x8000 that GetPropertiesSpecific has a value for (what the server can derive)."""
    m = s.slot()
    code = s.run(rop_open_message(0, m, fid, mid, 0)).head(0x03)[1]
    assert not code, ec_name(code)
    out = []
    for at in range(1, 0x8000, 500):
        tags = [i << 16 for i in range(at, min(at + 500, 0x8000))]
        code, row = s.run(rop_get_props(m, tags)).get_props(tags)
        assert not code, ec_name(code)
        out += ["0x%04X" % (t >> 16) for t, v in row if not (isinstance(v, tuple) and v[0] == "error" and v[1] == 0x8004010F)]
    s.free(m)
    return out


def run(target, audit=False):
    ews = mr.ews_for(target)
    c = target.client()
    try:
        s = md.Sess(c, target.essdn)
        made = {}
        try:
            for kind, cls in (("mail", "IPF.Note"), ("contact", "IPF.Contact"), ("task", "IPF.Task"), ("appt", "IPF.Appointment")):
                f, fid = md.create_fixture(s, "%s-%s" % (FOLDER, kind))
                s.run(rop_set_props(f, [(0x3613001F, cls)])).head(0x0A)
                made[kind] = (f, fid, ews_folder(ews, "%s-%s" % (FOLDER, kind)))
            f, fid, efid = made["mail"]
            when = "2027-03-01T09:00:00Z"
            mail = lambda n, x="": create(ews, efid, "Message", "ZZDP " + n, x + "<t:ToRecipients><t:Mailbox><t:EmailAddress>%s</t:EmailAddress></t:Mailbox></t:ToRecipients><t:IsRead>true</t:IsRead>" % "zzdp@example.org")
            mail("plain")
            update(ews, mail("ews-flagged"), "Message", "item:Flag", flag("Flagged"))
            mail("mapi-flagged")
            update(ews, mail("completed"), "Message", "item:Flag", flag("Complete"))
            it = mail("ews-cleared")
            update(ews, it, "Message", "item:Flag", flag("Flagged"))
            update(ews, it, "Message", "item:Flag", flag("NotFlagged"))
            mail("mapi-cleared")
            mail("replied")
            mail("forwarded")
            create(ews, efid, "Message", "ZZDP high", "<t:Importance>High</t:Importance>")
            create(ews, efid, "Message", "ZZDP private", "<t:Sensitivity>Private</t:Sensitivity>")
            create(ews, efid, "Message", "ZZDP receipt", "<t:ToRecipients><t:Mailbox><t:EmailAddress>zzdp@example.org</t:EmailAddress></t:Mailbox></t:ToRecipients><t:IsReadReceiptRequested>true</t:IsReadReceiptRequested>")
            update(ews, mail("category"), "Message", "item:Categories", "<t:Categories><t:String>ZZDP cat</t:String></t:Categories>")
            create(ews, efid, "Message", "ZZDP reminder", "<t:ReminderDueBy>%s</t:ReminderDueBy><t:ReminderIsSet>true</t:ReminderIsSet>" % when)
            create(ews, made["contact"][2], "Contact", "ZZDP contact")
            update(ews, create(ews, made["contact"][2], "Contact", "ZZDP contact-flagged"), "Contact", "item:Flag", flag("Flagged"))
            create(ews, made["task"][2], "Task", "ZZDP task")
            update(ews, create(ews, made["task"][2], "Task", "ZZDP task-done"), "Task", "task:Status", "<t:Status>Completed</t:Status>")
            create(ews, made["task"][2], "Task", "ZZDP task-reminder", "<t:Categories><t:String>ZZDP cat</t:String></t:Categories><t:ReminderDueBy>%s</t:ReminderDueBy><t:ReminderIsSet>true</t:ReminderIsSet>" % when)
            times = "<t:Start>2027-03-02T09:00:00Z</t:Start><t:End>2027-03-02T10:00:00Z</t:End>"
            create(ews, made["appt"][2], "CalendarItem", "ZZDP appt", "<t:ReminderIsSet>false</t:ReminderIsSet>" + times)
            create(ews, made["appt"][2], "CalendarItem", "ZZDP appt-marked", "<t:Sensitivity>Private</t:Sensitivity><t:Importance>High</t:Importance><t:Categories><t:String>ZZDP cat</t:String></t:Categories><t:ReminderIsSet>true</t:ReminderIsSet>" + times)

            def named_ids(f):
                ids = []
                for _, g, k in NAMED:
                    code, got = s.run(rop_get_ids_from_names(f, [(bytes.fromhex(G[g]), ("lid", k) if isinstance(k, int) else ("name", k))], 2)).ids_from_names()
                    assert not code, ec_name(code)
                    ids.append(got[0])
                types = [0x001F, 0x000B, 0x0003, 0x0003, 0x000B, 0x0005, 0x001F, 0x000B, 0x101F]
                return [i << 16 | t for i, t in zip(ids, types)]

            ids = named_ids(f)
            by = items(s, f)
            flagged = [(0x10900003, 2), (0x10950003, 6), (ids[0], "Follow up")]
            mapi_change(s, fid, by["ZZDP mapi-flagged"], flagged)
            mapi_change(s, fid, by["ZZDP mapi-cleared"], flagged)
            mapi_change(s, fid, by["ZZDP mapi-cleared"], deletes=[0x10900003, 0x10950003, ids[0]])
            now = filetime_now()
            mapi_change(s, fid, by["ZZDP replied"], [(0x10800003, 261), (0x10810003, 102), (0x10820040, now)])
            mapi_change(s, fid, by["ZZDP forwarded"], [(0x10800003, 262), (0x10810003, 104), (0x10820040, now)])

            res = {}
            for kind, (f, fid, _) in made.items():
                down = download(s, f)
                for subj, mid in items(s, f).items():
                    specific, every = probe(s, fid, mid, ids)
                    res[subj[5:]] = {"specific": specific, "all": {n: norm(*v) for n, v in every.items()}, "ics": {n: norm(*v) for n, v in down.get(subj, {}).items()}}
                    if audit:
                        res[subj[5:]]["get"] = answered(s, fid, mid)
            return res
        finally:
            for f, fid, _ in made.values():
                md.drop_fixture(s, f, fid)
    finally:
        c.disconnect()


def filetime_now():
    import time
    return int((time.time() + 11644473600) * 10_000_000)


# Identifiers, times and what differs with the server.
SKIP = {"0x%04X" % i for i in (0x0FFF, 0x0FF6, 0x0FF9, 0x300B, 0x65E0, 0x65E1, 0x65E2, 0x65E3, 0x674A, 0x6749, 0x6748, 0x0071, 0x3013, 0x3007, 0x3008, 0x67A4)}


def report(lab, local, every):
    for subj in lab:
        a, b = lab[subj], local.get(subj)
        if b is None:
            print("== %s: missing in exmail" % subj)
            continue
        lines = ["  GetPropertiesSpecific %s: lab %r, exmail %r" % (k, v, b["specific"].get(k)) for k, v in a["specific"].items() if v != b["specific"].get(k)]
        for part in ("all", "ics"):
            only_lab = sorted(set(a[part]) - set(b[part]) - SKIP)
            only_local = sorted(set(b[part]) - set(a[part]) - SKIP)
            if every:
                lines += ["  %s only lab: %s" % (part, ", ".join("%s=%r" % (k, a[part][k]) for k in only_lab))]
                lines += ["  %s only exmail: %s" % (part, ", ".join("%s=%r" % (k, b[part][k]) for k in only_local))]
        print("== %s" % subj)
        print("\n".join(lines))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lab", action="store_true")
    ap.add_argument("--local", metavar="BIN")
    ap.add_argument("--all", action="store_true")
    ap.add_argument("--audit", action="store_true", help="also ask every property id of every item")
    ap.add_argument("--save", help="write both results to this JSON file")
    ap.add_argument("--port", type=int, default=19743)
    a = ap.parse_args()
    res = {}
    if a.lab:
        res["lab"] = run(md.lab_target(0), a.audit)
    if a.local:
        with md.LocalServer(a.local, a.port) as t:
            res["local"] = run(t, a.audit)
    if a.save:
        json.dump(res, open(a.save, "w"), indent=1, default=str)
    if len(res) == 2:
        report(res["lab"], res["local"], a.all)
    else:
        print(json.dumps(res, indent=1, default=str))


if __name__ == "__main__":
    main()
