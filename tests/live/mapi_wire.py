"""Minimal MAPI/HTTP client (MS-OXCMAPIHTTP, MS-OXCROPS, MS-OXCDATA) for differential tests.

Talks to the lab Exchange (NTLM) and to exmail (Basic) with the same ROP buffers. Only the pieces the
differential scenarios need: Connect, Execute, and encoders/decoders for a few dozen ROPs. Passwords are never
printed. Python standard library plus `requests` (and `requests_ntlm` for the lab).
"""

import re
import struct
import uuid

import requests

# ---- property types and a few well-known tags --------------------------------------------------------------
PT_I2, PT_I4, PT_R4, PT_R8, PT_CURRENCY, PT_APPTIME, PT_ERROR, PT_BOOL, PT_OBJECT, PT_I8 = 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x0A, 0x0B, 0x0D, 0x14
PT_STRING8, PT_UNICODE, PT_SYSTIME, PT_CLSID, PT_BINARY, PT_UNSPEC = 0x1E, 0x1F, 0x40, 0x48, 0x102, 0x00
MV = 0x1000

EC = {
    0: "ecSuccess", 0x80004005: "ecError", 0x80040102: "ecNotSupported", 0x80040107: "ecInvalidParam",
    0x8004010F: "ecNotFound", 0x80040114: "ecNoAccess?", 0x80070005: "ecAccessDenied", 0x8007000E: "ecNotEnoughMemory",
    0x80040111: "ecLoginFailure", 0x80040600: "ecNotFound2", 0x80040301: "ecInvalidBookmark", 0x80040401: "ecNotInQueue",
    0x00000480: "ecPartialCompletion", 0x80040109: "ecInvalidObject", 0x80040604: "ecSearchFolder?", 0x80040115: "ecLogonFailed",
    0x80040604: "ecNoReceiveFolder", 0x8004011B: "ecBufferTooSmall", 0x00040820: "SyncProgress",
    0x80040FFF: "ecNotImplemented", 0x000003F2: "ecLoginPerm", 0x000003EB: "ecUnknownUser", 0x80040116: "ecNotInitialized",
    0x00000503: "ecWarnWithErrors", 0x80040401: "ecNotCollapsed", 0x80040403: "ecNotExpanded", 0x80040405: "ecNotInQueue2",
    0x8004000D: "ecNoSupport?", 0x80040380: "ecTableEmpty?", 0x80040304: "ecNotFoundSeek", 0x80040202: "ecRpcFormat",
    0x80040119: "ecUnknownFlags?", 0x80040201: "ecPropTypeMismatch?", 0x80040117: "ecTooComplex",
    0x80040401: "ecNotInQueue3", 0x80040116: "ecNotInit", 0x8004060A: "ecTooComplex_", 0x80040608: "ecStreamAccessDenied",
    0x80040700: "ecNullObject", 0x80040302: "ecEndOfSession?", 0x80040303: "ecUnknownEntryId?", 0x80040405: "ecWrongServer?",
}

EC.update({0x80040604: "ecDuplicateName", 0x80040605: "ecNotInitialized", 0x00000460: "ecSearchFolder", 0x00000461: "ecNotSearchFolder",
           0x00000490: "ecSearchFolderScopeViolation", 0x00000499: "ecSearchEvaluationInProgress", 0x0000049D: "ecNestedSearchChainTooDeep",
           0x8004010A: "ecObjectDeleted", 0x8007000E: "ecServerOOM", 0x0000045C: "ecBadFolderName", 0x80070057: "ecInvalidParam32"})


def ec_name(c):
    return EC.get(c, "0x%08X" % c)


def tag(pid, pt):
    return (pid << 16) | pt


# name -> tag (only the tags the scenarios print)
T = {}


def _t(name, pid, pt):
    T[name] = tag(pid, pt)
    return T[name]


