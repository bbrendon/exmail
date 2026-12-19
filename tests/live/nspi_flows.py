#!/usr/bin/env python3
"""Decodes the address-book (NSPI over MAPI/HTTP, MS-OXCMAPIHTTP 2.2.5) requests and responses in a mitmproxy recording
of Outlook (scratch/mitm/flows/*.mitm), so the lab Exchange's answers and exmail's can be read side by side.

Usage (needs mitmproxy, e.g. scratch/mitm/venv):
  scratch/mitm/venv/bin/python tests/live/nspi_flows.py FLOWS [--types Bind,DNToMId,...] [--from N] [--to N] [--hex]

The output holds directory content of the test accounts; keep it out of the repository.
"""

import argparse
import struct
import sys


class R:
    def __init__(self, b, pos=0):
        self.b, self.p = b, pos

    def take(self, n):
        if self.p + n > len(self.b):
            raise ValueError("short buffer at %d (+%d of %d)" % (self.p, n, len(self.b)))
        v = self.b[self.p:self.p + n]
        self.p += n
        return v

    def u8(self):
        return self.take(1)[0]

    def u16(self):
        return struct.unpack("<H", self.take(2))[0]

    def u32(self):
        return struct.unpack("<I", self.take(4))[0]

    def u64(self):
        return struct.unpack("<Q", self.take(8))[0]

    def cstr(self):
        i = self.b.index(b"\0", self.p)
        v = self.b[self.p:i]
        self.p = i + 1
        return v.decode("latin-1")

    def wstr(self):
        i = self.p
        while self.b[i:i + 2] != b"\0\0":
            i += 2
        v = self.b[self.p:i]
        self.p = i + 2
        return v.decode("utf-16le", "replace")

    def left(self):
        return len(self.b) - self.p


def stat(r):
    v = struct.unpack("<9I", r.take(36))
    return "stat(sort=%#x cont=%#x cur=%#x delta=%d numpos=%d total=%d cp=%d)" % v[:7]


def tag_array(r):
    n = r.u32()
    return [r.u32() for _ in range(n)]


def tname(t):
    return "%08X" % t


def value(r, ptype, has_prefix=True):
    """AddressBookPropertyValue: HasValue byte before strings, binaries and GUIDs."""
    mv = ptype & 0x1000
    base = ptype & 0x0FFF
    if mv:
        if has_prefix:
            if r.u8() == 0:
                return None
        n = r.u32()
        return [value(r, base, True) for _ in range(n)]
    if base in (0x001E, 0x001F, 0x0102, 0x0048, 0x00FB, 0x00FD):
        if has_prefix and r.u8() == 0:
            return None
        if base == 0x001E:
            return r.cstr()
        if base == 0x001F:
            return r.wstr()
        if base == 0x0048:
            return "guid:" + r.take(16).hex()
        n = r.u32()
        return "bin[%d]%s" % (n, r.take(n).hex()[:80])
    if base == 0x0003 or base == 0x000A:
        v = r.u32()
        return ("err:%#x" % v) if base == 0x000A else v
    if base == 0x0002:
        return r.u16()
    if base == 0x000B:
        return bool(r.u8())
    if base in (0x0040, 0x0014):
        return r.u64()
    if base == 0x0001:
        return None
    raise ValueError("type %#x" % ptype)


def value_list(r):
    n = r.u32()
    out = []
    for _ in range(n):
        t = r.u32()
        out.append((t, value(r, t & 0xFFFF)))
    return out


def row_set(r):
    """AddressBookPropertyRow set: columns, then rows (Flags, values; flagged values when Flags=1)."""
    cols = tag_array(r)
    n = r.u32()
    rows = []
    for _ in range(n):
        flags = r.u8()
        row = []
        for c in cols:
            pt = c & 0xFFFF
            if flags == 1:
                f = r.u8()
                if f == 1:
                    row.append((c, None))
                    continue
                if f == 0x0A:
                    row.append((c, "err:%#x" % r.u32()))
                    continue
            row.append((c, value(r, pt)))
        rows.append(row)
    return cols, rows


def fmt_vals(vals, indent="      "):
    return ["%s%s = %r" % (indent, tname(t), v) for t, v in vals]


