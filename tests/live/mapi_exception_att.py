#!/usr/bin/env python3
"""Exception attachments of a recurring appointment over MAPI: the lab Exchange against exmail.

An EWS CreateItem makes a daily series (6 occurrences); EWS DeleteItem on one occurrence id and UpdateItem on another
create a deleted and a modified exception (the same requests on both servers). Over MAPI the script then reads what
Outlook reads: PidTagHasAttachments of the master, its attachment table, every attachment's properties and the embedded
message of each exception (OpenEmbeddedMessage), and prints them normalised. Everything created is deleted again.

Usage:
  tests/e2e/.venv/bin/python tests/live/mapi_exception_att.py --lab [--raw]        (reatest1 only)
  tests/e2e/.venv/bin/python tests/live/mapi_exception_att.py --local BIN
  both flags: run both and print the diff.
Credentials are read from analysis/raw/lab-credentials.txt by mapi_diff.py and never printed.
"""
import argparse
import difflib
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mapi_diff as md  # noqa: E402
import mapi_recur as mr  # noqa: E402
from mapi_wire import *  # noqa: E402,F401,F403


def rop_get_attach_table(in_idx, out_idx, flags=0, lid=0):
    return p8(0x21) + p8(lid) + p8(in_idx) + p8(out_idx) + p8(flags)


def rop_open_embedded(in_idx, out_idx, mode=0, lid=0):
    return p8(0x46) + p8(lid) + p8(in_idx) + p8(out_idx) + p16(1252) + p8(mode)


ATT_COLS = [0x0E210003, 0x37050003, 0x3001001F, 0x7FFE000B, 0x7FFD0003, 0x7FFA0003, 0x370B0003, 0x7FFB0040, 0x7FFC0040, 0x0FFE0003, 0x37020102]
SKIP_MSG = mr.SKIP | {0x0E1B, 0x0E08, 0x3FDE, 0x66C3, 0x3FF1, 0x0E2F, 0x0E23, 0x0E0B, 0x0C17, 0x0FF4, 0x0FF7}


def dump_props(props, raw, nm=None):
    lines = []
    for t, v in sorted(props, key=lambda x: x[0]):
        if (t >> 16) in SKIP_MSG:
            continue
        label = (nm or {}).get(t >> 16) or "0x%04X/0x%04X" % (t >> 16, t & 0xFFFF)
        lines.append("    %s = %s" % (label, mr.fmt_value(v, raw)))
    return lines