for _n, _p, _y in [
    ("PR_DISPLAY_NAME", 0x3001, PT_UNICODE), ("PR_FOLDER_TYPE", 0x3601, PT_I4), ("PR_CONTENT_COUNT", 0x3602, PT_I4),
    ("PR_CONTENT_UNREAD", 0x3603, PT_I4), ("PR_SUBFOLDERS", 0x360A, PT_BOOL), ("PR_CONTAINER_CLASS", 0x3613, PT_UNICODE),
    ("PR_ASSOC_CONTENT_COUNT", 0x3617, PT_I4), ("PR_ACCESS", 0x0FF4, PT_I4), ("PR_ACCESS_LEVEL", 0x0FF7, PT_I4),
    ("PR_RIGHTS", 0x6639, PT_I4), ("PR_OBJECT_TYPE", 0x0FFE, PT_I4), ("PR_ENTRYID", 0x0FFF, PT_BINARY),
    ("PR_RECORD_KEY", 0x0FF9, PT_BINARY), ("PR_INSTANCE_KEY", 0x0FF6, PT_BINARY), ("PR_STORE_RECORD_KEY", 0x0FFA, PT_BINARY),
    ("PR_STORE_ENTRYID", 0x0FFB, PT_BINARY), ("PR_PARENT_ENTRYID", 0x0E09, PT_BINARY), ("PR_MESSAGE_SIZE", 0x0E08, PT_I4),
    ("PR_MESSAGE_SIZE_EXTENDED", 0x0E08, PT_I8), ("PR_CREATION_TIME", 0x3007, PT_SYSTIME), ("PR_LAST_MODIFICATION_TIME", 0x3008, PT_SYSTIME),
    ("PR_CHANGE_KEY", 0x65E2, PT_BINARY), ("PR_PCL", 0x65E3, PT_BINARY), ("PR_SOURCE_KEY", 0x65E0, PT_BINARY),
    ("PR_PARENT_SOURCE_KEY", 0x65E1, PT_BINARY), ("PR_CHANGE_NUMBER", 0x67A4, PT_I8), ("PR_FID", 0x6748, PT_I8),
    ("PR_PARENT_FID", 0x6749, PT_I8), ("PR_MID", 0x674A, PT_I8), ("PR_FOLDER_FLAGS", 0x66A8, PT_I4), ("PR_DEPTH", 0x3005, PT_I4),
    ("PR_ATTR_HIDDEN", 0x10F4, PT_BOOL), ("PR_HAS_RULES", 0x663A, PT_BOOL), ("PR_FOLDER_CHILD_COUNT", 0x6638, PT_I4),
    ("PR_IPM_SUBTREE_ENTRYID", 0x35E0, PT_BINARY), ("PR_IPM_OUTBOX_ENTRYID", 0x35E2, PT_BINARY), ("PR_IPM_WASTEBASKET_ENTRYID", 0x35E3, PT_BINARY),
    ("PR_IPM_SENTMAIL_ENTRYID", 0x35E4, PT_BINARY), ("PR_VIEWS_ENTRYID", 0x35E5, PT_BINARY), ("PR_COMMON_VIEWS_ENTRYID", 0x35E6, PT_BINARY),
    ("PR_FINDER_ENTRYID", 0x35E7, PT_BINARY), ("PR_IPM_APPOINTMENT_ENTRYID", 0x36D0, PT_BINARY), ("PR_IPM_CONTACT_ENTRYID", 0x36D1, PT_BINARY),
    ("PR_IPM_JOURNAL_ENTRYID", 0x36D2, PT_BINARY), ("PR_IPM_NOTE_ENTRYID", 0x36D3, PT_BINARY), ("PR_IPM_TASK_ENTRYID", 0x36D4, PT_BINARY),
    ("PR_REM_ONLINE_ENTRYID", 0x36D5, PT_BINARY), ("PR_REM_OFFLINE_ENTRYID", 0x36D6, PT_BINARY), ("PR_IPM_DRAFTS_ENTRYID", 0x36D7, PT_BINARY),
    ("PR_ADDITIONAL_REN_ENTRYIDS", 0x36D8, PT_BINARY | MV), ("PR_ADDITIONAL_REN_ENTRYIDS_EX", 0x36D9, PT_BINARY), ("PR_FREEBUSY_ENTRYIDS", 0x36E4, PT_BINARY | MV),
    ("PR_MESSAGE_CLASS", 0x001A, PT_UNICODE), ("PR_SUBJECT", 0x0037, PT_UNICODE), ("PR_MESSAGE_FLAGS", 0x0E07, PT_I4),
    ("PR_READ", 0x0E69, PT_BOOL), ("PR_HASATTACH", 0x0E1B, PT_BOOL), ("PR_IMPORTANCE", 0x0017, PT_I4), ("PR_SENSITIVITY", 0x0036, PT_I4),
    ("PR_BODY", 0x1000, PT_UNICODE), ("PR_MESSAGE_DELIVERY_TIME", 0x0E06, PT_SYSTIME), ("PR_NORMALIZED_SUBJECT", 0x0E1D, PT_UNICODE),
    ("PR_CREATOR_NAME", 0x3FF8, PT_UNICODE), ("PR_CREATOR_ENTRYID", 0x3FF9, PT_BINARY), ("PR_LAST_MODIFIER_NAME", 0x3FFA, PT_UNICODE),
    ("PR_ASSOCIATED", 0x67AA, PT_BOOL), ("PR_INTERNET_CPID", 0x3FDE, PT_I4), ("PR_MSG_STATUS", 0x0E17, PT_I4), ("PR_STORE_SUPPORT_MASK", 0x340D, PT_I4),
    ("PR_MAILBOX_OWNER_NAME", 0x3FF8, PT_UNICODE), ("PR_PROHIBIT_RECEIVE_QUOTA", 0x666A, PT_I4), ("PR_PROHIBIT_SEND_QUOTA", 0x666E, PT_I4),
    ("PR_STORAGE_QUOTA_LIMIT", 0x3414, PT_I4), ("PR_MAX_SUBMIT_MESSAGE_SIZE", 0x666D, PT_I4), ("PR_MESSAGE_SIZE_TOTAL", 0x0E08, PT_I8),
    ("PR_ATTACH_NUM", 0x0E21, PT_I4), ("PR_SEARCH_KEY", 0x300B, PT_BINARY), ("PR_ICON_INDEX", 0x1080, PT_I4),
]:
    _t(_n, _p, _y)

