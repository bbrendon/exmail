#!/usr/bin/env python3
"""Replays the Execute requests of a raw MAPI dump against the lab Exchange and/or exmail and prints a decoded
side-by-side of the responses (and of the FastTransfer streams, marker by marker, property by property).

Dump format (scratch/mapi-dump/*.txt, written by the server's dump option): one line per buffer,
    HH:MM:SS.mmm REQ <hex of the ROP bytes> H [handle table]
    HH:MM:SS.mmm RSP <hex of the ROP bytes> H [handle table]
Only Execute traffic is in the dump. The Logon ROP is rewritten with the target's own legacy DN and every folder
id the original Logon response named is mapped onto the target's folder id of the same position, so the same
sequence runs against any mailbox.

Usage:
  tests/e2e/.venv/bin/python tests/live/mapi_replay.py DUMP [--lab] [--local BIN] [--lab-user N] [--raw]
                                                            [--max-out N] [--decode-only] [--out DIR]
  DUMP may be a file or a directory (the newest file in it is used).
  --decode-only  only decode the recorded requests/responses (no network)
  --raw          do not normalise GUIDs/ids/times/change keys (default: normalised so that the two sides diff)
  --out DIR      write transcripts to DIR/replay-<target>.txt and the diff to DIR/replay-diff.txt

The lab password is read from analysis/raw/lab-credentials.txt by mapi_diff.lab_target and is never printed.
"""

import argparse
import difflib
import os
import re
import struct
import sys
import warnings

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mapi_wire import *  # noqa: E402,F401,F403
from mapi_wire import R, p8, p16, p32, tag_name, ec_name, read_value, read_row  # noqa: E402

warnings.filterwarnings("ignore")

# ---- the dump -------------------------------------------------------------------------------------------------


def parse_dump(path):
    if os.path.isdir(path):
        files = sorted((os.path.join(path, f) for f in os.listdir(path) if f.endswith(".txt")), key=os.path.getmtime)
        path = files[-1]
    out = []
    for line in open(path):
        m = re.match(r"(\S+)\s+(REQ|RSP)\s+([0-9a-fA-F]*)\s+H\s+\[(.*)\]", line.strip())
        if m:
            hs = [int(x) for x in m.group(4).replace(",", " ").split()]
            out.append((m.group(1), m.group(2), bytes.fromhex(m.group(3)), hs))
    return path, out


# ---- request ROPs ---------------------------------------------------------------------------------------------
NAMEDKIND = {0: "id", 1: "name"}


RELOP = {0: "<", 1: "<=", 2: ">", 3: ">=", 4: "==", 5: "!=", 6: "RE", 0x64: "MEMBER_OF_DL"}
FUZZY = {0: "FULLSTRING", 1: "SUBSTRING", 2: "PREFIX"}


def rv(r, vt):
    if (vt & 0xFFFF) == 0x00FB:  # PtypServerId: 16-bit size + bytes
        n = r.u16()
        return ("serverid", bytes(r.take(n)).hex())
    return read_value(r, vt & 0xFFFF)


def decode_restriction(r):
    """Decodes one restriction (MS-OXCDATA 2.12) from the reader into an expression string."""
    t = r.u8()
    if t in (0, 1):
        n = r.u16()
        return "%s(%s)" % ("AND" if t == 0 else "OR", ", ".join(decode_restriction(r) for _ in range(n)))
    if t == 2:
        return "NOT(%s)" % decode_restriction(r)
    if t == 3:
        fz = r.u32(); pt = r.u32(); vt = r.u32()
        return "CONTENT[%s%s](%s ~ %s=%s)" % (FUZZY.get(fz & 3, fz & 3), "|flags0x%X" % (fz >> 16) if fz >> 16 else "", tag_name(pt), tag_name(vt), value_str(vt, rv(r, vt)))
    if t == 4:
        op = r.u8(); pt = r.u32(); vt = r.u32()
        return "PROP(%s %s %s)" % (tag_name(pt), RELOP.get(op, op), value_str(vt, rv(r, vt)))
    if t == 5:
        op = r.u8(); a = r.u32(); b = r.u32()
        return "CMPPROPS(%s %s %s)" % (tag_name(a), RELOP.get(op, op), tag_name(b))
    if t == 6:
        op = r.u8(); pt = r.u32(); m = r.u32()
        return "BITMASK(%s %s 0x%X)" % (tag_name(pt), "!=0" if op else "==0", m)
    if t == 7:
        op = r.u8(); pt = r.u32(); n = r.u32()
        return "SIZE(%s %s %d)" % (tag_name(pt), RELOP.get(op, op), n)
    if t == 8:
        return "EXIST(%s)" % tag_name(r.u32())
    if t == 9:
        pt = r.u32()
        return "SUB(%s: %s)" % (tag_name(pt), decode_restriction(r))
    if t in (0xA, 0xC):
        n = r.u8(); props = []
        for _ in range(n):
            pt = r.u32(); props.append("%s=%s" % (tag_name(pt), value_str(pt, rv(r, pt))))
        sub = decode_restriction(r) if r.u8() else "-"
        return "%s{%s}(%s)" % ("COMMENT" if t == 0xA else "ANNOTATION", "; ".join(props), sub)
    if t == 0xB:
        n = r.u32()
        return "COUNT(%d, %s)" % (n, decode_restriction(r))
    raise ValueError("restriction type 0x%02X" % t)


