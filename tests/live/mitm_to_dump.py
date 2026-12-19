#!/usr/bin/env python3
"""Converts a mitmproxy recording of Outlook's MAPI/HTTP traffic (scratch/mitm/flows/*.mitm) into the raw MAPI dump
format the server writes (EXMAIL_MAPI_DUMP), one file per session, so tests/live/mapi_replay.py can decode a real
Exchange's answers the same way it decodes exmail's.

Usage (needs mitmproxy, e.g. scratch/mitm/venv):
  scratch/mitm/venv/bin/python tests/live/mitm_to_dump.py FLOWS OUTDIR [--from N] [--to N]
  --from/--to  only flows with index in [N, M) (as counted in the recording)
  --host H     only flows sent to host H (exmail1/2.mitm hold lab 192.0.2.104 and exmail traffic side by side)

Each Execute's RPC_HEADER_EXT chain is undone (XOR obfuscation and LZ77 compression, MS-OXCRPC 3.1.4.11) and its
ROP buffer and handle table written as
    HH:MM:SS.mmm REQ <hex of the ROP bytes> H [handle table]
    HH:MM:SS.mmm RSP <hex of the ROP bytes> H [handle table]
Sessions are keyed by the MapiContext cookie the request carries. The output holds mailbox content: test
accounts only, and delete it when done.
"""

import argparse
import os
import re
import struct
import sys

MIN_MATCH = 3


def lz77_decompress(inp, expected):
    """Plain LZ77 (MS-XCA 2.4), as crates/ex-mapi/src/lz.rs decompress."""
    out = bytearray()
    pos = 0
    flags = 0
    left = 0
    nibble_at = None
    while len(out) < expected:
        if left == 0:
            flags = struct.unpack_from("<I", inp, pos)[0]
            pos += 4
            left = 32
        is_match = flags >> 31
        flags = (flags << 1) & 0xFFFFFFFF
        left -= 1
        if not is_match:
            out.append(inp[pos])
            pos += 1
            continue
        meta = struct.unpack_from("<H", inp, pos)[0]
        pos += 2
        offset = (meta >> 3) + 1
        ln = meta & 7
        if ln == 7:
            if nibble_at is not None:
                ln = inp[nibble_at] >> 4
                nibble_at = None
            else:
                nibble_at = pos
                ln = inp[pos] & 0x0F
                pos += 1
            if ln == 15:
                b = inp[pos]
                pos += 1
                if b == 255:
                    v = struct.unpack_from("<H", inp, pos)[0]
                    pos += 2
                    if v == 0:
                        v = struct.unpack_from("<I", inp, pos)[0]
                        pos += 4
                    ln = v - 22
                else:
                    ln = b
                ln += 15
            ln += 7
        ln += MIN_MATCH
        start = len(out) - offset
        for k in range(ln):
            out.append(out[start + k])
    return bytes(out)


def unwrap(buf):
    """RPC_HEADER_EXT chain -> list of payloads (each: RopSize u16, ROPs, handle table)."""
    payloads = []
    pos = 0
    while pos + 8 <= len(buf):
        _ver, flags, size, actual = struct.unpack_from("<HHHH", buf, pos)
        pos += 8
        chunk = buf[pos:pos + size]
        pos += size
        if flags & 0x2:
            chunk = bytes(c ^ 0xA5 for c in chunk)
        if flags & 0x1:
            chunk = lz77_decompress(chunk, actual)
        payloads.append(chunk)
        if flags & 0x4:
            break
    return payloads


def split_payload(p):
    rs = struct.unpack_from("<H", p, 0)[0]
    rops = p[2:rs]
    tail = p[rs:]
    handles = [struct.unpack_from("<I", tail, i)[0] for i in range(0, len(tail) - len(tail) % 4, 4)]
    return rops, handles


def strip_framing(data):
    if data.startswith((b"PROCESSING", b"PENDING", b"DONE")):
        i = data.find(b"\r\n\r\n")
        if i >= 0:
            return data[i + 4:]
    return data


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("flows")
    ap.add_argument("outdir")
    ap.add_argument("--from", dest="first", type=int, default=0)
    ap.add_argument("--to", dest="last", type=int, default=1 << 30)
    ap.add_argument("--host", help="only flows sent to this host (a recording can hold the lab and exmail side by side)")
    a = ap.parse_args()
    from mitmproxy import io

    os.makedirs(a.outdir, exist_ok=True)
    files = {}
    n = 0
    with open(a.flows, "rb") as f:
        for idx, fl in enumerate(io.FlowReader(f).stream()):
            if not (a.first <= idx < a.last):
                continue
            r, s = fl.request, fl.response
            if a.host and r.host != a.host:
                continue
            if s is None or r.headers.get("x-requesttype") != "Execute" or s.status_code != 200:
                continue
            m = re.search(r"MapiContext=([^;]+)", r.headers.get("cookie", ""))
            sess = re.sub(r"[^A-Za-z0-9-]", "", m.group(1))[:40] if m else "nocookie"
            body = r.content
            _flags, rbs = struct.unpack_from("<II", body, 0)
            reqs = unwrap(body[8:8 + rbs])
            rsp = strip_framing(s.content)
            if len(rsp) < 16:
                print("flow %d: Execute response of %d bytes (connection dropped?)" % (idx, len(rsp)), file=sys.stderr)
                continue
            status, err, _f, n_out = struct.unpack_from("<IIII", rsp, 0)
            if status or err:
                print("flow %d: Execute status %d error 0x%x" % (idx, status, err), file=sys.stderr)
                continue
            rsps = unwrap(rsp[16:16 + n_out])
            t = fl.request.timestamp_start
            import time
            ts = time.strftime("%H:%M:%S", time.localtime(t)) + ".%03d" % int((t % 1) * 1000)
            out = files.get(sess)
            if out is None:
                out = files[sess] = open(os.path.join(a.outdir, sess + ".txt"), "w")
            # one REQ/RSP pair per request buffer; extra response buffers (chained, RopBackoff etc.) are appended
            rq_rops, rq_h = split_payload(reqs[0])
            out.write("%s REQ %s H %s\n" % (ts, rq_rops.hex(), rq_h))
            rs_rops = b""
            rs_h = []
            for p in rsps:
                ro, h = split_payload(p)
                rs_rops += ro
                rs_h = h
            out.write("%s RSP %s H %s\n" % (ts, rs_rops.hex(), rs_h))
            n += 1
    for f in files.values():
        f.close()
    print("%d Execute exchanges in %d session(s) -> %s" % (n, len(files), a.outdir))


if __name__ == "__main__":
    main()