def decode_req(t, b):
    r = R(b)
    out = []
    try:
        if t == "Bind":
            out.append("flags=%#x hasstate=%d %s" % (r.u32(), r.u8(), stat(r)))
        elif t == "DNToMId":
            r.u32()
            if r.u8():
                n = r.u32()
                out.append("names=%r" % [r.cstr() for _ in range(n)])
            else:
                out.append("names=None")
        elif t == "GetProps":
            flags = r.u32()
            st = stat(r) if r.u8() else "no-stat"
            tags = tag_array(r) if r.u8() else None
            out.append("flags=%#x %s tags=%s" % (flags, st, None if tags is None else [tname(x) for x in tags]))
        elif t == "GetSpecialTable":
            flags = r.u32()
            st = stat(r) if r.u8() else "no-stat"
            ver = r.u32() if r.u8() else None
            out.append("flags=%#x %s version=%r" % (flags, st, ver))
        elif t in ("ResolveNames",):
            r.u32()
            st = stat(r) if r.u8() else "no-stat"
            tags = tag_array(r) if r.u8() else None
            names = []
            if r.u8():
                n = r.u32()
                names = [r.wstr() for _ in range(n)]
            out.append("%s tags=%s names=%r" % (st, None if tags is None else [tname(x) for x in tags], names))
        elif t == "GetMatches":
            r.u32()
            st = stat(r) if r.u8() else "no-stat"
            out.append("%s rest=%s" % (st, b[r.p:].hex()[:160]))
        elif t == "QueryRows":
            flags = r.u32()
            st = stat(r) if r.u8() else "no-stat"
            n = r.u32()
            mids = [r.u32() for _ in range(n)]
            cnt = r.u32()
            tags = tag_array(r) if r.u8() else None
            out.append("flags=%#x %s mids=%s count=%d tags=%s" % (flags, st, [hex(m) for m in mids], cnt, None if tags is None else [tname(x) for x in tags]))
        else:
            out.append("body=%s" % b.hex()[:200])
    except Exception as e:  # noqa: BLE001
        out.append("(request decode error: %s) body=%s" % (e, b.hex()[:200]))
    return out


def decode_rsp(t, b):
    r = R(b)
    out = []
    try:
        st, ec = r.u32(), r.u32()
        out.append("status=%d ec=%#x" % (st, ec))
        if t == "DNToMId":
            if r.u8():
                n = r.u32()
                out.append("mids=%s" % [hex(r.u32()) for _ in range(n)])
        elif t == "GetProps":
            cp = r.u32()
            if r.u8():
                out.append("codepage=%d" % cp)
                out.extend(fmt_vals(value_list(r)))
        elif t == "GetSpecialTable":
            cp = r.u32()
            ver = r.u32() if r.u8() else None
            out.append("codepage=%d version=%r" % (cp, ver))
            if r.u8():
                n = r.u32()
                for i in range(n):
                    out.append("    row %d:" % i)
                    out.extend(fmt_vals(value_list(r)))
        elif t in ("ResolveNames", "GetMatches", "QueryRows"):
            out.append("rest=%s" % b[r.p:].hex()[:400])
        elif t == "Bind":
            out.append("guid=%s" % r.take(16).hex())
        if r.left() > 4:
            out.append("(+%d bytes after decode)" % (r.left() - 4))
    except Exception as e:  # noqa: BLE001
        out.append("(response decode error: %s) body=%s" % (e, b.hex()[:300]))
    return out


def strip_framing(data):
    if data.startswith((b"PROCESSING", b"PENDING", b"DONE")):
        i = data.find(b"\r\n\r\n")
        if i >= 0:
            return data[i + 4:]
    return data


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("flows")
    ap.add_argument("--types", default="")
    ap.add_argument("--from", dest="first", type=int, default=0)
    ap.add_argument("--to", dest="last", type=int, default=1 << 30)
    ap.add_argument("--hex", action="store_true")
    a = ap.parse_args()
    from mitmproxy import io

    want = set(x for x in a.types.split(",") if x)
    with open(a.flows, "rb") as f:
        for idx, fl in enumerate(io.FlowReader(f).stream()):
            if not (a.first <= idx < a.last):
                continue
            rq, rs = fl.request, fl.response
            if "/mapi/nspi" not in rq.path or rs is None or rs.status_code != 200:
                continue
            t = rq.headers.get("x-requesttype", "")
            if want and t not in want:
                continue
            print("#%d %s  %s" % (idx, t, " ".join(decode_req(t, rq.content))))
            body = strip_framing(rs.content)
            for line in decode_rsp(t, body):
                print("    " + line)
            if a.hex:
                print("    hex " + body.hex())


if __name__ == "__main__":
    sys.exit(main())