def decode_sized_restriction(r):
    n = r.u16()
    if n == 0:
        return "(none)"
    sub = R(bytes(r.take(n)))
    try:
        return decode_restriction(sub)
    except (ValueError, struct.error, IndexError) as e:
        return "undecodable(%s)" % e


def parse_requests(b):
    """Splits a request buffer into ROPs: [{op, name, raw, tags, fields}]; unknown ROPs swallow the rest."""
    r = R(b)
    rops = []
    while r.left():
        start = r.p
        op = r.u8()
        d = {"op": op, "tags": None, "name": "Rop0x%02X" % op}
        if op == 0xFE:
            d["name"] = "Logon"
            r.u8(); r.u8()
            d["logon_flags"] = r.u8(); d["open_flags"] = r.u32(); r.u32()
            n = r.u16(); d["essdn"] = bytes(r.take(n)); d["info"] = "flags=0x%02X open=0x%08X" % (d["logon_flags"], d["open_flags"])
        elif op == 0x07:
            d["name"] = "GetPropertiesSpecific"
            r.u8(); idx = r.u8(); lim = r.u16(); uni = r.u16(); n = r.u16()
            d["tags"] = [r.u32() for _ in range(n)]
            d["unicode"] = uni
            d["info"] = "h=%d limit=%d unicode=%d tags=[%s]" % (idx, lim, uni, ", ".join(tag_name(t) for t in d["tags"]))
        elif op == 0x56:
            d["name"] = "GetPropertyIdsFromNames"
            r.u8(); idx = r.u8(); fl = r.u8(); n = r.u16(); names = []
            for _ in range(n):
                k = r.u8(); g = r.take(16).hex()
                names.append("%s:%s" % (g[:8], r.u32() if k == 0 else r.cstr16()) if k in (0, 1) else "kind%d" % k)
            d["n"] = n
            d["info"] = "flags=%d names=%s" % (fl, names)
        elif op == 0x02:
            d["name"] = "OpenFolder"
            r.u8(); r.u8(); r.u8(); d["fid"] = bytes(r.take(8)); mode = r.u8()
            d["info"] = "fid=%s mode=%d" % (d["fid"].hex(), mode)
        elif op == 0x0A:
            d["name"] = "SetProperties"
            r.u8(); r.u8(); sz = r.u16(); body = r.take(sz)
            br = R(bytes(body)); n = br.u16(); items = []
            try:
                for _ in range(n):
                    t = br.u32(); items.append("%s=%s" % (tag_name(t), value_str(t, read_value(br, t & 0xFFFF))))
            except ValueError:
                items.append("...undecoded")
            d["info"] = "; ".join(items)
        elif op == 0x01:
            d["name"] = "Release"; r.u8(); r.u8(); d["info"] = ""
        elif op == 0x70:
            d["name"] = "SynchronizationConfigure"
            r.u8(); r.u8(); r.u8(); st = r.u8(); so = r.u8(); fl = r.u16(); rs = r.u16(); r.take(rs); ex = r.u32(); n = r.u16()
            d["tags"] = [r.u32() for _ in range(n)]
            d["info"] = "type=%d send=0x%02X flags=0x%04X restr=%d extra=0x%X excl=[%s]" % (st, so, fl, rs, ex, ", ".join(tag_name(t) for t in d["tags"]))
        elif op in (0x75, 0x76, 0x77):
            d["name"] = {0x75: "UploadStateStreamBegin", 0x76: "UploadStateStreamContinue", 0x77: "UploadStateStreamEnd"}[op]
            r.u8(); r.u8()
            if op == 0x75:
                d["info"] = "%s size=%d" % (tag_name(r.u32()), r.u32())
            elif op == 0x76:
                n = r.u32(); r.take(n); d["info"] = "len=%d" % n
            else:
                d["info"] = ""
        elif op == 0x4F:
            d["name"] = "FindRow"
            lg = r.u8(); idx = r.u8(); fl = r.u8()
            rs = decode_sized_restriction(r)
            origin = r.u8(); bm = r.u16(); r.take(bm)
            d["info"] = "logon=%d h=%d flags=0x%02X origin=%d bookmark=%d restriction=%s" % (lg, idx, fl, origin, bm, rs)
        elif op == 0x30:
            d["name"] = "SetSearchCriteria"
            lg = r.u8(); idx = r.u8()
            rs = decode_sized_restriction(r)
            n = r.u16(); fids = [bytes(r.take(8)).hex() for _ in range(n)]
            fl = r.u32()
            d["info"] = "logon=%d h=%d folders=%s flags=0x%X restriction=%s" % (lg, idx, fids, fl, rs)
        elif op == 0x4E:
            d["name"] = "FastTransferSourceGetBuffer"
            r.u8(); r.u8(); sz = r.u16(); mx = r.u16() if sz == 0xBABE else None
            d["info"] = "BufferSize=0x%04X" % sz + ("" if mx is None else " MaximumBufferSize=0x%04X" % mx)
        else:
            r.take(r.left()); d["info"] = "(undecoded, rest of buffer)"
        d["raw"] = bytes(b[start:r.p])
        rops.append(d)
    return rops


