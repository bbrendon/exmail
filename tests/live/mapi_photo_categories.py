#!/usr/bin/env python3
"""Categories set over EWS, contact photos and the files of tasks over MAPI: the lab Exchange against exmail.

In a fixture folder: a message gets categories by EWS UpdateItem and is downloaded (ICS); a contact gets a photo
(an attachment flagged PidTagAttachmentContactPhoto, as Outlook writes it) and a task a file over MAPI; EWS reads
them; the attachments are deleted again. The folder is deleted at the end.

Usage:
  tests/e2e/.venv/bin/python tests/live/mapi_photo_categories.py --lab --local BIN     (reatest1; both: print the diff)
Credentials are read from analysis/raw/lab-credentials.txt by mapi_diff.py (EX_RAW_DIR) and never printed.
"""
import argparse
import difflib
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mapi_diff as md  # noqa: E402
import mapi_recur as mr  # noqa: E402
from mapi_wire import *  # noqa: E402,F401,F403

FOLDER = "ZZPC-photo-categories"
GUID_ADDRESS = bytes.fromhex("0420060000000000c000000000000046")
PHOTO = bytes.fromhex("ffd8ffe000104a46494600010101006000600000ffd9")


def tags(xml, name):
    return re.findall(r"<t:%s(?: [^>]*)?>([^<]*)</t:%s>" % (name, name), xml)


def ews_items(ews):
    x = ews.call('<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape>'
                 '<m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="folder:DisplayName"/><t:FieldURIOrConstant><t:Constant Value="%s"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction>'
                 '<m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>' % FOLDER)
    fid = re.search(r'FolderId Id="([^"]+)"', x).group(1)
    x = ews.call('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape>'
                 '<m:ParentFolderIds><t:FolderId Id="%s"/></m:ParentFolderIds></m:FindItem>' % fid)
    return {s: (i, k) for i, k, s in re.findall(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]+)"/><t:Subject>([^<]*)</t:Subject>', x)}


def ews_view(ews, subject):
    i, _ = ews_items(ews)[subject]
    x = ews.call('<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="%s"/></m:ItemIds></m:GetItem>' % i)
    atts = [(tags(a, "Name"), tags(a, "ContentType"), tags(a, "IsContactPhoto")) for a in re.findall(r"<t:FileAttachment>.*?</t:FileAttachment>", x, re.S)]
    return "  EWS %s: HasAttachments=%s HasPicture=%s attachments=%s" % (subject, tags(x, "HasAttachments"), tags(x, "HasPicture"), atts)


def set_categories(ews, subject, cats):
    i, k = ews_items(ews)[subject]
    change = ('<t:SetItemField><t:FieldURI FieldURI="item:Categories"/><t:Message><t:Categories>%s</t:Categories></t:Message></t:SetItemField>' % "".join("<t:String>%s</t:String>" % c for c in cats)
              if cats else '<t:DeleteItemField><t:FieldURI FieldURI="item:Categories"/></t:DeleteItemField>')
    x = ews.call('<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="%s" ChangeKey="%s"/>'
                 '<t:Updates>%s</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>' % (i, k, change))
    return ews.ok(x)


def downloaded_keywords(s, fslot, state):
    toks, _, code = md.sync_download(s, fslot, state)
    found = [(t & 0xFFFF, [x.decode("utf-16-le").rstrip("\0") for x in v]) for t, v in toks or [] if not isinstance(t, str) and t & 0xFFFF == 0x101F and t >> 16 >= 0x8000]
    return "  download: %d changes, named PT_MV_UNICODE %s" % (sum(1 for t, _ in toks or [] if t == 0x40120003), found), md.final_state(toks or [])


def attach(s, fslot, fid, subject, cls, files, extra):
    m = s.slot()
    code, _ = s.run(rop_create_message(fslot, m, fid, 0)).create_message()
    s.run(rop_set_props(m, [(T["PR_MESSAGE_CLASS"], cls), (T["PR_SUBJECT"], subject)] + extra)).set_props()
    for name, data, photo in files:
        a = s.slot()
        s.run(rop_create_attach(m, a)).head(0x23)
        props = [(0x37050003, 1), (0x3707001F, name), (0x37010102, data)]
        if photo:
            props += [(0x7FFE000B, True), (0x7FFF000B, True)]
        s.run(rop_set_props(a, props)).set_props()
        s.run(rop_save_attach(m, a)).head(0x25)
        s.free(a)
    code, mid = s.run(rop_save(m, m, 0x0C)).save()
    s.free(m)
    return mid