NAMES = {v: k for k, v in T.items()}
# property-id-only names for printing tags with another type
IDNAMES = {}
for _k, _v in T.items():
    IDNAMES.setdefault(_v >> 16, _k)


def tag_name(t):
    n = NAMES.get(t)
    if n:
        return n
    base = IDNAMES.get(t >> 16)
    if base:
        return "%s/0x%04X" % (base, t & 0xFFFF)
    return "0x%08X" % t


# ---- primitive readers/writers ------------------------------------------------------------------------------
class R:
    def __init__(self, b, pos=0):
        self.b, self.p = b, pos

    def left(self):
        return len(self.b) - self.p

    def take(self, n):
        if n < 0 or self.p + n > len(self.b):
            raise ValueError("short buffer: need %d have %d at %d" % (n, len(self.b) - self.p, self.p))
        v = self.b[self.p:self.p + n]
        self.p += n
        return v

    def u8(self):
        return self.take(1)[0]

    def u16(self):
        return struct.unpack("<H", self.take(2))[0]

    def u32(self):
        return struct.unpack("<I", self.take(4))[0]

    def i32(self):
        return struct.unpack("<i", self.take(4))[0]

    def u64(self):
        return struct.unpack("<Q", self.take(8))[0]

    def cstr8(self):
        e = self.b.index(b"\0", self.p)
        v = self.b[self.p:e].decode("latin-1")
        self.p = e + 1
        return v

    def cstr16(self):
        i = self.p
        while self.b[i:i + 2] != b"\0\0":
            i += 2
            if i >= len(self.b):
                raise ValueError("unterminated utf16")
        v = self.b[self.p:i].decode("utf-16-le")
        self.p = i + 2
        return v


def p8(v):
    return struct.pack("<B", v)


def p16(v):
    return struct.pack("<H", v)


def p32(v):
    return struct.pack("<I", v & 0xFFFFFFFF)


def p64(v):
    return struct.pack("<Q", v)


def utf16z(s):
    return s.encode("utf-16-le") + b"\0\0"


# ---- property values ----------------------------------------------------------------------------------------
def read_value(r, ptype, rop=True):
    """One value of a property type (MS-OXCDATA 2.11.1); multi-value counts are 32-bit, binary lengths 16-bit in ROPs."""
    mv = ptype & MV
    t = ptype & ~MV
    if mv:
        n = r.u32()
        if n > 1 << 20:
            raise ValueError("implausible MV count")
        return [read_value(r, t, rop) for _ in range(n)]
    if t == PT_I2:
        return struct.unpack("<h", r.take(2))[0]
    if t == PT_I4:
        return r.i32()
    if t == PT_ERROR:
        return ("error", r.u32())
    if t == PT_R4:
        return struct.unpack("<f", r.take(4))[0]
    if t in (PT_R8, PT_APPTIME):
        return struct.unpack("<d", r.take(8))[0]
    if t in (PT_I8, PT_CURRENCY):
        return struct.unpack("<q", r.take(8))[0]
    if t == PT_BOOL:
        # MS-OXCFXICS 2.2.4.1.1: a boolean in a FastTransfer stream is 16 bits (1 byte in a ROP).
        return bool(r.u8() if rop else r.u16())
    if t == PT_SYSTIME:
        return ("time", r.u64())
    if t == PT_CLSID:
        return ("guid", r.take(16).hex())
    if t == PT_UNICODE:
        return r.cstr16()
    if t == PT_STRING8:
        return r.cstr8()
    if t == PT_BINARY:
        n = r.u16() if rop else r.u32()
        return bytes(r.take(n))
    if t == PT_OBJECT:
        return None
    raise ValueError("unsupported property type 0x%04X" % ptype)