def value_str(t, v):
    if isinstance(v, tuple):
        if v[0] == "time":
            return "time(0x%X)" % v[1]
        if v[0] == "error":
            return "ERR " + ec_name(v[1])
        return "%s:%s" % v
    if isinstance(v, (bytes, bytearray)):
        return "bin[%d]%s" % (len(v), v.hex())
    if isinstance(v, list):
        return "[" + ", ".join(value_str(t, x) for x in v) + "]"
    return repr(v)


# ---- FastTransfer stream decoder ----------------------------------------------------------------------------
MARKERS = {
    0x40090003: "StartTopFld", 0x400A0003: "StartSubFld", 0x400B0003: "EndFolder", 0x400C0003: "StartMessage",
    0x400D0003: "EndMessage", 0x40100003: "StartFAIMsg", 0x40010003: "StartEmbed", 0x40020003: "EndEmbed",
    0x40030003: "StartRecip", 0x40040003: "EndToRecip", 0x40000003: "NewAttach", 0x400E0003: "EndAttach",
    0x40120003: "IncrSyncChg", 0x407D0003: "IncrSyncChgPartial", 0x40130003: "IncrSyncDel", 0x40140003: "IncrSyncEnd",
    0x402F0003: "IncrSyncRead", 0x403A0003: "IncrSyncStateBegin", 0x403B0003: "IncrSyncStateEnd",
    0x4074000B: "IncrSyncProgressMode", 0x4075000B: "IncrSyncProgressPerMsg", 0x40150003: "IncrSyncMessage",
    0x407B0102: "IncrSyncGroupInfo", 0x40180003: "FXErrorInfo",
}
EXTRA_TAGS = {0x4017: "MetaTagIdsetGiven", 0x4021: "MetaTagCnsetSeen", 0x67960102 >> 16: "MetaTagCnsetSeen", 0x6793: "MetaTagCnsetSeenFAI",
              0x67D2: "MetaTagCnsetRead", 0x4016: "MetaTagFXDelProp", 0x4011: "MetaTagNewFXFolder", 0x65E0: "PidTagSourceKey",
              0x65E1: "PidTagParentSourceKey", 0x65E2: "PidTagChangeKey", 0x65E3: "PidTagPredecessorChangeList",
              0x3008: "PidTagLastModificationTime", 0x3001: "PidTagDisplayName", 0x3613: "PidTagContainerClass",
              0x3601: "PidTagFolderType", 0x3004: "PidTagComment", 0x6749: "PidTagParentFolderId", 0x6748: "PidTagFolderId",
              0x3007: "PidTagCreationTime", 0x6741: "PidTagChangeNumber?", 0x67A4: "PidTagChangeNumber", 0x36E2: "PidTagOrdinalMost",
              0x3FE0: "PidTagUnused3FE0?", 0x3FE1: "PidTagUnused3FE1?", 0x0E27: "PidTag0E27", 0x10F4: "PidTagAttributeHidden",
              0x6670: "PidTag6670", 0x6671: "PidTag6671", 0x1080: "PidTagIconIndex", 0x36D0: "PidTagIpmAppointmentEntryId",
              0x36D1: "PidTagIpmContactEntryId", 0x36D2: "PidTagIpmJournalEntryId", 0x36D3: "PidTagIpmNoteEntryId",
              0x36D4: "PidTagIpmTaskEntryId", 0x36D7: "PidTagIpmDraftsEntryId", 0x36D8: "PidTagAdditionalRenEntryIds",
              0x36D9: "PidTagAdditionalRenEntryIdsEx", 0x36E4: "PidTagFreeBusyEntryIds"}