def mapi_view(s, fid, mid, label, has_id):
    m, c = md.open_msg(s, fid, mid)
    if c:
        return "  MAPI %s: cannot open %s" % (label, ec_name(c))
    cols = [0x0E210003, 0x3707001F, 0x37050003, 0x7FFF000B, 0x7FFE000B]
    t = s.slot()
    s.run(rop_get_attach_table(m, t)).head(0x21)
    s.run(rop_set_columns(t, cols)).skip_status(0x12)
    _, d = s.run(rop_query_rows(t, 50, 1)).query_rows(cols)
    s.free(t)
    rows = [[mr.fmt_value(dict(r)[c], False) for c in cols[1:]] for r in d["rows"]]
    want = [0x0E1B000B] + ([has_id << 16 | 0x000B] if has_id else [])
    _, row = s.props(m, want)
    s.free(m)
    return "  MAPI %s: HasAttach/HasPicture=%s attachments=%s" % (label, [mr.fmt_value(v, False) for _, v in row], rows)


def delete_attachments(s, fid, mid):
    m = s.slot()
    s.run(rop_open_message(0, m, fid, mid, 1)).open_message()
    t = s.slot()
    s.run(rop_get_attach_table(m, t)).head(0x21)
    s.run(rop_set_columns(t, [0x0E210003])).skip_status(0x12)
    _, d = s.run(rop_query_rows(t, 50, 1)).query_rows([0x0E210003])
    s.free(t)
    for r in d["rows"]:
        s.run(p8(0x24) + p8(0) + p8(m) + p32(dict(r)[0x0E210003])).head(0x24)
    s.run(rop_save(m, m, 0x0C)).save()
    s.free(m)


def rop_get_attach_table(in_idx, out_idx):
    return p8(0x21) + p8(0) + p8(in_idx) + p8(out_idx) + p8(0)


def run(target):
    ews = mr.ews_for(target)
    c = target.client()
    out = []
    try:
        s = md.Sess(c, target.essdn)
        fslot, fid = md.create_fixture(s, FOLDER)
        try:
            md.add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "ZZPC mail"), (0x1000001F, "words")])
            line, state = downloaded_keywords(s, fslot, {})
            out.append(line)
            for cats in (["Blue Category", "ZZPC own"], ["Red Category"], []):
                out.append("  EWS UpdateItem categories %s: %s" % (cats, set_categories(ews, "ZZPC mail", cats)))
                line, state = downloaded_keywords(s, fslot, state)
                out.append(line)
            code, ids = s.run(rop_get_ids_from_names(fslot, [(GUID_ADDRESS, ("lid", 0x8015))], 2)).ids_from_names()
            has = ids[0] if not code else sys.exit("GetIdsFromNames: " + ec_name(code))
            # Outlook writes PidLidHasPicture with the photo; the second contact leaves it out to show who sets it.
            with_flag = attach(s, fslot, fid, "ZZPC contact", "IPM.Contact", [("ContactPicture.jpg", PHOTO, True), ("cv.txt", b"cv", False)], [(has << 16 | 0x000B, True)])
            without = attach(s, fslot, fid, "ZZPC bare", "IPM.Contact", [("ContactPicture.jpg", PHOTO, True)], [])
            task = attach(s, fslot, fid, "ZZPC task", "IPM.Task", [("t.txt", b"task file", False)], [])
            for label, mid in [("ZZPC contact", with_flag), ("ZZPC bare", without), ("ZZPC task", task)]:
                out.append(ews_view(ews, label))
                out.append(mapi_view(s, fid, mid, label, has if label != "ZZPC task" else 0))
            for label, mid in [("ZZPC contact", with_flag), ("ZZPC task", task)]:
                delete_attachments(s, fid, mid)
                out.append("  attachments deleted")
                out.append(ews_view(ews, label))
                out.append(mapi_view(s, fid, mid, label, has if label != "ZZPC task" else 0))
        finally:
            md.drop_fixture(s, fslot, fid)
    finally:
        c.disconnect()
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lab", action="store_true")
    ap.add_argument("--local", metavar="BIN")
    ap.add_argument("--port", type=int, default=19643)
    a = ap.parse_args()
    res = {}
    if a.lab:
        res["lab"] = run(md.lab_target(0))
    if a.local:
        with md.LocalServer(a.local, a.port) as t:
            res["local"] = run(t)
    for k, v in res.items():
        print("== %s\n%s" % (k, "\n".join(v)))
    if len(res) == 2:
        d = list(difflib.unified_diff(res["lab"], res["local"], "lab", "local", lineterm="", n=1))
        print("\n".join(d) if d else "SAME (%d lines)" % len(res["lab"]))


if __name__ == "__main__":
    main()
