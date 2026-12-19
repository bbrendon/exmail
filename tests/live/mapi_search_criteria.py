#!/usr/bin/env python3
"""Outlook's Reminders / To-Do search criteria (decoded from a raw dump) set on a search folder of the lab Exchange
and/or exmail: which parts of the restriction does the store accept (RopSetSearchCriteria result) and what does
GetSearchCriteria answer.  Usage: tests/e2e/.venv/bin/python tests/live/mapi_search_criteria.py [--lab] [--local BIN]
The lab password is read from analysis/raw/lab-credentials.txt and never printed; the created folder is deleted."""
import argparse
import os
import struct
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mapi_diff  # noqa: E402
from mapi_wire import *  # noqa: E402,F401,F403

G_COMMON = bytes.fromhex("0820060000000000c000000000000046")
G_APPT = bytes.fromhex("0220060000000000c000000000000046")


def u16(n):
    return struct.pack("<H", n)


def u32(n):
    return struct.pack("<I", n)


def prop_ne_parent(fid):
    # RES_PROPERTY, RELOP_NE, PidTagParentSvrId, value: ServerId (type 1 + FID + 12 zero bytes)
    sid = b"\x01" + struct.pack("<Q", fid) + b"\0" * 12
    tag = struct.pack("<I", 0x0E0900FB)
    return b"\x04\x05" + tag + tag + u16(len(sid)) + sid


def content_prefix_class(cls, flags=0):
    s = cls.encode("utf-16-le") + b"\0\0"
    return b"\x03" + u32(2 | (flags << 16)) + u32(0x001A001F) + u32(0x001A001F) + s


def prop_bool(tag, v=1):
    return b"\x04\x04" + u32(tag) + u32(tag) + bytes([v])


def AND(*r):
    return b"\x00" + u16(len(r)) + b"".join(r)


def OR(*r):
    return b"\x01" + u16(len(r)) + b"".join(r)


def NOT(r):
    return b"\x02" + r


def EXIST(tag):
    return b"\x08" + u32(tag)


def BITMASK_EQ0(tag, mask):
    return b"\x06\x00" + u32(tag) + u32(mask)


def run(target):
    out = []
    c = target.client()
    s = mapi_diff.Sess(c, target.essdn)
    ids = []
    i = s.slot()
    out_r = s.run(rop_get_ids_from_names(0, [(G_COMMON, ("lid", 0x8503)), (G_APPT, ("lid", 0x8223))], 2))
    idx, code = out_r.head(0x56)
    if code:
        return ["GetIdsFromNames -> %s" % ec_name(code)]
    out_r.r.u8() if False else None
    n = out_r.r.u16()
    ids = [out_r.r.u16() for _ in range(n)]
    s.used.discard(i)
    rem_set, recur = (ids[0] << 16) | 0x000B, (ids[1] << 16) | 0x000B
    root, _ = s.open_folder(s.root)
    sf = s.slot()
    name = "mapi-sc-probe"
    code, info = s.run(rop_create_search_folder(root, sf, name, "", 1)).create_folder()
    out.append("CreateFolder(search, OpenExisting=1) -> %s existing=%s" % (ec_name(code), info and info["existing"]))
    if code:
        return out
    fid = info["fid"]
    parents = [s.deleted, s.outbox, s.sent, s.fids[2]]
    not_parent = AND(*[prop_ne_parent(f) for f in parents])
    reminders = AND(not_parent, AND(NOT(AND(EXIST(0x001A001F), content_prefix_class("IPM.Schedule"))), BITMASK_EQ0(0x0E070003, 4),
                                    OR(prop_bool(rem_set), AND(EXIST(recur), prop_bool(recur)))))
    todo = AND(OR(content_prefix_class("IPM.Contact", 1), content_prefix_class("IPM.DistList", 1)), *[prop_ne_parent(f) for f in parents[:3]])
    variants = [
        ("reminders (Outlook)", reminders), ("parent-NE only", not_parent), ("single parent-NE", prop_ne_parent(s.deleted)),
        ("named props only", OR(prop_bool(rem_set), AND(EXIST(recur), prop_bool(recur)))), ("class+bitmask only", AND(NOT(AND(EXIST(0x001A001F), content_prefix_class("IPM.Schedule"))), BITMASK_EQ0(0x0E070003, 4))),
        ("contact prefix (IGNORECASE) + parents", todo),
    ]
    for label, restr in variants:
        for flags in (0x26, 0x20026):
            code = s.run(rop_set_search_criteria(sf, restr, [s.ipm], flags)).skip_status(0x30)
            out.append("SetSearchCriteria(%s flags=0x%X) -> %s" % (label, flags, ec_name(code)))
    code, d = s.run(rop_get_search_criteria(sf, 1, 1)).get_search_criteria()
    out.append("GetSearchCriteria -> %s %s" % (ec_name(code), d and ("restr_len=%d fids=%d state=0x%X" % (len(d["restriction"]), len(d["fids"]), d["state"]))))
    s.free(sf)
    s.run(rop_delete_folder(root, fid, 0x5)).delete_folder()
    # a second CreateFolder with OpenExisting=0 on an existing search folder name
    sf2 = s.slot()
    code, info = s.run(rop_create_search_folder(root, sf2, name, "", 0)).create_folder()
    out.append("CreateFolder(search new) -> %s" % ec_name(code))
    code2, info2 = s.run(rop_create_search_folder(root, s.slot(), name, "", 0)).create_folder()
    out.append("CreateFolder(search again, OpenExisting=0) -> %s" % ec_name(code2))
    code3, info3 = s.run(rop_create_search_folder(root, s.slot(), name, "", 1)).create_folder()
    out.append("CreateFolder(search again, OpenExisting=1) -> %s existing=%s" % (ec_name(code3), info3 and info3["existing"]))
    if info:
        s.run(rop_delete_folder(root, info["fid"], 0x5)).delete_folder()
    c.disconnect()
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lab", action="store_true")
    ap.add_argument("--local")
    a = ap.parse_args()
    if a.lab:
        print("== lab"); print("\n".join(run(mapi_diff.lab_target(0))))
    if a.local:
        with mapi_diff.LocalServer(a.local) as t:
            t.autodiscover()
            print("== exmail"); print("\n".join(run(t)))


if __name__ == "__main__":
    main()