def tname(t):
    n = tag_name(t)
    if n.startswith("0x") or "/" in n:
        i = (t >> 16) & 0xFFFF
        if i in EXTRA_TAGS:
            return "%s/0x%04X" % (EXTRA_TAGS[i], t & 0xFFFF)
    return n


def fx_value(r, pt):
    """A value in a FastTransfer stream (MS-OXCFXICS 2.2.4.1.1): 32-bit lengths, 16-bit booleans."""
    mv = pt & MV
    t = pt & ~MV & ~0x8000
    if pt & 0x8000:
        t = PT_STRING8
    if mv:
        n = r.u32()
        return [fx_value(r, t) for _ in range(n)]
    if t == PT_UNICODE:
        n = r.u32(); return bytes(r.take(n)).decode("utf-16-le", "replace").rstrip("\0")
    if t == PT_STRING8:
        n = r.u32(); return bytes(r.take(n)).decode("latin-1").rstrip("\0")
    if t == PT_BINARY:
        n = r.u32(); return bytes(r.take(n))
    if t == PT_OBJECT:
        n = r.u32(); return ("object", bytes(r.take(n)))
    return read_value(r, t, rop=False)


def decode_fx(data, partial_ok=True):
    """-> list of (kind, text, raw_value): kind is 'marker' or 'prop'; stops (with an 'ERR' line) on a bad element."""
    r = R(data)
    out = []
    while r.left():
        pos = r.p
        try:
            raw = r.u32()
            if raw in MARKERS:
                out.append(("marker", MARKERS[raw], None, pos))
                continue
            t = raw
            nm = ""
            if (t >> 16) >= 0x8000:
                g = r.take(16).hex(); k = r.u8()
                nm = " {%s:%s}" % (g, r.u32() if k == 0 else r.cstr16())
            if t in (0x40170003, 0x40210003):
                v = fx_value(r, PT_BINARY)  # MetaTagIdsetGiven/CnsetSeenFAI are int32-typed but carry a length-prefixed binary
            else:
                v = fx_value(r, t & 0xFFFF)
            out.append(("prop", tname(t) + nm, (t, v), pos))
        except ValueError as e:
            out.append(("err", "ERR undecodable element at stream offset %d: %s tail=%s" % (pos, e, data[pos:pos + 24].hex()), None, pos))
            break
    return out