def read_attachments(s, fid, mid, raw):
    m, c = md.open_msg(s, fid, mid)
    if c:
        return ["  cannot open: %s" % ec_name(c)]
    out = []
    code, props = s.run(rop_get_props_all(m)).get_props_all()
    ids = sorted({t >> 16 for t, _ in props if (t >> 16) >= 0x8000})
    nm = mr.names_of(s, m, ids) if ids else {}
    named = {t >> 16: v for t, v in props}
    out.append("  PidTagHasAttachments = %s" % mr.fmt_value(dict((t >> 16, v) for t, v in props).get(0x0E1B), raw))
    t = s.slot()
    code = s.run(rop_get_attach_table(m, t)).head(0x21)[1]
    if code:
        out.append("  attachment table: %s" % ec_name(code))
        s.used.discard(t)
        s.free(m)
        return out
    s.run(rop_set_columns(t, ATT_COLS)).skip_status(0x12)
    code, d = s.run(rop_query_rows(t, 50, 1)).query_rows(ATT_COLS)
    s.free(t)
    rows = []
    for row in d["rows"]:
        r = dict(row)
        rows.append((r[ATT_COLS[7]] if not isinstance(r[ATT_COLS[7]], tuple) or r[ATT_COLS[7]][0] != "error" else (0, 0), r))
    out.append("  attachment table: %d rows" % len(d["rows"]))
    for i, (_, r) in enumerate(sorted(rows, key=lambda x: repr(x[0]))):
        out.append("  attachment %d" % i)
        for c in ATT_COLS[1:]:
            out.append("    0x%04X = %s" % (c >> 16, mr.fmt_value(r[c], raw)))
    for row in d["rows"]:
        num = dict(row)[ATT_COLS[0]]
        a = s.slot()
        code = s.run(rop_open_attach(m, a, num)).head(0x22)[1]
        if code:
            out.append("  open attachment %s: %s" % (num, ec_name(code)))
            s.used.discard(a)
            continue
        code, aprops = s.run(rop_get_props_all(a)).get_props_all()
        out.append("  attachment properties (all):")
        out += dump_props(aprops, raw)
        e = s.slot()
        code = s.run(rop_open_embedded(a, e)).head(0x46)[1]
        if code:
            out.append("  open embedded message: %s" % ec_name(code))
            s.used.discard(e)
        else:
            code, eprops = s.run(rop_get_props_all(e)).get_props_all()
            eids = sorted({t >> 16 for t, _ in eprops if (t >> 16) >= 0x8000})
            enm = mr.names_of(s, e, eids) if eids else {}
            out.append("  embedded message properties:")
            out += dump_props(eprops, raw, enm)
            probe = [0x0037001F, 0x0E1D001F, 0x1000001F, 0x00170003, 0x00360003, 0x30070040, 0x30080040]
            code, row = s.run(rop_get_props(e, probe)).get_props(probe)
            out.append("  embedded probe: %s" % "; ".join("0x%04X=%s" % (t >> 16, mr.fmt_value(v, raw)) for t, v in (row or [])))
            s.free(e)
        s.free(a)
    s.free(m)
    return out


def run(target, raw, keep):
    ews = mr.ews_for(target)
    mr.delete_all(ews, [])
    try:
        subj = "%s exceptions" % mr.PREFIX
        mr.create_case(ews, "exceptions", subj)
        mr.modify_exceptions(ews, subj)
        c = target.client()
        try:
            s = md.Sess(c, target.essdn)
            fid = mr.calendar_fid(s) & 0xFFFFFFFFFFFFFFFF
            f, code = s.open_folder(fid)
            t = s.slot()
            s.run(rop_get_contents(f, t, 0)).table_count(0x05)
            cols = [T["PR_SUBJECT"], T["PR_MID"]]
            s.run(rop_set_columns(t, cols)).skip_status(0x12)
            code, d = s.run(rop_query_rows(t, 200, 1)).query_rows(cols)
            s.free(t)
            lines = []
            for row in d["rows"]:
                r = dict(row)
                if str(r.get(T["PR_SUBJECT"])).startswith(subj):
                    lines += read_attachments(s, fid, r[T["PR_MID"]] & 0xFFFFFFFFFFFFFFFF, raw)
            s.free(f)
        finally:
            c.disconnect()
        return lines
    finally:
        if not keep:
            mr.delete_all(ews, [])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lab", action="store_true")
    ap.add_argument("--local", metavar="BIN")
    ap.add_argument("--lab-user", type=int, default=0, help="index of the lab account in lab-credentials.txt (0: reatest1, 1: reatest2)")
    ap.add_argument("--raw", action="store_true")
    ap.add_argument("--keep", action="store_true")
    ap.add_argument("--port", type=int, default=19443)
    a = ap.parse_args()
    res = {}
    if a.lab:
        res["lab"] = run(md.lab_target(a.lab_user), a.raw, a.keep)
    if a.local:
        with md.LocalServer(a.local, a.port) as t:
            res["local"] = run(t, a.raw, a.keep)
    if len(res) == 1:
        print("\n".join(next(iter(res.values()))))
    elif len(res) == 2:
        d = list(difflib.unified_diff(res["lab"], res["local"], "lab", "local", lineterm="", n=1))
        print("\n".join(d) if d else "SAME (%d lines)" % len(res["lab"]))
        sys.exit(1 if d else 0)


if __name__ == "__main__":
    main()