def write_value(ptype, v):
    mv = ptype & MV
    t = ptype & ~MV
    if mv:
        return p32(len(v)) + b"".join(write_value(t, x) for x in v)
    if t == PT_I2:
        return struct.pack("<h", v)
    if t == PT_I4:
        return struct.pack("<i", v)
    if t == PT_I8:
        return struct.pack("<q", v)
    if t == PT_BOOL:
        return p8(1 if v else 0)
    if t == PT_SYSTIME:
        return p64(v)
    if t == PT_UNICODE:
        return utf16z(v)
    if t == PT_STRING8:
        return v.encode("latin-1") + b"\0"
    if t == PT_BINARY:
        return p16(len(v)) + v
    raise ValueError("cannot write type 0x%04X" % ptype)


def read_row(r, tags):
    """A PropertyRow for the given column tags (standard or flagged)."""
    flag = r.u8()
    out = []
    for t in tags:
        pt = t & 0xFFFF
        if flag == 0:
            if pt == PT_UNSPEC:
                real = r.u16()
                out.append((t, read_value(r, real)))
            else:
                out.append((t, read_value(r, pt)))
        else:
            # FlaggedPropertyValueWithType (MS-OXCDATA 2.11.6): for PtypUnspecified the type comes before the flag.
            real = r.u16() if pt == PT_UNSPEC else pt
            f = r.u8()
            if f == 0:
                out.append((t, read_value(r, real)))
            elif f == 1:
                out.append((t, ("unavailable",)))
            elif f == 0x0A:
                out.append((t, ("error", r.u32()) if pt != PT_UNSPEC else ("error", r.u32(), "type=0x%04X" % real)))
            else:
                raise ValueError("bad flagged value marker %d" % f)
    return out


def tagged(t, v):
    return p32(t) + write_value(t & 0xFFFF, v)


# ---- restrictions -------------------------------------------------------------------------------------------
FL_FULLSTRING, FL_SUBSTRING, FL_PREFIX = 0, 1, 2
FL_IGNORECASE, FL_IGNORENONSPACE, FL_LOOSE = 0x10000, 0x20000, 0x40000
RELOP = {"lt": 0, "le": 1, "gt": 2, "ge": 3, "eq": 4, "ne": 5, "re": 6}


def r_and(*rs):
    return p8(0) + p16(len(rs)) + b"".join(rs)


def r_or(*rs):
    return p8(1) + p16(len(rs)) + b"".join(rs)


def r_not(r):
    return p8(2) + r


def r_content(level, t, v):
    return p8(3) + p32(level) + p32(t) + tagged(t, v)


def r_prop(op, t, v):
    return p8(4) + p8(RELOP[op]) + p32(t) + tagged(t, v)


def r_cmp(op, t1, t2):
    return p8(5) + p8(RELOP[op]) + p32(t1) + p32(t2)


def r_bitmask(eq, t, mask):
    return p8(6) + p8(0 if eq == "zero" else 1) + p32(t) + p32(mask)


def r_size(op, t, n):
    return p8(7) + p8(RELOP[op]) + p32(t) + p32(n)


def r_exist(t):
    return p8(8) + p32(t)


# ---- the connection -----------------------------------------------------------------------------------------
class MapiError(Exception):
    pass