class Norm:
    def __init__(self, mbx_guid="", repl_guid="", raw=False):
        self.map = {}
        self.raw = raw
        if mbx_guid:
            self.map[mbx_guid] = "<MBX>"
        if repl_guid:
            self.map[repl_guid] = "<REPL>"

    def hexs(self, b):
        h = b.hex()
        if self.raw:
            return h
        for g, n in self.map.items():
            h = h.replace(g, n)
        return h

    def xid(self, b):
        if self.raw:
            return b.hex()
        if len(b) in (22, 24):
            g = b[:16].hex()
            return "xid<%s>:counter[%d]" % (self.map.get(g, "<G>"), len(b) - 16)
        return self.hexs(b)

    def value(self, t, v):
        pid = (t >> 16) & 0xFFFF
        if isinstance(v, tuple):
            if v[0] == "time":
                return "time(0x%X)" % v[1] if self.raw else ("<time>" if v[1] else "time0")
            if v[0] == "error":
                return "ERR " + ec_name(v[1])
            return "%s" % (v,)
        if isinstance(v, (bytes, bytearray)):
            v = bytes(v)
            if pid in (0x65E0, 0x65E1, 0x65E2, 0x65E3 ):
                if pid == 0x65E3 and not self.raw:
                    return "pcl[len=%d]%s" % (len(v), self.hexs(v) if len(v) < 40 else "")
                return "empty" if not v else self.xid(v)
            if pid in (0x0FFF, 0x0E09, 0x35E0, 0x35E2, 0x35E3, 0x35E4, 0x35E5, 0x35E6, 0x35E7, 0x36D0, 0x36D1, 0x36D2, 0x36D3, 0x36D4, 0x36D7, 0x0FFB) and not self.raw:
                return "entryid[len=%d %s]" % (len(v), self.hexs(v[:4]) + ".." + v[20:22].hex() if len(v) >= 22 else self.hexs(v))
            if pid in (0x0FF9, 0x0FF6, 0x0FFA, 0x300B, 0x3FE0, 0x3FE1, 0x0E27) and not self.raw:
                return "opaque[len=%d]" % len(v)
            if pid in (0x4017, 0x4021, 0x6796, 0x6793, 0x67D2):
                return "idset[len=%d]%s" % (len(v), self.hexs(v) if len(v) <= 80 else self.hexs(v[:80]) + "...")
            h = self.hexs(v)
            return "bin[%d]%s" % (len(v), h if len(h) <= 120 else h[:120] + "...")
        if isinstance(v, list):
            return "[" + ", ".join(self.value(t, x) for x in v) + "]"
        if isinstance(v, int) and not self.raw and pid in (0x6748, 0x6749, 0x67A4, 0x6741, 0x6750):
            return "<id>"
        return repr(v)


def fx_lines(data, norm):
    lines = []
    depth = 0
    for kind, name, val, pos in decode_fx(data):
        if kind == "marker":
            lines.append("  " * depth + "[%s]" % name)
        elif kind == "prop":
            t, v = val
            lines.append("  " * (depth + 1) + "%08X %s = %s" % (t, name, norm.value(t, v)))
        else:
            lines.append(name)
    return lines


