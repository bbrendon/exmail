#!/usr/bin/env python3
"""NSPI over MAPI/HTTP (MS-OXCMAPIHTTP 2.2.5, MS-OXNSPI) probe: the lab Exchange against exmail.

Usage: tests/e2e/.venv/bin/python tests/live/nspi_wire.py [--lab] [--local BIN] [--show-headers]
Runs Bind, GetSpecialTable, UpdateStat, DnToMinId (own DN), GetProps (own entry), ResolveNamesW (own SMTP address),
QueryRows (GAL) and Unbind on each target and prints the decoded, normalised results side by side. The lab password
is read from analysis/raw/lab-credentials.txt and never printed.
"""
import argparse
import os
import re
import struct
import sys
import uuid
import warnings

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mapi_diff  # noqa: E402
from mapi_wire import R, p32, ec_name, tag_name, read_value  # noqa: E402
import requests  # noqa: E402

warnings.filterwarnings("ignore")


class Nspi:
    def __init__(self, target):
        self.t = target
        self.s = requests.Session()
        self.s.verify = False
        if target.mode == "ntlm":
            from requests_ntlm import HttpNtlmAuth
            self.s.auth = HttpNtlmAuth(target.user, target.pw)
        else:
            self.s.auth = (target.user, target.pw)
        self.client = str(uuid.uuid4()).upper()
        self.seq = 0
        self.last = None

    def post(self, rtype, body):
        self.seq += 1
        path = "/mapi/nspi/" + ("?MailboxId=" + self.t.mailbox_id if self.t.mailbox_id else "")
        h = {"Content-Type": "application/mapi-http", "X-RequestType": rtype, "X-RequestId": "{%s}:%d" % (str(uuid.uuid4()).upper(), self.seq),
             "X-ClientInfo": "{%s}:%d" % (self.client, self.seq), "X-ClientApplication": "Outlook/16.0.17928.20000"}
        r = self.s.post(self.t.base + path, data=body, headers=h)
        self.last = r
        data = r.content
        if data.startswith(b"PROCESSING") or data.startswith(b"PENDING") or data.startswith(b"DONE"):
            data = data[data.index(b"\r\n\r\n") + 4:]
        return r.status_code, r.headers.get("X-ResponseCode"), data


def stat(sort=0, cont=0, cur=0, delta=0, numpos=0, total=0, cp=1252):
    return struct.pack("<9I", sort, cont, cur, delta & 0xFFFFFFFF, numpos, total, cp, 0x409, 0x409)


def tags_arr(ts):
    return p32(len(ts)) + b"".join(p32(t) for t in ts)


def u32s(b, off):
    return struct.unpack_from("<I", b, off)[0]


def show(label, st, code, d, out):
    out.append("%s http=%s code=%s len=%d" % (label, st, code, len(d)))
    for i in range(0, len(d), 48):
        out.append("    %s" % d[i:i + 48].hex())


def run(target, show_headers, ops):
    n = Nspi(target)
    out = []
    st, code, d = n.post("Bind", struct.pack("<IB", 0, 1) + stat() + p32(0))
    show("Bind", st, code, d, out)
    if show_headers:
        for k, v in n.last.headers.items():
            out.append("  hdr %s: %s" % (k, re.sub(r"=[^;,]*", "=<v>", v) if k.lower() == "set-cookie" else v))
    smtp = target.user
    dn = target.essdn
    cols = [0x3001001F, 0x39FE001F, 0x0FFF0102, 0x3900 << 16 | 3, 0x3A00001F, 0x3002001F, 0x300B0102, 0x8C6D0102, 0x3003001F]
    if "special" in ops:
        st, code, d = n.post("GetSpecialTable", p32(0) + b"\x01" + stat() + b"\x01" + p32(0) + p32(0))
        show("GetSpecialTable", st, code, d, out)
    if "updatestat" in ops:
        st, code, d = n.post("UpdateStat", p32(0) + b"\x01" + stat() + b"\x01" + p32(0))
        show("UpdateStat", st, code, d, out)
    if "dn" in ops:
        st, code, d = n.post("DNToMId", p32(0) + b"\x01" + p32(1) + dn.encode() + b"\0" + p32(0))
        show("DNToMId", st, code, d, out)
        mid = u32s(d, 8 + 1 + 4) if len(d) >= 17 else 0
        out.append("  mid=0x%x" % mid)
        if "getprops" in ops and mid:
            body = p32(0) + b"\x01" + stat(cur=mid) + b"\x01" + tags_arr(cols) + p32(0)
            st, code, d = n.post("GetProps", body)
            show("GetProps", st, code, d, out)
    if "resolve" in ops:
        for nm in (smtp, "nobody-here@example.org"):
            body = p32(0) + b"\x01" + stat() + b"\x01" + tags_arr(cols) + b"\x01" + p32(1) + (nm.encode("utf-16le") + b"\0\0") + p32(0)
            st, code, d = n.post("ResolveNames", body)
            show("ResolveNames", st, code, d, out)
    if "query" in ops:
        body = p32(0) + b"\x01" + stat(cont=0) + p32(0) + p32(5) + b"\x01" + tags_arr(cols) + p32(0)
        st, code, d = n.post("QueryRows", body)
        show("QueryRows", st, code, d, out)
    st, code, d = n.post("Unbind", p32(0) + p32(0))
    show("Unbind", st, code, d, out)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lab", action="store_true")
    ap.add_argument("--local")
    ap.add_argument("--show-headers", action="store_true")
    ap.add_argument("--ops", default="special,updatestat,dn,getprops,resolve,query")
    a = ap.parse_args()
    if a.lab:
        print("\n".join(run(mapi_diff.lab_target(0), a.show_headers, a.ops)))
    if a.local:
        with mapi_diff.LocalServer(a.local) as t:
            t.autodiscover()
            print("\n".join(run(t, a.show_headers, a.ops)))


if __name__ == "__main__":
    main()