class Client:
    """One MAPI/HTTP session (Connect, Execute, Disconnect)."""

    def __init__(self, base, user, password, mode, essdn, mailbox_id="", verify=False):
        self.base = base.rstrip("/")
        self.mailbox_id = mailbox_id
        self.essdn = essdn
        self.s = requests.Session()
        self.s.verify = verify
        if mode == "ntlm":
            from requests_ntlm import HttpNtlmAuth
            self.s.auth = HttpNtlmAuth(user, password)
        else:
            self.s.auth = (user, password)
        self.client_guid = "{%s}" % str(uuid.uuid4()).upper()
        self.seq = 0
        self.handles = [0xFFFFFFFF] * 16

    def _post(self, rtype, body, path="/mapi/emsmdb/"):
        if self.mailbox_id:
            path += "?MailboxId=" + self.mailbox_id
        self.seq += 1
        h = {
            "Content-Type": "application/mapi-http", "X-RequestType": rtype,
            "X-RequestId": "{%s}:%d" % (str(uuid.uuid4()).upper(), self.seq), "X-ClientInfo": "%s:%d" % (self.client_guid, self.seq),
            "X-ClientApplication": "Outlook/16.0.17928.20000",
        }
        r = self.s.post(self.base + path, data=body, headers=h, timeout=120)
        if r.status_code != 200:
            raise MapiError("HTTP %d for %s: %s %s" % (r.status_code, rtype, dict(r.headers), r.text[:300]))
        data = r.content
        code = r.headers.get("X-ResponseCode")
        if data.startswith(b"PROCESSING") or data.startswith(b"PENDING") or data.startswith(b"DONE"):
            i = data.index(b"\r\n\r\n")
            head = data[:i].decode("latin-1")
            m = re.search(r"X-ResponseCode:\s*(\d+)", head)
            code = m.group(1) if m else code
            data = data[i + 4:]
        if code not in (None, "0"):
            raise MapiError("%s: X-ResponseCode %s" % (rtype, code))
        return data

    def connect(self):
        body = self.essdn.encode() + b"\0" + p32(0) + p32(1252) + p32(0x409) + p32(0x409) + p32(0)
        rsp = R(self._post("Connect", body))
        status, err = rsp.u32(), rsp.u32()
        if status or err:
            raise MapiError("Connect failed: status %d error %s" % (status, ec_name(err)))

    def disconnect(self):
        try:
            self._post("Disconnect", p32(0))
        except Exception:
            pass

    def execute(self, rops, max_out=0x40000):
        """Sends ROP bytes with the current handle table; returns the response ROP bytes (handle table is updated)."""
        payload = p16(len(rops) + 2) + rops + b"".join(p32(h) for h in self.handles)
        buf = p16(0) + p16(0x4) + p16(len(payload)) + p16(len(payload)) + payload
        body = p32(3) + p32(len(buf)) + buf + p32(max_out) + p32(0)
        rsp = R(self._post("Execute", body))
        status, err, _flags, n = rsp.u32(), rsp.u32(), rsp.u32(), rsp.u32()
        if status or err:
            raise MapiError("Execute failed: status %d error %s" % (status, ec_name(err)))
        raw = rsp.take(n)
        out = b""
        rr = R(raw)
        while rr.left():
            ver, flags, size, actual = rr.u16(), rr.u16(), rr.u16(), rr.u16()
            chunk = rr.take(size)
            if flags & 0x2:
                chunk = bytes(c ^ 0xA5 for c in chunk)
            if flags & 0x1:
                raise MapiError("compressed response")
            out += chunk
            if flags & 0x4:
                break
        rs = struct.unpack("<H", out[:2])[0]
        rops_out = out[2:rs]
        tail = out[rs:]
        for i in range(0, len(tail) - len(tail) % 4, 4):
            if i // 4 < len(self.handles):
                self.handles[i // 4] = struct.unpack("<I", tail[i:i + 4])[0]
        return rops_out


# ---- ROP encoders -------------------------------------------------------------------------------------------
def rop_logon(out_idx, essdn):
    e = essdn.encode() + b"\0"
    return p8(0xFE) + p8(0) + p8(out_idx) + p8(1) + p32(0x01000000) + p32(0) + p16(len(e)) + e


def rop_open_folder(in_idx, out_idx, fid, mode=0, lid=0):
    return p8(0x02) + p8(lid) + p8(in_idx) + p8(out_idx) + p64(fid) + p8(mode)


def rop_release(idx, lid=0):
    return p8(0x01) + p8(lid) + p8(idx)


def rop_get_props(idx, tags, lid=0, size_limit=0, unicode=1):
    return p8(0x07) + p8(lid) + p8(idx) + p16(size_limit) + p16(unicode) + p16(len(tags)) + b"".join(p32(t) for t in tags)


def rop_get_props_all(idx, lid=0, size_limit=0, unicode=1):
    return p8(0x08) + p8(lid) + p8(idx) + p16(size_limit) + p16(unicode)


def rop_get_contents(in_idx, out_idx, flags=0, lid=0):
    return p8(0x05) + p8(lid) + p8(in_idx) + p8(out_idx) + p8(flags)


def rop_get_hierarchy(in_idx, out_idx, flags=0, lid=0):
    return p8(0x04) + p8(lid) + p8(in_idx) + p8(out_idx) + p8(flags)


def rop_set_columns(idx, tags, flags=0, lid=0):
    return p8(0x12) + p8(lid) + p8(idx) + p8(flags) + p16(len(tags)) + b"".join(p32(t) for t in tags)


def rop_sort(idx, sorts, category_count=0, expanded=0, lid=0):
    """sorts: list of (tag, order) order 0 asc 1 desc 4 max-category?"""
    return p8(0x13) + p8(lid) + p8(idx) + p8(0) + p16(len(sorts)) + p16(category_count) + p16(expanded) + b"".join(p32(t) + p8(o) for t, o in sorts)


def rop_restrict(idx, restriction, lid=0):
    return p8(0x14) + p8(lid) + p8(idx) + p8(0) + p16(len(restriction)) + restriction


def rop_query_rows(idx, count=100, forward=1, flags=0, lid=0):
    return p8(0x15) + p8(lid) + p8(idx) + p8(flags) + p8(forward) + p16(count)


def rop_query_position(idx, lid=0):
    return p8(0x17) + p8(lid) + p8(idx)


def rop_seek_row(idx, origin, offset, want_moved=1, lid=0):
    return p8(0x18) + p8(lid) + p8(idx) + p8(origin) + struct.pack("<i", offset) + p8(want_moved)


def rop_create_bookmark(idx, lid=0):
    return p8(0x1B) + p8(lid) + p8(idx)


def rop_seek_bookmark(idx, bm, offset, want_moved=1, lid=0):
    return p8(0x19) + p8(lid) + p8(idx) + p16(len(bm)) + bm + struct.pack("<i", offset) + p8(want_moved)


def rop_find_row(idx, restriction, origin=0, bm=b"", flags=0, lid=0):
    return p8(0x4F) + p8(lid) + p8(idx) + p8(flags) + p16(len(restriction)) + restriction + p8(origin) + p16(len(bm)) + bm


def rop_create_folder(in_idx, out_idx, name, comment="", open_existing=0, lid=0):
    return p8(0x1C) + p8(lid) + p8(in_idx) + p8(out_idx) + p8(1) + p8(1) + p8(open_existing) + p8(0) + utf16z(name) + utf16z(comment)


def rop_delete_folder(idx, fid, flags=0x5, lid=0):
    return p8(0x1D) + p8(lid) + p8(idx) + p8(flags) + p64(fid)


def rop_set_search_criteria(idx, restriction, fids, flags, lid=0):
    """restriction: serialized restriction bytes (b"" = none); fids: folder ids of the scope."""
    return p8(0x30) + p8(lid) + p8(idx) + p16(len(restriction)) + restriction + p16(len(fids)) + b"".join(p64(f) for f in fids) + p32(flags)


def rop_get_search_criteria(idx, restriction=1, folders=1, unicode=1, lid=0):
    return p8(0x31) + p8(lid) + p8(idx) + p8(unicode) + p8(restriction) + p8(folders)


def rop_create_search_folder(in_idx, out_idx, name, comment="", open_existing=0, lid=0):
    return p8(0x1C) + p8(lid) + p8(in_idx) + p8(out_idx) + p8(2) + p8(1) + p8(open_existing) + p8(0) + utf16z(name) + utf16z(comment)


def rop_create_message(in_idx, out_idx, fid, assoc=0, lid=0):
    return p8(0x06) + p8(lid) + p8(in_idx) + p8(out_idx) + p16(1252) + p64(fid) + p8(assoc)


def rop_set_props(idx, values, lid=0):
    data = b"".join(tagged(t, v) for t, v in values)
    return p8(0x0A) + p8(lid) + p8(idx) + p16(len(data) + 2) + p16(len(values)) + data


def rop_save(resp_idx, in_idx, flags=0x0C, lid=0):
    return p8(0x0C) + p8(lid) + p8(resp_idx) + p8(in_idx) + p8(flags)


def rop_open_message(in_idx, out_idx, fid, mid, mode=0, lid=0):
    return p8(0x03) + p8(lid) + p8(in_idx) + p8(out_idx) + p16(1252) + p64(fid) + p8(mode) + p64(mid)


def rop_set_read_flags(idx, mids, flags=0, lid=0):
    return p8(0x66) + p8(lid) + p8(idx) + p8(0) + p8(flags) + p16(len(mids)) + b"".join(p64(m) for m in mids)


def rop_delete_messages(idx, mids, lid=0):
    return p8(0x1E) + p8(lid) + p8(idx) + p8(0) + p8(0) + p16(len(mids)) + b"".join(p64(m) for m in mids)


def rop_get_names_from_ids(idx, ids, lid=0):
    return p8(0x55) + p8(lid) + p8(idx) + p16(len(ids)) + b"".join(p16(i) for i in ids)


def rop_get_ids_from_names(idx, names, create=0, lid=0):
    """names: list of (guid_bytes, ('lid', n) | ('name', s))"""
    data = b""
    for g, (kind, v) in names:
        if kind == "lid":
            data += p8(0) + g + p32(v)
        else:
            nb = v.encode("utf-16-le") + b"\0\0"
            data += p8(1) + g + p8(len(nb)) + nb
    return p8(0x56) + p8(lid) + p8(idx) + p8(create) + p16(len(names)) + data


def rop_open_stream(idx, out_idx, ptag, mode, lid=0):
    return p8(0x2B) + p8(lid) + p8(idx) + p8(out_idx) + p32(ptag) + p8(mode)


def rop_write_stream(idx, data, lid=0):
    return p8(0x2D) + p8(lid) + p8(idx) + p16(len(data)) + data


def rop_commit_stream(idx, lid=0):
    return p8(0x5D) + p8(lid) + p8(idx)


def rop_read_stream(idx, n, lid=0):
    return p8(0x2C) + p8(lid) + p8(idx) + p16(n)


def rop_get_stream_size(idx, lid=0):
    return p8(0x5E) + p8(lid) + p8(idx)


def rop_expand_row(idx, category_id, max_rows=0, lid=0):
    return p8(0x59) + p8(lid) + p8(idx) + p16(max_rows) + p64(category_id)


def rop_collapse_row(idx, category_id, lid=0):
    return p8(0x5A) + p8(lid) + p8(idx) + p64(category_id)


def rop_get_collapse_state(idx, row_id, instance=0, lid=0):
    return p8(0x6B) + p8(lid) + p8(idx) + p64(row_id) + p32(instance)


def rop_set_collapse_state(idx, state, lid=0):
    return p8(0x6C) + p8(lid) + p8(idx) + p16(len(state)) + state


def rop_create_attach(in_idx, out_idx, lid=0):
    return p8(0x23) + p8(lid) + p8(in_idx) + p8(out_idx)


def rop_save_attach(resp_idx, in_idx, flags=0x0A, lid=0):
    return p8(0x25) + p8(lid) + p8(resp_idx) + p8(in_idx) + p8(flags)


def rop_open_attach(in_idx, out_idx, num, flags=0, lid=0):
    return p8(0x22) + p8(lid) + p8(in_idx) + p8(out_idx) + p8(flags) + p32(num)


def rop_get_receive_folder(idx, cls, lid=0):
    return p8(0x27) + p8(lid) + p8(idx) + cls.encode() + b"\0"


def rop_sync_configure(in_idx, out_idx, sync_type, send_opts, flags, restriction, extra, tags, lid=0):
    return (p8(0x70) + p8(lid) + p8(in_idx) + p8(out_idx) + p8(sync_type) + p8(send_opts) + p16(flags) + p16(len(restriction)) + restriction
            + p32(extra) + p16(len(tags)) + b"".join(p32(t) for t in tags))


def rop_sync_upload_begin(idx, state_prop, size, lid=0):
    return p8(0x75) + p8(lid) + p8(idx) + p32(state_prop) + p32(size)


def rop_sync_upload_continue(idx, data, lid=0):
    return p8(0x76) + p8(lid) + p8(idx) + p32(len(data)) + data


def rop_sync_upload_end(idx, lid=0):
    return p8(0x77) + p8(lid) + p8(idx)


def rop_ft_get_buffer(idx, size=0x2000, lid=0):
    return p8(0x4E) + p8(lid) + p8(idx) + p16(size)


# ---- response decoding --------------------------------------------------------------------------------------
class Rsp:
    """Cursor over the response ROPs of an Execute call."""

    def __init__(self, data):
        self.r = R(data)

    def head(self, rop_id):
        rid = self.r.u8()
        if rid != rop_id:
            raise ValueError("expected response ROP 0x%02X, got 0x%02X at %d" % (rop_id, rid, self.r.p - 1))
        idx = self.r.u8()
        code = self.r.u32()
        return idx, code

    def simple(self, rop_id):
        return self.head(rop_id)[1]

    def logon(self):
        idx, code = self.head(0xFE)
        if code:
            return code, None
        r = self.r
        flags = r.u8()
        fids = [r.u64() for _ in range(13)]
        resp = r.u8() if flags & 1 else 0
        mbx_guid = r.take(16)
        replid = r.u16()
        repl_guid = r.take(16)
        r.take(8)
        r.take(8)
        r.u32()
        return 0, {"logon_flags": flags, "fids": fids, "resp_flags": resp, "mbx_guid": mbx_guid.hex(), "replid": replid, "repl_guid": repl_guid.hex()}

    def open_folder(self):
        idx, code = self.head(0x02)
        if code:
            return code, None
        has_rules = self.r.u8()
        ghost = self.r.u8()
        if ghost:
            n = self.r.u16()
            self.r.u16()
            for _ in range(n):
                self.r.cstr8()
        return 0, {"has_rules": has_rules, "ghosted": ghost}

    def create_folder(self):
        idx, code = self.head(0x1C)
        if code:
            return code, None
        fid = self.r.u64()
        existing = self.r.u8()
        if existing:
            self.r.u8()
            g = self.r.u8()
            if g:
                n = self.r.u16()
                self.r.u16()
                for _ in range(n):
                    self.r.cstr8()
        return 0, {"fid": fid, "existing": existing}

    def get_props(self, tags):
        idx, code = self.head(0x07)
        if code:
            return code, None
        return 0, read_row(self.r, tags)

    def expand_row(self, cols):
        idx, code = self.head(0x59)
        if code:
            return code, None
        total = self.r.u32()
        n = self.r.u16()
        return 0, {"count": total, "rows": [read_row(self.r, cols) for _ in range(n)]}

    def collapse_row(self):
        idx, code = self.head(0x5A)
        if code:
            return code, None
        return 0, self.r.u32()

    def blob16(self, rop_id):
        idx, code = self.head(rop_id)
        if code:
            return code, None
        n = self.r.u16()
        return 0, bytes(self.r.take(n))

    def get_props_all(self):
        idx, code = self.head(0x08)
        if code:
            return code, None
        n = self.r.u16()
        out = []
        for _ in range(n):
            t = self.r.u32()
            out.append((t, read_value(self.r, t & 0xFFFF)))
        return 0, out

    def table_count(self, rop_id):
        idx, code = self.head(rop_id)
        if code:
            return code, None
        return 0, self.r.u32()

    def query_rows(self, tags):
        idx, code = self.head(0x15)
        if code:
            return code, None
        origin = self.r.u8()
        n = self.r.u16()
        rows = [read_row(self.r, tags) for _ in range(n)]
        return 0, {"origin": origin, "rows": rows}

    def create_message(self):
        idx, code = self.head(0x06)
        if code:
            return code, None
        has = self.r.u8()
        mid = self.r.u64() if has else None
        return 0, mid

    def set_props(self):
        idx, code = self.head(0x0A)
        if code:
            return code, None
        n = self.r.u16()
        probs = [(self.r.u16(), self.r.u16() if False else None) for _ in range(0)]
        out = []
        for _ in range(n):
            i = self.r.u16()
            t = self.r.u16()
            e = self.r.u32()
            out.append((i, t, e))
        return 0, out

    def save(self):
        idx, code = self.head(0x0C)
        if code:
            return code, None
        self.r.u8()
        return 0, self.r.u64()

    def seek_row(self):
        idx, code = self.head(0x18)
        if code:
            return code, None
        has_sought = self.r.u8()
        offset = self.r.i32()
        return 0, {"sought_less": has_sought, "moved": offset}

    def query_position(self):
        idx, code = self.head(0x17)
        if code:
            return code, None
        return 0, (self.r.u32(), self.r.u32())

    def create_bookmark(self):
        idx, code = self.head(0x1B)
        if code:
            return code, None
        n = self.r.u16()
        return 0, bytes(self.r.take(n))

    def seek_bookmark(self):
        idx, code = self.head(0x19)
        if code:
            return code, None
        a = self.r.u8()
        b = self.r.i32()
        return 0, (a, b)

    def find_row(self, tags):
        idx, code = self.head(0x4F)
        if code:
            return code, None
        has_moved = self.r.u8()
        has_row = self.r.u8()
        if has_row:
            return 0, read_row(self.r, tags)
        return 0, None

    def get_search_criteria(self):
        idx, code = self.head(0x31)
        if code:
            return code, None
        n = self.r.u16()
        restr = bytes(self.r.take(n))
        self.r.u8()
        k = self.r.u16()
        fids = [self.r.u64() for _ in range(k)]
        state = self.r.u32()
        return 0, {"restriction": restr, "fids": fids, "state": state}

    def delete_folder(self):
        idx, code = self.head(0x1D)
        if code:
            return code, None
        return 0, self.r.u8()

    def open_message(self):
        idx, code = self.head(0x03)
        if code:
            return code, None
        return 0, None  # the recipient table that follows is not needed by the scenarios

    def skip_status(self, rop_id):
        return self.head(rop_id)[1]

    def ft_buffer(self):
        idx, code = self.head(0x4E)
        if code:
            return code, None
        status = self.r.u16()
        inprog = self.r.u16()
        total = self.r.u16()
        self.r.u8()
        n = self.r.u16()
        return 0, {"status": status, "in_progress": inprog, "total": total, "data": bytes(self.r.take(n))}

    def stream_size(self):
        idx, code = self.head(0x5E)
        if code:
            return code, None
        return 0, self.r.u32()

    def open_stream(self):
        idx, code = self.head(0x2B)
        if code:
            return code, None
        return 0, self.r.u32()

    def read_stream(self):
        idx, code = self.head(0x2C)
        if code:
            return code, None
        n = self.r.u16()
        return 0, bytes(self.r.take(n))

    def ids_from_names(self):
        idx, code = self.head(0x56)
        if code:
            return code, None
        n = self.r.u16()
        return 0, [self.r.u16() for _ in range(n)]