# ---- response decoding ----------------------------------------------------------------------------------------
def parse_responses(rsp_bytes, reqs, norm_holder, raw):
    """Pairs the request ROPs with their responses -> list of line lists (one per request ROP, Release has none).

    norm_holder is a dict: logon() fills 'norm' and 'fids'. A response that cannot be decoded ends the walk and the
    remaining bytes are shown as hex."""
    r = R(rsp_bytes)
    out = []
    stream = bytearray()
    for q in reqs:
        lines = []
        out.append(lines)
        if q["op"] == 0x01:
            lines.append("(no response)")
            continue
        if r.left() == 0:
            lines.append("<<< NO RESPONSE (response buffer ended)")
            continue
        try:
            op = r.u8()
            if op != q["op"]:
                lines.append("<<< expected response 0x%02X, got 0x%02X; rest=%s" % (q["op"], op, rsp_bytes[r.p - 1:r.p + 40].hex()))
                r.take(r.left())
                continue
            hidx = r.u8()
            if op == 0xFE:
                code = r.u32()  # Logon: ReturnValue after the output handle index... (layout: hidx, code)
            else:
                code = r.u32()
            if code:
                lines.append("%s -> %s" % (q["name"], ec_name(code)))
                if op == 0xFE and r.left():
                    r.take(r.left())
                continue
            if op in (0x1C, 0x73):  # CreateFolder, ImportHierarchyChange: the new folder's id follows (replay maps it)
                q["new_id"] = bytes(rsp_bytes[r.p:r.p + 8])
            if op == 0xFE:
                fl = r.u8(); fids = [r.u64() for _ in range(13)]
                resp = r.u8() if fl & 1 else 0
                mg = bytes(r.take(16)).hex(); rid = r.u16(); rg = bytes(r.take(16)).hex(); r.take(8); r.take(8); st = r.u32()
                norm_holder["norm"] = Norm(mg, rg, raw)
                norm_holder["fids"] = fids
                names = "Root DeferredAction SpoolerQ IPM Inbox Outbox Sent Deleted Common Schedule Finder Views Shortcuts".split()
                lines.append("Logon -> ok flags=0x%02X resp=0x%02X replid=%d storestate=0x%X" % (fl, resp, rid, st))
                for n, f in zip(names, fids):
                    lines.append("  fid %-14s %s" % (n, "<fid>" if not raw else "0x%016X" % f))
            elif op == 0x07:
                row = read_row(r, q["tags"])  # the row follows the requested types, whatever WantUnicode says (lab behaviour)
                lines.append("GetProps -> ok")
                nm = norm_holder.get("norm") or Norm(raw=raw)
                for t, v in row:
                    lines.append("  %s = %s" % (tname(t), nm.value(t, v)))
            elif op == 0x56:
                n = r.u16(); ids = [r.u16() for _ in range(n)]
                lines.append("GetPropertyIdsFromNames -> ok ids=[%s]" % ", ".join("0x%04X" % i if i else "0" for i in ids) if raw else
                             "GetPropertyIdsFromNames -> ok count=%d (named ids %s)" % (n, "all >=0x8000" if all(i >= 0x8000 for i in ids) else ids))
            elif op == 0x02:
                hr = r.u8(); g = r.u8()
                if g:
                    n = r.u16(); r.u16()
                    for _ in range(n):
                        r.cstr8()
                lines.append("OpenFolder -> ok has_rules=%d ghosted=%d" % (hr, g))
            elif op == 0x0A:
                n = r.u16(); probs = [(r.u16(), r.u32(), r.u32()) for _ in range(n)]
                lines.append("SetProperties -> ok problems=%s" % [(i, tname(t), ec_name(e)) for i, t, e in probs])
            elif op in (0x70, 0x75, 0x76, 0x77):
                lines.append("%s -> ok" % q["name"])
            elif op == 0x4E:
                status = r.u16(); inprog = r.u16(); total = r.u16(); resv = r.u8(); n = r.u16(); data = bytes(r.take(n))
                names = {0: "Error", 1: "Partial", 2: "NoRoom", 3: "Done"}
                lines.append("FastTransferSourceGetBuffer -> ok TransferStatus=%d(%s) InProgressCount=%d TotalStepCount=%d Reserved=%d TransferBufferSize=%d"
                             % (status, names.get(status, "?"), inprog, total, resv, n))
                stream += data
                nm = norm_holder.get("norm") or Norm(raw=raw)
                lines.extend(fx_lines(data, nm))
            else:
                lines.append("%s -> ok rest=%s" % (q["name"], rsp_bytes[r.p:r.p + 60].hex()))
                r.take(r.left())
        except ValueError as e:
            lines.append("<<< undecodable response: %s; rest=%s" % (e, rsp_bytes[max(0, r.p - 4):r.p + 40].hex()))
            r.p = len(rsp_bytes)
    if r.left():
        out.append(["<<< %d trailing response bytes: %s" % (r.left(), rsp_bytes[r.p:r.p + 60].hex())])
    return out


def decode_session(items, raw):
    """Decodes the recorded dump itself -> transcript lines."""
    lines = []
    holder = {}
    pend = None
    for t, kind, b, hs in items:
        if kind == "REQ":
            pend = parse_requests(b)
        else:
            if pend is None:
                continue
            resp = parse_responses(b, pend, holder, raw)
            for i, q in enumerate(pend):
                lines.append("%s %s %s" % (t, q["name"], q["info"] if not q.get("essdn") or raw else "flags=..."))
                lines.extend("    " + l for l in resp[i])
            for extra in resp[len(pend):]:
                lines.extend("    " + l for l in extra)
            pend = None
    return lines


# ---- replay ---------------------------------------------------------------------------------------------------
def folder_keys(rsp_bytes, reqs):
    """display name -> folder id bytes (replid 1 + the 6-byte global counter of the source key) of every folder a
    hierarchy FastTransfer stream in this response names; a name seen twice is dropped (ambiguous)."""
    res, dup = {}, set()
    try:
        lines = parse_responses(rsp_bytes, [dict(q) for q in reqs], {}, True)
    except Exception:
        return res
    name = key = None
    for ls in lines:
        for l in ls + ["[end]"]:
            l = l.strip()
            m = re.match(r"3001001F \S+ = '(.*)'$", l)
            if m:
                name = m.group(1)
            m = re.match(r"65E00102 \S+ = ([0-9a-f]{44})$", l)
            if m:
                key = bytes.fromhex(m.group(1))
            if l.startswith("[") and name and key:
                if name in res and res[name] != b"\x01\x00" + key[-6:]:
                    dup.add(name)
                res[name] = b"\x01\x00" + key[-6:]
                name = key = None
            elif l.startswith("["):
                name = key = None
    for n in dup:
        res.pop(n, None)
    return res


EID = re.compile(r"00000000[0-9a-f]{32}0[0-9a-f]00[0-9a-f]{32}([0-9a-f]{12})0000")


def entryid_ids(lab_rsp, loc_rsp, reqs):
    """Folder ids that the lab and this server named in the same property of the same ROP answer (folder
    EntryIDs: PR_IPM_*_ENTRYID, additional renamed folders...) -> {lab fid bytes: local fid bytes}."""
    out = {}
    try:
        a = parse_responses(lab_rsp, [dict(q) for q in reqs], {}, True)
        b = parse_responses(loc_rsp, [dict(q) for q in reqs], {}, True)
    except Exception:
        return out
    for la, lb in zip(a, b):
        mb = {}
        for l in lb:
            k, _, v = l.strip().partition(" = ")
            mb.setdefault(k, v)
        for l in la:
            k, _, v = l.strip().partition(" = ")
            if k in mb:
                x, y = EID.findall(v), EID.findall(mb[k])
                if x and len(x) == len(y):
                    for gx, gy in zip(x, y):
                        if gx != gy:
                            out[b"\x01\x00" + bytes.fromhex(gx)] = b"\x01\x00" + bytes.fromhex(gy)
    return out


def replay(target, items, raw, max_out):
    c = target.client()
    holder = {}
    lines = []
    src_fids = None
    dst_fids = None
    pend = None
    first = True
    # the original logon response names the source folder ids
    rsp_holder = {}
    for t, kind, b, hs in items:
        if kind == "REQ":
            pend = parse_requests(b)
            continue
        if pend is not None and any(q["op"] == 0xFE for q in pend):
            parse_responses(b, pend, rsp_holder, True)
            src_fids = rsp_holder.get("fids")
        pend = None
    idmap = {}
    hmap = {0xFFFFFFFF: 0xFFFFFFFF}  # the dump's server handle values -> this server's
    for ix, (t, kind, b, hs) in enumerate(items):
        if kind == "RSP":
            continue
        reqs = parse_requests(b)
        buf = b""
        for q in reqs:
            raw_q = q["raw"]
            if q["op"] == 0xFE:
                e = target.essdn.encode() + b"\0"
                raw_q = p8(0xFE) + raw_q[1:3] + raw_q[3:4] + raw_q[4:8] + p32(0) + p16(len(e)) + e
            else:
                if src_fids and dst_fids:
                    for s, d in zip(src_fids, dst_fids):
                        raw_q = raw_q.replace(struct.pack("<Q", s), struct.pack("<Q", d))
                # ids of folders the recorded session created map to the ids this server gave them
                for s, d in idmap.items():
                    raw_q = raw_q.replace(s, d)
            buf += raw_q
        c.handles = [hmap.get(h, 0xFFFFFFFF) for h in hs] or [0xFFFFFFFF]
        try:
            out = c.execute(buf, max_out)
        except MapiError as e:
            lines.append("%s EXECUTE FAILED: %s" % (t, e))
            break
        rsp_hs = items[ix + 1][3] if ix + 1 < len(items) and items[ix + 1][1] == "RSP" else None
        for dh, oh in zip(rsp_hs or [], c.handles):
            hmap[dh] = oh
        resp = parse_responses(out, reqs, holder, raw)
        if rsp_hs is not None and any(q["op"] in (0x1C, 0x73) for q in reqs):
            lab_reqs = parse_requests(b)
            parse_responses(items[ix + 1][2], lab_reqs, {}, raw)
            for lq, q in zip(lab_reqs, reqs):
                if lq.get("new_id") and q.get("new_id") and lq["new_id"] != q["new_id"]:
                    idmap[lq["new_id"]] = q["new_id"]
        if rsp_hs is not None:
            idmap.update(entryid_ids(items[ix + 1][2], out, reqs))
        if rsp_hs is not None and any(q["op"] == 0x4E for q in reqs):
            lab_names = folder_keys(items[ix + 1][2], reqs)
            for n, lf in folder_keys(out, reqs).items():
                if n in lab_names and lab_names[n] != lf:
                    idmap[lab_names[n]] = lf
        if "fids" in holder and dst_fids is None:
            dst_fids = holder["fids"]
        for i, q in enumerate(reqs):
            lines.append("%s %s %s" % (t, q["name"], q["info"] if not q.get("essdn") or raw else "flags=..."))
            lines.extend("    " + l for l in resp[i])
        for extra in resp[len(reqs):]:
            lines.extend("    " + l for l in extra)
    c.disconnect()
    return lines


def side_by_side(a, b, na, nb, width=78):
    sm = difflib.SequenceMatcher(None, a, b, autojunk=False)
    rows = []
    for tag, i1, i2, j1, j2 in sm.get_opcodes():
        for k in range(max(i2 - i1, j2 - j1)):
            l = a[i1 + k] if i1 + k < i2 else ""
            r = b[j1 + k] if j1 + k < j2 else ""
            rows.append(("  " if tag == "equal" else "! ", l, r))
    out = ["%-2s%-*s | %s" % ("", width, na, nb)]
    for m, l, r in rows:
        out.append("%s%-*s | %s" % (m, width, l[:width], r))
    return out, any(m != "  " for m, _, _ in rows)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dump")
    ap.add_argument("--lab", action="store_true")
    ap.add_argument("--local", metavar="BIN")
    ap.add_argument("--lab-user", type=int, default=0)
    ap.add_argument("--raw", action="store_true")
    ap.add_argument("--max-out", type=lambda s: int(s, 0), default=0x40000)
    ap.add_argument("--port", type=int, default=19443)
    ap.add_argument("--decode-only", action="store_true")
    ap.add_argument("--out")
    a = ap.parse_args()
    path, items = parse_dump(a.dump)
    print("dump:", path, "(%d buffers)" % len(items))
    res = {"dump": decode_session(items, a.raw)}
    if a.decode_only or not (a.lab or a.local):
        print("\n".join(res["dump"]))
        return
    import mapi_diff
    if a.lab:
        res["lab"] = replay(mapi_diff.lab_target(a.lab_user), items, a.raw, a.max_out)
    if a.local:
        with mapi_diff.LocalServer(a.local, a.port) as t:
            res["local"] = replay(t, items, a.raw, a.max_out)
    if a.out:
        os.makedirs(a.out, exist_ok=True)
        for k, v in res.items():
            open(os.path.join(a.out, "replay-%s.txt" % k), "w").write("\n".join(v) + "\n")
    names = [k for k in ("dump", "lab", "local") if k in res]
    if len(names) == 1:
        print("\n".join(res[names[0]]))
        return
    # strip the timestamps (first token of the request lines) for the comparison
    def strip(ls):
        return [re.sub(r"^\d\d:\d\d:\d\d\.\d+ ", "", l) for l in ls]
    base = "lab" if "lab" in res else "dump"
    other = "local" if "local" in res else None
    for x, y in [(base, other)] if other else []:
        sbs, differ = side_by_side(strip(res[x]), strip(res[y]), x, y)
        print("\n".join(sbs))
        if a.out:
            open(os.path.join(a.out, "replay-diff.txt"), "w").write("\n".join(sbs) + "\n")
        sys.exit(1 if differ else 0)
    print("\n".join(res[names[-1]]))


if __name__ == "__main__":
    main()
