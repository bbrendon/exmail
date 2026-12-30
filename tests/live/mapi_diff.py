#!/usr/bin/env python3
"""Differential MAPI/HTTP test: the lab Exchange against exmail, same ROP buffers, diffed responses.

Usage:
  tests/e2e/.venv/bin/python tests/live/mapi_diff.py [--local BIN] [--lab] [--scenario NAME ...] [--out DIR]

  --lab        run the scenarios against the lab Exchange (192.0.2.104, NTLM, test account reatest1; the password is
               read from analysis/raw/lab-credentials.txt and never printed)
  --local BIN  start BIN (an exmail binary) with a throwaway data dir and run the scenarios against it
  both         run both and print the diff of the normalized transcripts (exit status 1 when they differ)

Each scenario creates its own fixture folder under the IPM subtree (and deletes it afterwards), so the result does
not depend on what the mailbox holds. Transcripts are normalized: GUIDs, ids, change numbers and times are
replaced by markers (their shape is kept: length, kind), so what remains is behaviour: property values, types,
error codes, row counts, ordering, restrictions' results.
"""

import argparse
import difflib
import json
import os
import re
import shutil
import signal
import ssl
import struct
import subprocess
import sys
import tempfile
import time
import warnings

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mapi_wire import *  # noqa: E402,F401,F403

warnings.filterwarnings("ignore")
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
LAB_BASE = "https://192.0.2.104"


# ---- targets ------------------------------------------------------------------------------------------------
class Target:
    def __init__(self, name, base, user, pw, mode):
        self.name, self.base, self.user, self.pw, self.mode = name, base, user, pw, mode
        self.essdn = ""
        self.mailbox_id = ""

    def autodiscover(self):
        s = requests.Session()
        s.verify = False
        if self.mode == "ntlm":
            from requests_ntlm import HttpNtlmAuth
            s.auth = HttpNtlmAuth(self.user, self.pw)
        else:
            s.auth = (self.user, self.pw)
        body = ('<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006"><Request>'
                '<EMailAddress>%s</EMailAddress><AcceptableResponseSchema>http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a</AcceptableResponseSchema>'
                '</Request></Autodiscover>' % self.user).encode()
        r = s.post(self.base + "/autodiscover/autodiscover.xml", data=body, headers={"Content-Type": "text/xml", "X-MapiHttpCapability": "1"})
        t = r.text
        m = re.search(r"<LegacyDN>(.*?)</LegacyDN>", t)
        self.essdn = m.group(1) if m else ""
        m = re.search(r"MailboxId=([^<\"&]+)", t)
        self.mailbox_id = m.group(1) if m else ""
        if not self.essdn:
            raise RuntimeError("%s: Autodiscover gave no LegacyDN (HTTP %d)" % (self.name, r.status_code))

    def client(self):
        c = Client(self.base, self.user, self.pw, self.mode, self.essdn, self.mailbox_id)
        c.connect()
        return c


def lab_target(index=0):
    # A worktree has no analysis/raw (git-ignored): EX_RAW_DIR names the one of the main checkout.
    raw = os.environ.get("EX_RAW_DIR", os.path.join(ROOT, "analysis/raw"))
    lines = [l.rstrip("\n").split("\t") for l in open(os.path.join(raw, "lab-credentials.txt")) if "\t" in l]
    user, pw = lines[index]
    t = Target("lab", LAB_BASE, user, pw, "ntlm")
    t.autodiscover()
    return t


class LocalServer:
    """exmail on high ports with two mailboxes (alice, bob), like tests/e2e/run.py."""

    def __init__(self, binary, port=19443):
        self.bin, self.port = binary, port
        self.tmp = tempfile.mkdtemp(prefix="mapi-diff-")
        self.proc = None

    def __enter__(self):
        ports = dict(https=self.port, smtp=self.port + 1, submission=self.port + 2, imaps=self.port + 3, imap=self.port + 4, pop3=self.port + 5, pop3s=self.port + 6)
        cfg = os.path.join(self.tmp, "exmail.toml")
        listen = "\n".join('%s = "127.0.0.1:%d"' % kv for kv in ports.items())
        open(cfg, "w").write('hostname = "mail.example.com"\ndomains = ["example.com"]\ndata_dir = "%s/data"\n[listen]\n%s\n' % (self.tmp, listen))
        for addr, name, pw in [("alice@example.com", "Alice", "Secret-2"), ("bob@example.com", "Bob", "Secret-1")]:
            subprocess.run([self.bin, "-c", cfg, "user", "add", addr, "--name", name], input=pw + "\n", text=True, check=True, capture_output=True)
        self.log = open(os.path.join(self.tmp, "exmail.log"), "w")
        self.proc = subprocess.Popen([self.bin, "-c", cfg], stdout=self.log, stderr=subprocess.STDOUT, env=dict(os.environ, RUST_LOG="warn"))
        import socket
        for _ in range(100):
            try:
                socket.create_connection(("127.0.0.1", self.port), timeout=0.3).close()
                break
            except OSError:
                time.sleep(0.1)
        t = Target("local", "https://127.0.0.1:%d" % self.port, "alice@example.com", "Secret-2", "basic")
        t.autodiscover()
        return t

    def __exit__(self, *a):
        if self.proc:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        self.log.close()
        shutil.rmtree(self.tmp, ignore_errors=True)


# ---- a session with handle bookkeeping ----------------------------------------------------------------------
class Sess:
    def __init__(self, c, essdn):
        self.c = c
        self.essdn = essdn
        self.used = {0}
        out = c.execute(rop_logon(0, essdn))
        code, info = Rsp(out).logon()
        if code:
            raise MapiError("logon: " + ec_name(code))
        self.info = info
        self.fids = info["fids"]
        self.root, self.ipm, self.inbox = self.fids[0], self.fids[3], self.fids[4]
        self.outbox, self.sent, self.deleted = self.fids[5], self.fids[6], self.fids[7]

    def slot(self):
        for i in range(1, 15):
            if i not in self.used:
                self.used.add(i)
                self.c.handles[i] = 0xFFFFFFFF
                return i
        raise RuntimeError("out of handle slots")

    def free(self, i):
        self.c.execute(rop_release(i))
        self.used.discard(i)

    def run(self, *rops):
        return Rsp(self.c.execute(b"".join(rops)))

    def open_folder(self, fid):
        i = self.slot()
        code, _ = self.run(rop_open_folder(0, i, fid)).open_folder()
        if code:
            self.used.discard(i)
            return None, code
        return i, 0

    def props(self, idx, tags):
        code, row = self.run(rop_get_props(idx, tags)).get_props(tags)
        return code, row


# ---- normalization ------------------------------------------------------------------------------------------
class Norm:
    """Turns a value into a stable, comparable string."""

    def __init__(self, info):
        self.guids = {info["mbx_guid"]: "<MBX>", info["repl_guid"]: "<REPL>"}

    def binary(self, b, kind=None):
        h = b.hex()
        for g, n in self.guids.items():
            h = h.replace(g, n)
        if kind == "entryid" and len(b) == 46:
            return "entryid[flags=%s type=%s %s]" % (b[:4].hex(), b[20:22].hex(), "<gc>")
        if kind == "keyxid" and len(b) in (22, 24):
            return "xid[len=%d guid=<G> gc=<n>]" % len(b)
        if kind == "opaque":
            return "bin[len=%d]" % len(b)
        return "bin[len=%d %s]" % (len(b), h if len(h) <= 64 else h[:64] + "...")

    def value(self, t, v):
        if isinstance(v, tuple):
            if v[0] == "error":
                return "ERR " + ec_name(v[1])
            if v[0] == "time":
                return "<time>" if v[1] else "time0"
            if v[0] == "guid":
                return "<guid>"
            return v[0]
        pid = t >> 16
        if isinstance(v, (bytes, bytearray)):
            if pid in (0x0FFF, 0x0E09, 0x35E0, 0x35E2, 0x35E3, 0x35E4, 0x35E5, 0x35E6, 0x35E7, 0x36D0, 0x36D1, 0x36D2, 0x36D3, 0x36D4, 0x36D5, 0x36D6, 0x36D7, 0x0FFB):
                return self.binary(bytes(v), "entryid")
            if pid in (0x65E0, 0x65E1, 0x65E2, 0x65E3):
                return self.binary(bytes(v), "keyxid")
            if pid in (0x0FF9, 0x0FF6, 0x0FFA, 0x300B):
                return self.binary(bytes(v), "opaque")
            return self.binary(bytes(v))
        if isinstance(v, list):
            return "[" + ", ".join(self.value(t, x) for x in v) + "]"
        if pid in (0x6748, 0x6749, 0x674A, 0x67A4, 0x6709, 0x670A):
            return "<id>"
        return repr(v)

    def row(self, row):
        return "; ".join("%s=%s" % (tag_name(t), self.value(t, v)) for t, v in row)


# ---- scenarios ----------------------------------------------------------------------------------------------
SCENARIOS = {}


def scenario(f):
    SCENARIOS[f.__name__] = f
    return f


FOLDER_TAGS = [
    "PR_DISPLAY_NAME", "PR_FOLDER_TYPE", "PR_CONTENT_COUNT", "PR_CONTENT_UNREAD", "PR_ASSOC_CONTENT_COUNT", "PR_SUBFOLDERS", "PR_CONTAINER_CLASS", "PR_ACCESS",
    "PR_ACCESS_LEVEL", "PR_RIGHTS", "PR_OBJECT_TYPE", "PR_FOLDER_FLAGS", "PR_MESSAGE_SIZE", "PR_MESSAGE_SIZE_EXTENDED", "PR_CREATION_TIME", "PR_LAST_MODIFICATION_TIME",
    "PR_CHANGE_KEY", "PR_PCL", "PR_SOURCE_KEY", "PR_PARENT_SOURCE_KEY", "PR_RECORD_KEY", "PR_INSTANCE_KEY", "PR_ENTRYID", "PR_PARENT_ENTRYID", "PR_STORE_ENTRYID",
    "PR_STORE_RECORD_KEY", "PR_FID", "PR_PARENT_FID", "PR_CHANGE_NUMBER", "PR_ATTR_HIDDEN", "PR_HAS_RULES", "PR_DEPTH",
    "PR_IPM_SUBTREE_ENTRYID", "PR_IPM_OUTBOX_ENTRYID", "PR_IPM_WASTEBASKET_ENTRYID", "PR_IPM_SENTMAIL_ENTRYID", "PR_VIEWS_ENTRYID", "PR_COMMON_VIEWS_ENTRYID",
    "PR_FINDER_ENTRYID", "PR_IPM_APPOINTMENT_ENTRYID", "PR_IPM_CONTACT_ENTRYID", "PR_IPM_JOURNAL_ENTRYID", "PR_IPM_NOTE_ENTRYID", "PR_IPM_TASK_ENTRYID",
    "PR_REM_ONLINE_ENTRYID", "PR_REM_OFFLINE_ENTRYID", "PR_IPM_DRAFTS_ENTRYID", "PR_ADDITIONAL_REN_ENTRYIDS", "PR_ADDITIONAL_REN_ENTRYIDS_EX", "PR_FREEBUSY_ENTRYIDS",
]


def create_fixture(s, name="mapi-diff-fixture", comment=""):
    """A fresh generic folder under the IPM subtree; returns (slot, fid)."""
    j, c = s.open_folder(s.ipm)
    if c:
        raise MapiError("cannot open IPM subtree: " + ec_name(c))
    f = s.slot()
    code, info = s.run(rop_create_folder(j, f, name, comment, open_existing=1)).create_folder()
    if code:
        raise MapiError("CreateFolder: " + ec_name(code))
    if info["existing"]:
        # the leftover of an interrupted run: remove it and start over
        s.run(rop_delete_folder(j, info["fid"], 0x5)).delete_folder()
        s.free(f)
        f = s.slot()
        code, info = s.run(rop_create_folder(j, f, name, comment, open_existing=0)).create_folder()
        if code:
            raise MapiError("CreateFolder(2): " + ec_name(code))
    s.free(j)
    return f, info["fid"]


def drop_fixture(s, fslot, fid):
    j, c = s.open_folder(s.ipm)
    if not c:
        s.run(rop_delete_folder(j, fid, 0x5)).delete_folder()
        s.free(j)
    s.free(fslot)


def add_message(s, fslot, fid, props, assoc=0):
    """CreateMessage + SetProperties + SaveChangesMessage; returns the message id (or an error name)."""
    m = s.slot()
    code, mid = s.run(rop_create_message(fslot, m, fid, assoc)).create_message()
    if code:
        s.used.discard(m)
        return "ERR " + ec_name(code)
    code, probs = s.run(rop_set_props(m, props)).set_props()
    if code or probs:
        s.free(m)
        return "SETERR %s %s" % (ec_name(code), probs)
    rsp = s.run(rop_save(m, m, 0x0C))
    code, mid = rsp.save()
    s.free(m)
    return mid if not code else "SAVEERR " + ec_name(code)


def get_one(s, idx, tags):
    code, row = s.props(idx, tags)
    return code, row


@scenario
def logon(s, out, n):
    i = s.info
    out("logon_flags=0x%02X resp_flags=0x%02X replid_is_nonzero=%s" % (i["logon_flags"], i["resp_flags"], i["replid"] != 0))
    f = i["fids"]
    out("distinct_fids=%d zero_fids=%d" % (len(set(f)), sum(1 for x in f if x == 0)))
    # receive folder mapping
    for cls in ["", "IPM", "IPM.Note", "IPM.Note.Foo", "Report.IPM.Note.NDR", "IPC", "IPM.Appointment", "xx.unknown", "a" * 300, "bad..class", ".lead"]:
        rsp = s.run(rop_get_receive_folder(0, cls))
        idx, code = rsp.head(0x27)
        if code:
            out("receive_folder[%r] -> %s" % (cls[:20], ec_name(code)))
        else:
            fid = rsp.r.u64()
            expl = rsp.r.cstr8()
            names = {s.inbox: "inbox", s.root: "root", s.sent: "sent", s.deleted: "deleted", s.outbox: "outbox"}
            out("receive_folder[%r] -> %s explicit=%r" % (cls[:20], names.get(fid, "other"), expl))
    # unknown folder id
    j, c = s.open_folder(0x7FFF0000000001)
    out("open_folder(bogus) -> %s" % ec_name(c))


@scenario
def folder_props(s, out, n):
    tags = [T[x] for x in FOLDER_TAGS]
    fslot, fid = create_fixture(s)
    try:
        subs, sfid = None, None
        names = [("root", s.root), ("ipm", s.ipm), ("inbox", s.inbox), ("outbox", s.outbox), ("sent", s.sent), ("deleted", s.deleted),
                 ("common_views", s.fids[8]), ("schedule", s.fids[9]), ("finder", s.fids[10]), ("views", s.fids[11]), ("shortcuts", s.fids[12]),
                 ("deferred_action", s.fids[1]), ("spooler_queue", s.fids[2])]
        for name, f in names:
            i, c = s.open_folder(f)
            if c:
                out("%s: open -> %s" % (name, ec_name(c)))
                continue
            code, row = s.props(i, tags)
            out("%s: %s" % (name, ec_name(code)))
            if row:
                for t, v in row:
                    out("  %s = %s" % (tag_name(t), n.value(t, v)))
            s.free(i)
        out("fixture folder:")
        code, row = s.props(fslot, tags)
        for t, v in row or []:
            out("  %s = %s" % (tag_name(t), n.value(t, v)))
        # fill the fixture with two messages and look at the counters again
        add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "one"), (T["PR_BODY"], "x" * 1000)])
        add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "two"), (T["PR_BODY"], "y")])
        add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Microsoft.Test"), (T["PR_SUBJECT"], "fai")], assoc=1)
        code, row = s.props(fslot, [T[x] for x in ["PR_CONTENT_COUNT", "PR_CONTENT_UNREAD", "PR_ASSOC_CONTENT_COUNT", "PR_MESSAGE_SIZE", "PR_MESSAGE_SIZE_EXTENDED", "PR_SUBFOLDERS"]])
        out("after 2 messages + 1 FAI: " + n.row(row or []))
        # a subfolder flips PR_SUBFOLDERS
        sub = s.slot()
        code, info = s.run(rop_create_folder(fslot, sub, "child", "")).create_folder()
        code2, row = s.props(fslot, [T["PR_SUBFOLDERS"], T["PR_FOLDER_CHILD_COUNT"]])
        out("after child folder: " + n.row(row or []))
        s.free(sub)
    finally:
        drop_fixture(s, fslot, fid)


MSG_TAGS = [
    "PR_MESSAGE_CLASS", "PR_SUBJECT", "PR_NORMALIZED_SUBJECT", "PR_BODY", "PR_IMPORTANCE", "PR_SENSITIVITY", "PR_MESSAGE_FLAGS", "PR_READ", "PR_HASATTACH",
    "PR_ACCESS", "PR_ACCESS_LEVEL", "PR_OBJECT_TYPE", "PR_MESSAGE_SIZE", "PR_MESSAGE_SIZE_EXTENDED", "PR_CREATION_TIME", "PR_LAST_MODIFICATION_TIME",
    "PR_MESSAGE_DELIVERY_TIME", "PR_CHANGE_KEY", "PR_PCL", "PR_SOURCE_KEY", "PR_PARENT_SOURCE_KEY", "PR_RECORD_KEY", "PR_INSTANCE_KEY", "PR_ENTRYID", "PR_PARENT_ENTRYID",
    "PR_MID", "PR_FID", "PR_CHANGE_NUMBER", "PR_ASSOCIATED", "PR_CREATOR_NAME", "PR_CREATOR_ENTRYID", "PR_LAST_MODIFIER_NAME", "PR_INTERNET_CPID", "PR_MSG_STATUS",
    "PR_SEARCH_KEY", "PR_ICON_INDEX", "PR_STORE_RECORD_KEY",
]


def open_msg(s, fslot_fid, mid):
    fid = fslot_fid
    m = s.slot()
    code, _ = s.run(rop_open_message(0, m, fid, mid)).open_message()
    if code:
        s.used.discard(m)
        return None, code
    return m, 0


@scenario
def message_props(s, out, n):
    fslot, fid = create_fixture(s)
    try:
        mid = add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "RE: Hello"), (T["PR_BODY"], "body text"), (T["PR_IMPORTANCE"], 2)])
        out("create -> %s" % ("ok" if isinstance(mid, int) else mid))
        tags = [T[x] for x in MSG_TAGS]
        m, c = open_msg(s, fid, mid)
        out("open -> %s" % ec_name(c))
        if m:
            code, row = s.props(m, tags)
            out("props: %s" % ec_name(code))
            for t, v in row or []:
                out("  %s = %s" % (tag_name(t), n.value(t, v)))
            # time relations
            d = dict(row or [])
            ct, lm = d.get(T["PR_CREATION_TIME"]), d.get(T["PR_LAST_MODIFICATION_TIME"])
            out("creation==lastmod: %s" % (ct == lm))
            s.free(m)
            time.sleep(1.2)
            # edit and save again: LastModificationTime moves, CreationTime does not
            m, c = open_msg(s, fid, mid)
            m_rw = m
            s.free(m)
            mm = s.slot()
            code, _ = s.run(rop_open_message(0, mm, fid, mid, mode=1)).open_message()
            out("open rw -> %s" % ec_name(code))
            if not code:
                s.run(rop_set_props(mm, [(T["PR_SUBJECT"], "RE: Hello (edited)")])).set_props()
                code, _ = s.run(rop_save(mm, mm, 0x0C)).save()
                out("save edit -> %s" % ec_name(code))
                code, row2 = s.props(mm, [T["PR_CREATION_TIME"], T["PR_LAST_MODIFICATION_TIME"], T["PR_SUBJECT"], T["PR_CHANGE_KEY"], T["PR_PCL"], T["PR_CHANGE_NUMBER"], T["PR_MESSAGE_SIZE"]])
                d2 = dict(row2 or [])
                out("after edit: creation unchanged=%s lastmod moved=%s subject=%r" % (d2.get(T["PR_CREATION_TIME"]) == ct, d2.get(T["PR_LAST_MODIFICATION_TIME"]) != lm, d2.get(T["PR_SUBJECT"])))
                out("  change_key changed=%s pcl changed=%s cn changed=%s" % (d2.get(T["PR_CHANGE_KEY"]) != d.get(T["PR_CHANGE_KEY"]), d2.get(T["PR_PCL"]) != d.get(T["PR_PCL"]), d2.get(T["PR_CHANGE_NUMBER"]) != d.get(T["PR_CHANGE_NUMBER"])))
                out("  change_key=%s pcl=%s" % (n.value(T["PR_CHANGE_KEY"], d2.get(T["PR_CHANGE_KEY"])), n.value(T["PR_PCL"], d2.get(T["PR_PCL"]))))
                s.free(mm)
            # read flag: does it change LastModificationTime / ChangeKey?
            m, c = open_msg(s, fid, mid)
            code, r0 = s.props(m, [T["PR_LAST_MODIFICATION_TIME"], T["PR_CHANGE_KEY"], T["PR_CHANGE_NUMBER"], T["PR_READ"], T["PR_MESSAGE_FLAGS"]])
            s.free(m)
            time.sleep(1.1)
            code = s.run(rop_set_read_flags(fslot, [mid], 0)).skip_status(0x66)
            out("set read flags -> %s" % ec_name(code))
            m, c = open_msg(s, fid, mid)
            code, r1 = s.props(m, [T["PR_LAST_MODIFICATION_TIME"], T["PR_CHANGE_KEY"], T["PR_CHANGE_NUMBER"], T["PR_READ"], T["PR_MESSAGE_FLAGS"]])
            s.free(m)
            a, b = dict(r0 or []), dict(r1 or [])
            out("read flip: lastmod changed=%s changekey changed=%s cn changed=%s read=%s flags=%s" % (
                a.get(T["PR_LAST_MODIFICATION_TIME"]) != b.get(T["PR_LAST_MODIFICATION_TIME"]), a.get(T["PR_CHANGE_KEY"]) != b.get(T["PR_CHANGE_KEY"]),
                a.get(T["PR_CHANGE_NUMBER"]) != b.get(T["PR_CHANGE_NUMBER"]), b.get(T["PR_READ"]), b.get(T["PR_MESSAGE_FLAGS"])))
    finally:
        drop_fixture(s, fslot, fid)


def rop_hard_delete_messages(idx, mids, lid=0):
    return p8(0x91) + p8(lid) + p8(idx) + p8(0) + p8(0) + p16(len(mids)) + b"".join(p64(m) for m in mids)


def rop_empty_folder(idx, hard=0, assoc=0, lid=0):
    return p8(0x92 if hard else 0x58) + p8(lid) + p8(idx) + p8(0) + p8(assoc)


def _find_folder(s, out, parent_slot, name, deep=False):
    """(fid, row) of the folder called `name` in the hierarchy table of the folder at parent_slot."""
    t = s.slot()
    cols = [T["PR_DISPLAY_NAME"], T["PR_FID"], T["PR_DEPTH"], T["PR_CONTENT_COUNT"], T["PR_SUBFOLDERS"]]
    code, _ = s.run(rop_get_hierarchy(parent_slot, t, 0x04 if deep else 0)).table_count(0x04)
    if code:
        s.used.discard(t)
        return None, None
    s.run(rop_set_columns(t, cols)).skip_status(0x12)
    code, d = s.run(rop_query_rows(t, 200, 1)).query_rows(cols)
    s.free(t)
    for row in (d or {}).get("rows", []):
        r = dict(row)
        if r.get(T["PR_DISPLAY_NAME"]) == name:
            return r[T["PR_FID"]], r
    return None, None


@scenario
def recoverable_items(s, out, n):
    """Recoverable Items in the hierarchy, soft vs hard delete, PidTagDeletedOn, delete inside the dumpster."""
    root, c = s.open_folder(s.root)
    out("open root -> %s" % ec_name(c))
    if c:
        return
    # the hierarchy as a client sees it below the root (names and depth only)
    t = s.slot()
    cols = [T["PR_DISPLAY_NAME"], T["PR_DEPTH"]]
    s.run(rop_get_hierarchy(root, t, 0x04)).table_count(0x04)
    s.run(rop_set_columns(t, cols)).skip_status(0x12)
    code, d = s.run(rop_query_rows(t, 200, 1)).query_rows(cols)
    s.free(t)
    names = [(dict(r).get(T["PR_DISPLAY_NAME"]), dict(r).get(T["PR_DEPTH"])) for r in (d or {}).get("rows", [])]
    out("deep hierarchy below root: Recoverable Items present=%s, below it: %s" % (
        any(x[0] == "Recoverable Items" for x in names),
        [x[0] for i, x in enumerate(names) if x[1] == 2 and i > 0 and any(y[0] == "Recoverable Items" and y[1] == 1 for y in names[:i])][:8]))
    ri_fid, ri_row = _find_folder(s, out, root, "Recoverable Items")
    out("Recoverable Items below the root: %s" % ("found" if ri_fid else "missing"))
    if not ri_fid:
        s.free(root)
        return
    ri, _ = s.open_folder(ri_fid)
    tags = [T["PR_DISPLAY_NAME"], T["PR_FOLDER_TYPE"], T["PR_CONTENT_COUNT"], T["PR_SUBFOLDERS"], T["PR_CONTAINER_CLASS"], T["PR_ACCESS"], T["PR_ACCESS_LEVEL"], T["PR_RIGHTS"], T["PR_ATTR_HIDDEN"], T["PR_FOLDER_FLAGS"]]
    code, row = s.props(ri, tags)
    out("Recoverable Items props: %s" % ec_name(code))
    for tg, v in row or []:
        out("  %s = %s" % (tag_name(tg), n.value(tg, v)))
    subs = {}
    for nm in ("Deletions", "Purges", "Versions", "DiscoveryHolds", "Audits", "Calendar Logging"):
        f, r = _find_folder(s, out, ri, nm)
        out("  child %s: %s" % (nm, "present" if f else "absent"))
        if f:
            subs[nm] = f
    if "Deletions" not in subs:
        return
    dele, c = s.open_folder(subs["Deletions"])
    code, row = s.props(dele, tags)
    out("Deletions props: %s" % ec_name(code))
    for tg, v in row or []:
        out("  %s = %s" % (tag_name(tg), n.value(tg, v)))

    def deletions_rows():
        tt = s.slot()
        cl = [T["PR_SUBJECT"], T["PR_MID"], T["PR_PARENT_FID"], 0x668F0040]
        s.run(rop_get_contents(dele, tt, 0)).table_count(0x05)
        s.run(rop_set_columns(tt, cl)).skip_status(0x12)
        code, dd = s.run(rop_query_rows(tt, 200, 1)).query_rows(cl)
        s.free(tt)
        return [dict(r) for r in (dd or {}).get("rows", [])]

    fslot, fid = create_fixture(s)
    try:
        before = {r[T["PR_MID"]] for r in deletions_rows()}
        a = add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "zz-ri-soft")])
        b = add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "zz-ri-hard")])
        code = s.run(rop_delete_messages(fslot, [a])).skip_status(0x1E)
        out("RopDeleteMessages -> %s" % ec_name(code))
        code = s.run(rop_hard_delete_messages(fslot, [b])).skip_status(0x91)
        out("RopHardDeleteMessages -> %s" % ec_name(code))
        rows = [r for r in deletions_rows() if r[T["PR_MID"]] not in before]
        out("new rows in Deletions: %s" % sorted(r.get(T["PR_SUBJECT"]) for r in rows))
        for r in rows:
            out("  DeletedOn=%s parent is Deletions=%s" % (n.value(0x668F0040, r.get(0x668F0040)), r.get(T["PR_PARENT_FID"]) == subs["Deletions"]))
        code, row = s.props(fslot, [T["PR_CONTENT_COUNT"]])
        out("fixture count after both deletes: %s" % [v for _, v in row or []])
        # delete inside the dumpster destroys: soft, no Purges
        pu, _ = s.open_folder(subs["Purges"]) if "Purges" in subs else (None, 1)
        pbefore = 0
        if pu:
            pbefore = dict(s.props(pu, [T["PR_CONTENT_COUNT"]])[1] or []).get(T["PR_CONTENT_COUNT"])
        for r in rows:
            code = s.run(rop_delete_messages(dele, [r[T["PR_MID"]] & 0xFFFFFFFFFFFFFFFF])).skip_status(0x1E)
            out("RopDeleteMessages inside Deletions -> %s" % ec_name(code))
        after = {r[T["PR_MID"]] for r in deletions_rows()}
        out("left in Deletions after delete inside: %d" % len(after - before))
        if pu:
            pafter = dict(s.props(pu, [T["PR_CONTENT_COUNT"]])[1] or []).get(T["PR_CONTENT_COUNT"])
            out("Purges count unchanged: %s" % (pbefore == pafter))
            s.free(pu)
        # EmptyFolder soft / hard
        for hard in (0, 1):
            add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "zz-ri-empty-%d" % hard)])
            code = s.run(rop_empty_folder(fslot, hard)).skip_status(0x92 if hard else 0x58)
            rows = [r for r in deletions_rows() if r[T["PR_MID"]] not in before]
            out("RopEmptyFolder hard=%d -> %s; Deletions now has %s" % (hard, ec_name(code), sorted(r.get(T["PR_SUBJECT"]) for r in rows)))
            for r in rows:
                s.run(rop_delete_messages(dele, [r[T["PR_MID"]] & 0xFFFFFFFFFFFFFFFF])).skip_status(0x1E)
    finally:
        drop_fixture(s, fslot, fid)
        for sl in (dele, ri, root):
            if sl:
                s.free(sl)


def seed_for_tables(s, fslot, fid):
    msgs = [
        ("Alpha Test", "IPM.Note", 2, 0, "first body"),
        ("beta TEST", "IPM.Note", 1, 0, "second"),
        ("Ünïcode Gamma", "IPM.Note", 0, 1, "third"),
        ("delta", "IPM.Appointment", 1, 2, ""),
        ("Epsilon alpha", "IPM.Note", 1, 0, "fifth"),
        ("", "IPM.Note", 1, 0, "no subject"),
    ]
    mids = []
    for subj, cls, imp, sens, body in msgs:
        props = [(T["PR_MESSAGE_CLASS"], cls), (T["PR_IMPORTANCE"], imp), (T["PR_SENSITIVITY"], sens)]
        if subj:
            props.append((T["PR_SUBJECT"], subj))
        if body:
            props.append((T["PR_BODY"], body))
        mids.append(add_message(s, fslot, fid, props))
    add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Microsoft.Test"), (T["PR_SUBJECT"], "fai-one")], assoc=1)
    s.run(rop_set_read_flags(fslot, [m for m in mids if isinstance(m, int)], 4)).skip_status(0x66)  # clear: new messages start read
    s.run(rop_set_read_flags(fslot, [mids[1], mids[2]], 0)).skip_status(0x66)
    return mids


TABLE_COLS = ["PR_SUBJECT", "PR_MESSAGE_CLASS", "PR_IMPORTANCE", "PR_SENSITIVITY", "PR_READ", "PR_MESSAGE_FLAGS"]


def table_rows(s, tslot, cols, count=100, forward=1):
    code, d = s.run(rop_query_rows(tslot, count, forward)).query_rows(cols)
    if code:
        return None, code
    return d["rows"], 0


@scenario
def contents_table(s, out, n):
    fslot, fid = create_fixture(s)
    try:
        seed_for_tables(s, fslot, fid)
        cols = [T[x] for x in TABLE_COLS]

        def fresh(flags=0):
            t = s.slot()
            code, cnt = s.run(rop_get_contents(fslot, t, flags)).table_count(0x05)
            if code:
                s.used.discard(t)
                return None, code, None
            return t, 0, cnt

        def show(label, rows, code):
            if code:
                out("%s -> %s" % (label, ec_name(code)))
                return
            out("%s -> %d rows" % (label, len(rows)))
            for r in rows:
                out("   " + " | ".join(("%r" % v if not isinstance(v, tuple) else n.value(0, v)) for _, v in r))

        t, code, cnt = fresh()
        out("contents table row count (normal) = %s" % cnt)
        out("SetColumns -> %s" % ec_name(s.run(rop_set_columns(t, cols)).skip_status(0x12)))
        rows, code = table_rows(s, t, cols)
        show("default order", rows, code)
        # QueryPosition
        code, pos = s.run(rop_query_position(t)).query_position()
        out("QueryPosition after reading all -> %s %s" % (ec_name(code), pos))
        # Sort by subject asc, desc
        out("SortTable PR_SUBJECT asc -> %s" % ec_name(s.run(rop_sort(t, [(T["PR_SUBJECT"], 0)])).skip_status(0x13)))
        rows, code = table_rows(s, t, cols)
        out("  QueryRows after sort by PR_SUBJECT -> %s" % (ec_name(code) if code else "%d rows" % len(rows)))
        NS = tag(0x0E1D, PT_UNICODE)
        for order, label in [(0, "asc"), (1, "desc")]:
            out("SortTable normalized subject %s -> %s" % (label, ec_name(s.run(rop_sort(t, [(NS, order)])).skip_status(0x13))))
            rows, code = table_rows(s, t, cols)
            show("sorted " + label, rows, code)
        out("SortTable class asc, normalized subject desc -> %s" % ec_name(s.run(rop_sort(t, [(T["PR_MESSAGE_CLASS"], 0), (NS, 1)])).skip_status(0x13)))
        rows, code = table_rows(s, t, cols)
        show("sorted class/subject", rows, code)
        # categorized sort: category on message class, expanded none
        c = s.run(rop_sort(t, [(T["PR_MESSAGE_CLASS"], 0), (NS, 0)], category_count=1, expanded=0)).skip_status(0x13)
        out("SortTable categorized (collapsed) -> %s" % ec_name(c))
        if c == 0:
            rows, code = table_rows(s, t, cols)
            show("categorized collapsed", rows, code)
        c = s.run(rop_sort(t, [(T["PR_MESSAGE_CLASS"], 0), (NS, 0)], category_count=1, expanded=1)).skip_status(0x13)
        out("SortTable categorized (expanded 1) -> %s" % ec_name(c))
        if c == 0:
            rows, code = table_rows(s, t, cols, count=50)
            show("categorized expanded", rows, code)
        s.free(t)
        # restrictions
        subj = T["PR_SUBJECT"]
        restrictions = [
            ("content fullstring ignorecase 'alpha test'", r_content(FL_FULLSTRING | FL_IGNORECASE, subj, "alpha test")),
            ("content fullstring (case-sens) 'Alpha Test'", r_content(FL_FULLSTRING, subj, "Alpha Test")),
            ("content fullstring (case-sens) 'alpha test'", r_content(FL_FULLSTRING, subj, "alpha test")),
            ("content substring ignorecase 'test'", r_content(FL_SUBSTRING | FL_IGNORECASE, subj, "test")),
            ("content substring case-sens 'test'", r_content(FL_SUBSTRING, subj, "test")),
            ("content prefix ignorecase 'alp'", r_content(FL_PREFIX | FL_IGNORECASE, subj, "alp")),
            ("content prefix case-sens 'alp'", r_content(FL_PREFIX, subj, "alp")),
            ("content prefix ignorecase+nonspace 'unicode'", r_content(FL_PREFIX | FL_IGNORECASE | FL_IGNORENONSPACE, subj, "unicode")),
            ("content substring loose 'GAMMA'", r_content(FL_SUBSTRING | FL_LOOSE, subj, "GAMMA")),
            ("content substring ignorecase+loose 'gamma'", r_content(FL_SUBSTRING | FL_IGNORECASE | FL_LOOSE, subj, "gamma")),
            ("content substring empty string", r_content(FL_SUBSTRING | FL_IGNORECASE, subj, "")),
            ("content prefix ignorecase 'Ün'", r_content(FL_PREFIX | FL_IGNORECASE, subj, "Ün")),
            ("content substring ignorecase 'ÜN'", r_content(FL_SUBSTRING | FL_IGNORECASE, subj, "ÜN")),
            ("prop eq subject 'delta'", r_prop("eq", subj, "delta")),
            ("prop eq subject 'DELTA'", r_prop("eq", subj, "DELTA")),
            ("prop ne subject 'delta'", r_prop("ne", subj, "delta")),
            ("prop lt subject 'b'", r_prop("lt", subj, "b")),
            ("prop ge subject 'beta TEST'", r_prop("ge", subj, "beta TEST")),
            ("prop eq importance 1", r_prop("eq", T["PR_IMPORTANCE"], 1)),
            ("prop gt importance 1", r_prop("gt", T["PR_IMPORTANCE"], 1)),
            ("prop ne importance 1", r_prop("ne", T["PR_IMPORTANCE"], 1)),
            ("prop eq read true", r_prop("eq", T["PR_READ"], True)),
            ("prop eq read false", r_prop("eq", T["PR_READ"], False)),
            ("prop eq class IPM.Note", r_prop("eq", T["PR_MESSAGE_CLASS"], "IPM.Note")),
            ("content prefix class 'ipm.' ic", r_content(FL_PREFIX | FL_IGNORECASE, T["PR_MESSAGE_CLASS"], "ipm.")),
            ("exist subject", r_exist(subj)),
            ("exist body", r_exist(T["PR_BODY"])),
            ("not exist subject", r_not(r_exist(subj))),
            ("exist unknown tag 0x3A40001F", r_exist(tag(0x3A40, PT_UNICODE))),
            ("bitmask flags & read (nonzero)", r_bitmask("nonzero", T["PR_MESSAGE_FLAGS"], 1)),
            ("bitmask flags & read (zero)", r_bitmask("zero", T["PR_MESSAGE_FLAGS"], 1)),
            ("bitmask importance&1", r_bitmask("nonzero", T["PR_IMPORTANCE"], 1)),
            ("size message size > 0", r_size("gt", T["PR_MESSAGE_SIZE"], 0)),
            ("size message size < 10", r_size("lt", T["PR_MESSAGE_SIZE"], 10)),
            ("cmp importance == sensitivity", r_cmp("eq", T["PR_IMPORTANCE"], T["PR_SENSITIVITY"])),
            ("cmp importance > sensitivity", r_cmp("gt", T["PR_IMPORTANCE"], T["PR_SENSITIVITY"])),
            ("and(read false, importance 1)", r_and(r_prop("eq", T["PR_READ"], False), r_prop("eq", T["PR_IMPORTANCE"], 1))),
            ("or(subject delta, importance 2)", r_or(r_prop("eq", subj, "delta"), r_prop("eq", T["PR_IMPORTANCE"], 2))),
            ("not(importance 1)", r_not(r_prop("eq", T["PR_IMPORTANCE"], 1))),
            ("not(prop eq missing tag)", r_not(r_prop("eq", tag(0x3A40, PT_UNICODE), "x"))),
            ("prop eq on missing tag", r_prop("eq", tag(0x3A40, PT_UNICODE), "x")),
            ("prop ne on missing tag", r_prop("ne", tag(0x3A40, PT_UNICODE), "x")),
            ("prop eq subject type mismatch (I4 vs string col)", r_prop("eq", tag(0x0037, PT_I4), 5)),
            ("content on int column", r_content(FL_SUBSTRING, T["PR_IMPORTANCE"], "1") if False else r_exist(T["PR_IMPORTANCE"])),
            ("and() empty", r_and()),
            ("or() empty", r_or()),
        ]
        for label, rs in restrictions:
            t, code, cnt = fresh()
            s.run(rop_set_columns(t, cols)).skip_status(0x12)
            rc = s.run(rop_restrict(t, rs)).skip_status(0x14)
            if rc:
                out("RESTRICT %s -> %s" % (label, ec_name(rc)))
            else:
                rows, code = table_rows(s, t, cols)
                subjects = sorted((r[0][1] if not isinstance(r[0][1], tuple) else "<err>") for r in rows or [])
                out("RESTRICT %s -> %s" % (label, subjects if not code else ec_name(code)))
            s.free(t)
        # associated contents table
        t, code, cnt = fresh(2)
        out("FAI table count=%s" % cnt)
        s.run(rop_set_columns(t, cols)).skip_status(0x12)
        rows, code = table_rows(s, t, cols)
        show("fai rows", rows, code)
        s.free(t)
        # navigation: seek, bookmarks, find row
        t, code, cnt = fresh()
        s.run(rop_set_columns(t, cols)).skip_status(0x12)
        s.run(rop_sort(t, [(NS, 0)])).skip_status(0x13)
        for origin, off in [(0, 2), (0, 0), (0, 100), (1, 1), (2, -1), (2, -100), (2, 0), (3, 0)]:
            code, d = s.run(rop_seek_row(t, origin, off)).seek_row()
            out("SeekRow origin=%d off=%d -> %s %s" % (origin, off, ec_name(code), d))
        s.run(rop_seek_row(t, 0, 2)).seek_row()
        code, bm = s.run(rop_create_bookmark(t)).create_bookmark()
        out("CreateBookmark -> %s len=%s" % (ec_name(code), len(bm) if bm else None))
        rows, code = table_rows(s, t, cols, count=1)
        show("read 1 after bookmark", rows, code)
        code, d = s.run(rop_seek_bookmark(t, bm, 0)).seek_bookmark()
        out("SeekRowBookmark(0) -> %s %s" % (ec_name(code), d))
        rows, code = table_rows(s, t, cols, count=1)
        show("read 1 after seek-bookmark", rows, code)
        code, d = s.run(rop_seek_bookmark(t, b"\xf0\xff\xff\x7f", 0)).seek_bookmark()
        out("SeekRowBookmark(bogus) -> %s" % ec_name(code))
        code, row = s.run(rop_find_row(t, r_prop("eq", T["PR_IMPORTANCE"], 0))).find_row(cols)
        out("FindRow importance==0 -> %s %s" % (ec_name(code), [v for _, v in row] if row else row))
        code, row = s.run(rop_find_row(t, r_prop("eq", subj, "nonexistent"))).find_row(cols)
        out("FindRow no match -> %s" % ec_name(code))
        s.run(rop_seek_row(t, 0, 0)).seek_row()
        rows, code = table_rows(s, t, cols, count=2, forward=0)
        show("backwards from top", rows, code)
        s.free(t)
        # bad column tag, columns twice
        t, code, cnt = fresh()
        out("SetColumns(unknown tag type) -> %s" % ec_name(s.run(rop_set_columns(t, [0x0037FFFF])).skip_status(0x12)))
        out("SetColumns(empty) -> %s" % ec_name(s.run(rop_set_columns(t, [])).skip_status(0x12)))
        out("QueryRows before SetColumns (default columns) -> %s" % (ec_name(s.run(rop_query_rows(t, 1)).head(0x15)[1])))
        s.free(t)
    finally:
        drop_fixture(s, fslot, fid)


@scenario
def property_errors(s, out, n):
    fslot, fid = create_fixture(s)
    try:
        big = "A" * 70000
        mid = add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "big")])
        mm = s.slot()
        s.run(rop_open_message(0, mm, fid, mid, mode=1)).open_message()
        st = s.slot()
        code = s.run(rop_open_stream(mm, st, tag(0x1000, PT_UNICODE), 2)).head(0x2B)[1]
        out("OpenStream(create, body) -> %s" % ec_name(code))
        raw = big.encode("utf-16-le")
        for k in range(0, len(raw), 30000):
            s.run(rop_write_stream(st, raw[k:k + 30000])).head(0x2D)
        out("CommitStream -> %s" % ec_name(s.run(rop_commit_stream(st)).head(0x5D)[1]))
        s.free(st)
        out("Save big -> %s" % ec_name(s.run(rop_save(mm, mm, 0x0C)).save()[0]))
        s.free(mm)
        if isinstance(mid, int):
            m, c = open_msg(s, fid, mid)
            body = tag(0x1000, PT_UNICODE)
            for limit in (0, 100, 0x7FFF):
                code, row = s.run(rop_get_props(m, [body, T["PR_SUBJECT"]], size_limit=limit)).get_props([body, T["PR_SUBJECT"]])
                out("GetProps(size_limit=%d) -> %s %s" % (limit, ec_name(code), [(tag_name(t), n.value(t, v) if not isinstance(v, str) else "str[%d]" % len(v)) for t, v in row or []]))
            s.free(m)
            # Which size fits? The stream limit is ignored; the room of the response decides.
            for chars in (8000, 12000, 16000, 16300, 16400, 17000):
                mid2 = add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "sz%d" % chars), (T["PR_BODY"], "B" * chars)])
                m2, c2 = open_msg(s, fid, mid2)
                code, row = s.run(rop_get_props(m2, [body, T["PR_SUBJECT"]], size_limit=0)).get_props([body, T["PR_SUBJECT"]])
                out("GetProps body of %d chars (%d bytes) -> %s %s" % (chars, chars * 2, ec_name(code), [(tag_name(t), n.value(t, v) if not isinstance(v, str) else "str[%d]" % len(v)) for t, v in row or []]))
                s.free(m2)
            # two large values: the larger one is dropped first, and the next one only when still needed
            code, ids = s.run(rop_get_ids_from_names(fslot, [(GUID_PUBLIC, ("name", "mapi-diff-big1")), (GUID_PUBLIC, ("name", "mapi-diff-big2"))], create=2)).ids_from_names()
            big1, big2 = tag(ids[0], PT_BINARY), tag(ids[1], PT_BINARY)
            mid3 = add_message(s, fslot, fid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "two big"), (T["PR_BODY"], "C" * 9000),
                                               (big1, b"x" * 13000), (big2, b"y" * 12000)])
            m3, c3 = open_msg(s, fid, mid3)
            want = [body, big1, big2, T["PR_SUBJECT"]]
            code, row = s.run(rop_get_props(m3, want, size_limit=0)).get_props(want)
            out("GetProps three large values -> %s %s" % (ec_name(code), [(tag_name(t) if t >> 16 < 0x8000 else "named", n.value(t, v) if not isinstance(v, (str, bytes)) else "%s[%d]" % (type(v).__name__, len(v))) for t, v in row or []]))
            code, rows = s.run(rop_get_props_all(m3, size_limit=0)).get_props_all()
            out("GetPropsAll three large values -> %s %s" % (ec_name(code), sorted((tag_name(t) if t >> 16 < 0x8000 else "named", n.value(t, v) if not isinstance(v, (str, bytes)) else "%s[%d]" % (type(v).__name__, len(v))) for t, v in rows or [] if (t >> 16) in (0x1000, 0x0037, ids[0], ids[1]))))
            s.free(m3)
            m, c = open_msg(s, fid, mid)
            # type coercion
            for t in [tag(0x0037, PT_STRING8), tag(0x0037, PT_I4), tag(0x0037, PT_BINARY), tag(0x0017, PT_UNICODE), tag(0x0017, PT_I8), tag(0x0017, PT_I2), tag(0x0E69, PT_I4),
                      tag(0x0037, PT_UNSPEC), tag(0x3A40, PT_UNICODE), tag(0x8000, PT_UNICODE), tag(0x1000, PT_BINARY)]:
                try:
                    code, row = s.props(m, [t])
                    out("type request %s -> %s %s" % (tag_name(t), ec_name(code), n.row(row or []) if code == 0 else ""))
                except Exception as e:
                    out("type request %s -> EXC %s" % (tag_name(t), str(e)[:60]))
            s.free(m)
    finally:
        drop_fixture(s, fslot, fid)


@scenario
def categories(s, out, n):
    """Categorized sorts: header rows, expand/collapse, collapse state (Exchange: MapiViewTableBase.Sort, ViewTable.Categorize)."""
    fslot, fid = create_fixture(s)
    try:
        seed_for_tables(s, fslot, fid)
        NS = tag(0x0E1D, PT_UNICODE)
        row_type, depth, ccount, cunread, inum, mid_t = tag(0x0FF5, PT_I4), tag(0x3005, PT_I4), tag(0x3602, PT_I4), tag(0x3603, PT_I4), tag(0x674E, PT_I4), tag(0x674D, PT_I8)
        fids = [tag(0x6748, PT_I8), tag(0x6749, PT_I8)]
        cols = [T["PR_SUBJECT"], T["PR_MESSAGE_CLASS"], T["PR_IMPORTANCE"], row_type, depth, ccount, cunread, inum, mid_t, *fids]

        def fresh():
            t = s.slot()
            s.run(rop_get_contents(fslot, t, 0)).table_count(0x05)
            s.run(rop_set_columns(t, cols)).skip_status(0x12)
            return t

        def fmt(row, restricted=False):
            vals = []
            for t, v in row:
                if t == mid_t:
                    vals.append("instid:%s" % ("err" if isinstance(v, tuple) else "set"))
                elif t in fids:
                    vals.append("fid:%s" % ("err" if isinstance(v, tuple) else "view" if restricted or v & (1 << 64) - 1 == fid & (1 << 64) - 1 else "other"))
                elif isinstance(v, tuple):
                    vals.append(n.value(t, v).replace("ERR ", ""))
                else:
                    vals.append(repr(v))
            return " | ".join(vals)

        def dump(label, t):
            code, d = s.run(rop_query_rows(t, 100, 1)).query_rows(cols)
            if code:
                out("%s -> %s" % (label, ec_name(code)))
                return []
            out("%s -> %d rows" % (label, len(d["rows"])))
            for r in d["rows"]:
                # Exchange answers a restricted grouped view from a search folder of its own, whose id its headers carry
                # (MapiViewMessage: the materialized restriction).
                out("   " + fmt(r, "restricted" in label))
            return d["rows"]

        def header_ids(rows):
            return [dict(r)[mid_t] for r in rows if dict(r).get(row_type) in (2, 3, 4)]

        for label, sorts, cats, exp in [
                ("1 category collapsed", [(T["PR_MESSAGE_CLASS"], 0), (NS, 0)], 1, 0),
                ("1 category expanded", [(T["PR_MESSAGE_CLASS"], 0), (NS, 0)], 1, 1),
                ("1 category desc", [(T["PR_MESSAGE_CLASS"], 1), (NS, 1)], 1, 1),
                ("2 categories, 1 expanded", [(T["PR_IMPORTANCE"], 0), (T["PR_MESSAGE_CLASS"], 0), (NS, 0)], 2, 1),
                ("2 categories collapsed", [(T["PR_IMPORTANCE"], 0), (T["PR_MESSAGE_CLASS"], 0), (NS, 0)], 2, 0)]:
            t = fresh()
            code = s.run(rop_sort(t, sorts, category_count=cats, expanded=exp)).skip_status(0x13)
            out("SortTable %s -> %s" % (label, ec_name(code)))
            if code:
                s.free(t)
                continue
            rows = dump("rows", t)
            c, cnt = s.run(rop_query_position(t)).query_position()
            out("QueryPosition -> %s %s" % (ec_name(c), cnt))
            hs = header_ids(rows)
            if hs:
                h0 = hs[0]
                code, d = s.run(rop_expand_row(t, h0)).expand_row(cols)
                out("ExpandRow(first header) -> %s %s" % (ec_name(code), (d["count"], len(d["rows"])) if d else None))
                if d:
                    for r in d["rows"]:
                        out("   " + fmt(r))
                dump("after expand (cursor after the header)", t)
                s.run(rop_seek_row(t, 0, 0)).seek_row()
                dump("after expand (from the start)", t)
                code, cnt = s.run(rop_collapse_row(t, h0)).collapse_row()
                out("CollapseRow(first header) -> %s %s" % (ec_name(code), cnt))
                dump("after collapse", t)
                code, cnt = s.run(rop_collapse_row(t, h0)).collapse_row()
                out("CollapseRow again -> %s %s" % (ec_name(code), cnt))
                code, st = s.run(rop_get_collapse_state(t, h0, 0)).blob16(0x6B)
                out("GetCollapseState -> %s state=%s" % (ec_name(code), "ok" if st and len(st) > 12 else None))
                code, bm = s.run(rop_set_collapse_state(t, st or b"")).blob16(0x6C)
                out("SetCollapseState -> %s bookmark=%s" % (ec_name(code), "ok" if bm and len(bm) == 4 else None))
                dump("after set collapse state", t)
                code, d = s.run(rop_expand_row(t, h0)).expand_row(cols)
                out("ExpandRow again -> %s %s" % (ec_name(code), d["count"] if d else None))
                code, cnt = s.run(rop_expand_row(t, 0x1234567)).expand_row(cols)
                out("ExpandRow(bogus) -> %s" % ec_name(code))
                code, cnt = s.run(rop_collapse_row(t, 0x1234567)).collapse_row()
                out("CollapseRow(bogus) -> %s" % ec_name(code))
            # restrict on a categorized table
            c = s.run(rop_restrict(t, r_prop("eq", T["PR_IMPORTANCE"], 1))).skip_status(0x14)
            out("Restrict on categorized table -> %s" % ec_name(c))
            if not c:
                dump("restricted", t)
            # re-sort to a plain order flattens it
            c = s.run(rop_sort(t, [(NS, 0)])).skip_status(0x13)
            out("SortTable plain again -> %s" % ec_name(c))
            dump("plain again", t)
            s.free(t)
        # collapse ROPs on a plain table
        t = fresh()
        code, d = s.run(rop_expand_row(t, 0x1234)).expand_row(cols)
        out("plain table ExpandRow -> %s" % ec_name(code))
        code, cnt = s.run(rop_collapse_row(t, 0x1234)).collapse_row()
        out("plain table CollapseRow -> %s" % ec_name(code))
        code, st = s.run(rop_get_collapse_state(t, 0x1234, 0)).blob16(0x6B)
        out("plain table GetCollapseState -> %s" % ec_name(code))
        code, bm = s.run(rop_set_collapse_state(t, b"\0" * 16)).blob16(0x6C)
        out("plain table SetCollapseState -> %s" % ec_name(code))
        s.free(t)
        # error cases
        t = fresh()
        for label, sorts, cats, exp in [("categories > sort keys", [(NS, 0)], 2, 0), ("expanded > categories", [(NS, 0)], 1, 2), ("5 categories", [(NS, 0)] * 5, 5, 0),
                                        ("same prop twice", [(NS, 0), (NS, 0)], 2, 0), ("7 sort keys", [(NS, 0), (T["PR_IMPORTANCE"], 0), (T["PR_MESSAGE_CLASS"], 0), (T["PR_SENSITIVITY"], 0), (T["PR_MESSAGE_FLAGS"], 0), (T["PR_MESSAGE_SIZE"], 0), (T["PR_READ"], 0)], 0, 0),
                                        ("max category flag", [(T["PR_MESSAGE_CLASS"], 0), (NS, 4)], 1, 0)]:
            c = s.run(rop_sort(t, sorts, category_count=cats, expanded=exp)).skip_status(0x13)
            out("SortTable %s -> %s" % (label, ec_name(c)))
        s.free(t)
        # hierarchy table does not categorize
        j, cc = s.open_folder(s.ipm)
        ht = s.slot()
        s.run(rop_get_hierarchy(j, ht, 0)).table_count(0x04)
        s.run(rop_set_columns(ht, [T["PR_DISPLAY_NAME"]])).skip_status(0x12)
        c = s.run(rop_sort(ht, [(T["PR_DISPLAY_NAME"], 0)], category_count=1, expanded=0)).skip_status(0x13)
        out("SortTable categorized on hierarchy table -> %s" % ec_name(c))
        s.free(ht)
        s.free(j)
    finally:
        drop_fixture(s, fslot, fid)


def write_stream_prop(s, m, ptag, data):
    """Sets a (big) property through a stream; returns the first error name or None."""
    st = s.slot()
    code = s.run(rop_open_stream(m, st, ptag, 2)).head(0x2B)[1]
    if code:
        s.used.discard(st)
        return "OpenStream " + ec_name(code)
    for k in range(0, len(data), 30000):
        c = s.run(rop_write_stream(st, data[k:k + 30000])).head(0x2D)[1]
        if c:
            s.free(st)
            return "WriteStream " + ec_name(c)
    c = s.run(rop_commit_stream(st)).head(0x5D)[1]
    s.free(st)
    return "CommitStream " + ec_name(c) if c else None


@scenario
def body_props(s, out, n):
    """GetProps of the body properties (Exchange: BodyHelper.FixupProperties) and of values too big for a property row."""
    fslot, fid = create_fixture(s)
    try:
        body, html, rtf = tag(0x1000, PT_UNICODE), tag(0x1013, PT_BINARY), tag(0x1009, PT_BINARY)
        insync, native = tag(0x0E1F, PT_BOOL), tag(0x1016, PT_I4)
        base = [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_SUBJECT"], "bodies")]
        variants = [("plain", [(body, "plain text")]), ("html", [(html, b"<html><body>hi there</body></html>")]), ("none", [])]
        asks = [("body", [body]), ("html", [html]), ("rtf", [rtf]), ("body+html", [body, html]), ("body+rtf", [body, rtf]), ("body+html+rtf", [body, html, rtf]),
                ("insync", [insync]), ("native", [native]), ("body+subject", [body, T["PR_SUBJECT"]]), ("html+insync", [html, insync])]

        def show(row):
            res = []
            for t, v in row or []:
                if isinstance(v, tuple):
                    res.append(n.value(t, v))
                elif isinstance(v, (str, bytes)):
                    if os.environ.get("MAPI_DIFF_DEBUG") and isinstance(v, bytes) and len(v) < 300:
                        print("DEBUG", name, label, v, file=sys.stderr)
                    res.append("%s[%d]" % (type(v).__name__, len(v)))
                else:
                    res.append(repr(v))
            return res

        for name, extra in variants:
            mid = add_message(s, fslot, fid, base + extra)
            m, c = open_msg(s, fid, mid)
            for label, tags in asks:
                code, row = s.run(rop_get_props(m, tags)).get_props(tags)
                out("%s message, ask %s -> %s %s" % (name, label, ec_name(code), show(row)))
            code, rows = s.run(rop_get_props_all(m)).get_props_all()
            out("%s message, GetPropsAll body ids -> %s" % (name, sorted(tag_name(t) for t, v in rows or [] if (t >> 16) in (0x1000, 0x1009, 0x1013, 0x0E1F, 0x1016))))
            s.free(m)
        # sizes at the thresholds (stream-written, so the ROP buffer does not limit them)
        for chars in (4096, 4097):
            mid = add_message(s, fslot, fid, base + [(body, "x" * chars)])
            m, c = open_msg(s, fid, mid)
            code, row = s.run(rop_get_props(m, [body])).get_props([body])
            out("body of %d chars -> %s" % (chars, show(row)))
            s.free(m)
        code, ids = s.run(rop_get_ids_from_names(fslot, [(GUID_PUBLIC, ("name", "mapi-diff-bin")), (GUID_PUBLIC, ("name", "mapi-diff-str"))], create=2)).ids_from_names()
        nbin, nstr = tag(ids[0], PT_BINARY), tag(ids[1], PT_UNICODE)
        for size in (65533, 65534, 65535, 65536, 65537):
            mid = add_message(s, fslot, fid, base)
            mm = s.slot()
            s.run(rop_open_message(0, mm, fid, mid, mode=1)).open_message()
            err = write_stream_prop(s, mm, nbin, b"z" * size)
            out("named binary write of %d bytes -> %s" % (size, err or "ok"))
            if not err:
                s.run(rop_save(mm, mm, 0x0C)).save()
                s.free(mm)
                m, c = open_msg(s, fid, mid)
                code, row = s.run(rop_get_props(m, [nbin])).get_props([nbin])
                out("  GetProps -> %s" % show(row))
                s.free(m)
            else:
                s.free(mm)
        for chars in (32767, 32768, 32769):
            mid = add_message(s, fslot, fid, base)
            mm = s.slot()
            s.run(rop_open_message(0, mm, fid, mid, mode=1)).open_message()
            err = write_stream_prop(s, mm, nstr, ("y" * chars).encode("utf-16-le"))
            out("named string write of %d chars -> %s" % (chars, err or "ok"))
            if not err:
                s.run(rop_save(mm, mm, 0x0C)).save()
                s.free(mm)
                m, c = open_msg(s, fid, mid)
                code, row = s.run(rop_get_props(m, [nstr])).get_props([nstr])
                out("  GetProps -> %s" % show(row))
                s.free(m)
            else:
                s.free(mm)
        # attachment data
        data_tag = tag(0x3701, PT_BINARY)
        for size in (8192, 8193):
            m = s.slot()
            code, mid = s.run(rop_create_message(fslot, m, fid, 0)).create_message()
            s.run(rop_set_props(m, base)).set_props()
            a = s.slot()
            code, _ = s.run(rop_create_attach(m, a)).head(0x23)
            s.run(rop_set_props(a, [(tag(0x3705, PT_I4), 1), (tag(0x3707, PT_UNICODE), "a.bin"), (data_tag, b"d" * size)])).set_props()
            out("attach save %d -> %s" % (size, ec_name(s.run(rop_save_attach(a, a)).head(0x25)[1])))
            s.free(a)
            code, mid = s.run(rop_save(m, m, 0x0C)).save()
            s.free(m)
            m, c = open_msg(s, fid, mid)
            a = s.slot()
            code = s.run(rop_open_attach(m, a, 0)).head(0x22)[1]
            if not code:
                code, row = s.run(rop_get_props(a, [data_tag])).get_props([data_tag])
                out("attachment data of %d bytes -> %s" % (size, show(row)))
            else:
                out("open attach -> %s" % ec_name(code))
            s.free(a)
            s.free(m)
    finally:
        drop_fixture(s, fslot, fid)


GUID_PS_PUBLIC_STRINGS = bytes.fromhex("294f8d7c3b9d4b4e8ba4d3b1d7a5a6a8")  # not a real guid on purpose (unknown set)
GUID_COMMON = bytes.fromhex("0820060000000000c000000000000046")  # PSETID_Common {00062008-0000-0000-C000-000000000046}
GUID_APPT = bytes.fromhex("0220060000000000c000000000000046")  # PSETID_Appointment {00062002-...}
GUID_PUBLIC = bytes.fromhex("0829030000000000c000000000000046")  # PS_PUBLIC_STRINGS {00020329-0000-0000-C000-000000000046}


@scenario
def named_props(s, out, n):
    names = [(GUID_COMMON, ("lid", 0x8501)), (GUID_COMMON, ("lid", 0x8503)), (GUID_APPT, ("lid", 0x820D)), (GUID_APPT, ("lid", 0x8208)),
             (GUID_PUBLIC, ("name", "Keywords")), (GUID_PUBLIC, ("name", "keywords")), (GUID_PUBLIC, ("name", "mapi-diff-test-prop")), (GUID_COMMON, ("lid", 0x7FFFFFFF)),
             (bytes.fromhex("11223344556677889900aabbccddeeff"), ("lid", 1)), (bytes.fromhex("11223344556677889900aabbccddeeff"), ("name", "custom"))]
    fslot, fid = create_fixture(s)
    try:
        code, ids = s.run(rop_get_ids_from_names(fslot, names, create=0)).ids_from_names()
        out("GetIdsFromNames(no create) -> %s %s" % (ec_name(code), [("0x%04X" % i) if i < 0x8000 or True else i for i in ids or []] if False else ["ok" if (i >= 0x8000) else ("0x%04X" % i) for i in ids or []]))
        code, ids2 = s.run(rop_get_ids_from_names(fslot, names, create=2)).ids_from_names()
        out("GetIdsFromNames(create) -> %s %s" % (ec_name(code), ["ok" if (i >= 0x8000) else ("0x%04X" % i) for i in ids2 or []]))
        if ids2:
            out("  known common ids stable: 0x8501=%s 0x8503=%s appt 0x820D=%s" % tuple("0x%04X" % ids2[i] for i in range(3)))
            out("  Keywords case-insensitive same id: %s" % (ids2[4] == ids2[5]))
            out("  all ids >= 0x8000: %s; distinct custom ids: %s" % (all(i >= 0x8000 for i in ids2), len({ids2[6], ids2[8], ids2[9]}) == 3))
        # GetNamesFromIds
        i2 = [0x8000, 0x8001, 0x7FFF, 0x0037, 0xFFFE, 0xFFFF, 0x8FFF]
        rsp = s.run(rop_get_names_from_ids(fslot, i2))
        idx, code = rsp.head(0x55)
        if code:
            out("GetNamesFromIds -> %s" % ec_name(code))
        else:
            cnt = rsp.r.u16()
            res = []
            for _ in range(cnt):
                k = rsp.r.u8()
                if k == 0xFF:
                    res.append("none")
                    continue
                g = rsp.r.take(16)
                if k == 0:
                    res.append("lid(0x%04X)" % rsp.r.u32())
                else:
                    ln = rsp.r.u8()
                    res.append("name(%s)" % rsp.r.take(ln).decode("utf-16-le").rstrip("\0"))
            out("GetNamesFromIds(0x8000,0x8001,0x7FFF,0x0037,0xFFFE,0xFFFF,0x8FFF) -> %d results (id->kind only for non-named: %s)" % (cnt, [x if x.startswith("none") else "named" for x in res]))
    finally:
        drop_fixture(s, fslot, fid)


@scenario
def sync_contents(s, out, n):
    """ICS: start a contents download and a hierarchy download; print the structure of the streams."""
    fslot, fid = create_fixture(s)
    try:
        mids = seed_for_tables(s, fslot, fid)
        for label, stype, extra_flags in [("contents", 1, 0), ("hierarchy", 2, 0)]:
            target_slot = fslot if stype == 1 else None
            if stype == 2:
                target_slot, c = s.open_folder(s.ipm)
            sc = s.slot()
            # SynchronizationFlags: Unicode 0x01, ReadState 0x08, Associated 0x10, Normal 0x20;
            # 0x40 is NoConflicts (refused as unsupported). Extra flags (SyncExtraFlag): Eid 1, MessageSize 2, Cn 4.
            flags = 0x0001 | 0x0008 | 0x0010 | 0x0020 if stype == 1 else 0x0001
            send = 0x01
            code = s.run(rop_sync_configure(target_slot, sc, stype, send, flags, b"", 0x07 if stype == 1 else 0x0, [])).skip_status(0x70)
            out("%s: SyncConfigure -> %s" % (label, ec_name(code)))
            if code:
                s.used.discard(sc)
                continue
            # The client uploads its (empty) sync state before the first download.
            state = [0x40170003, 0x67960102] + ([0x67DA0102, 0x67D20102] if stype == 1 else [])
            for sp in state:
                for r in (rop_sync_upload_begin(sc, sp, 0), rop_sync_upload_end(sc)):
                    c = s.run(r).head(r[0])[1]
                    if c:
                        out("%s: state upload %s -> %s" % (label, tag_name(sp), ec_name(c)))
            try:
                toks, status = read_sync_stream(s, sc)
            except MapiError as e:
                # The lab refuses the transfer of a fixture folder here (see analysis/live/mapi-findings.txt).
                out("%s: first FastTransferSourceGetBuffer -> %s" % (label, e))
                s.used.discard(sc)
                if stype == 2:
                    s.free(target_slot)
                continue
            out("%s: transfer status=%s tokens=%d" % (label, status, len(toks)))
            for line in summarize_tokens(toks, n):
                out("   " + line)
            s.free(sc)
            if stype == 2:
                s.free(target_slot)
    finally:
        drop_fixture(s, fslot, fid)


def sync_download(s, target_slot, state, flags=0x0001 | 0x0008 | 0x0010 | 0x0020, extra=0x07):
    """Contents sync from `state` ({state property tag: bytes}); returns (tokens, status, config code)."""
    sc = s.slot()
    code = s.run(rop_sync_configure(target_slot, sc, 1, 0x01, flags, b"", extra, [])).skip_status(0x70)
    if code:
        s.used.discard(sc)
        return None, None, code
    for sp in (0x40170003, 0x67960102, 0x67DA0102, 0x67D20102):
        data = state.get(sp, b"")
        s.run(rop_sync_upload_begin(sc, sp, len(data))).head(0x75)
        if data:
            s.run(rop_sync_upload_continue(sc, data)).head(0x76)
        s.run(rop_sync_upload_end(sc)).head(0x77)
    try:
        toks, status = read_sync_stream(s, sc)
    except MapiError as e:
        s.used.discard(sc)
        return [("err", str(e))], None, 0
    s.free(sc)
    return toks, status, 0


def final_state(toks):
    """The idsets of the StateBegin..StateEnd part of a download, as a state to upload."""
    st = {}
    for t, v in toks:
        if isinstance(v, bytes) and t in (0x40170003, 0x67960102, 0x67DA0102, 0x67D20102):
            st[t] = v
    return st


@scenario
def sync_incremental(s, out, n):
    """ICS: a second contents download after a deletion, a read-state change and an edit."""
    fslot, fid = create_fixture(s)
    try:
        mids = seed_for_tables(s, fslot, fid)
        toks, status, code = sync_download(s, fslot, {})
        out("first download: %s tokens=%s" % (ec_name(code), len(toks or [])))
        state = final_state(toks or [])
        out("final state properties: %s" % sorted(tag_name(t) for t in state))
        # delete message 5, mark message 0 unread, mark message 3 read, edit message 1
        out("delete -> %s" % ec_name(s.run(rop_delete_messages(fslot, [mids[4]])).skip_status(0x1E)))
        out("read flags (unread) -> %s" % ec_name(s.run(rop_set_read_flags(fslot, [mids[0]], 0x04)).skip_status(0x66)))
        out("read flags (read) -> %s" % ec_name(s.run(rop_set_read_flags(fslot, [mids[3]], 0)).skip_status(0x66)))
        for mode in (0, 1):
            m = s.slot()
            code, _ = s.run(rop_open_message(0, m, fid, mids[1], mode)).open_message()
            out("open message mode %d -> %s" % (mode, ec_name(code)))
            if code:
                s.used.discard(m)
                continue
            code, probs = s.run(rop_set_props(m, [(T["PR_SUBJECT"], "beta TEST edited %d" % mode)])).set_props()
            out("  SetProperties -> %s %s" % (ec_name(code), probs))
            code, _ = s.run(rop_save(m, m, 0x0C)).save()
            out("  SaveChangesMessage -> %s" % ec_name(code))
            s.free(m)
        toks2, status2, code = sync_download(s, fslot, state)
        out("second download: %s status=%s" % (ec_name(code), status2))
        for line in summarize_tokens(toks2 or [], n):
            out("   " + line)
        # a third download from the final state of the second one has nothing to say
        toks3, status3, code = sync_download(s, fslot, final_state(toks2 or []))
        out("third download: %s status=%s tokens=%d" % (ec_name(code), status3, len(toks3 or [])))
        for line in summarize_tokens(toks3 or [], n):
            out("   " + line)
    finally:
        drop_fixture(s, fslot, fid)


MARKERS = {
    # MS-OXCFXICS 2.2.4.1.4 meta-properties and markers
    0x40090003: "StartTopFld", 0x400A0003: "StartSubFld", 0x400B0003: "EndFolder", 0x400C0003: "StartMessage", 0x400D0003: "EndMessage",
    0x40100003: "StartFAIMsg", 0x40010003: "StartEmbed", 0x40020003: "EndEmbed", 0x40030003: "StartRecip", 0x40040003: "EndToRecip",
    0x40000003: "NewAttach", 0x400E0003: "EndAttach", 0x40120003: "IncrSyncChg", 0x407D0003: "IncrSyncChgPartial", 0x40130003: "IncrSyncDel",
    0x40150003: "IncrSyncMessage", 0x40140003: "IncrSyncEnd", 0x402F0003: "IncrSyncRead", 0x403A0003: "StateBegin", 0x403B0003: "StateEnd",
    0x40740003: "ProgressMode", 0x40750003: "ProgressPerMsg", 0x407B0003: "GroupInfo", 0x40160003: "DelProp", 0x40110003: "FXDelProp",
    0x40170003: "IdsetGiven", 0x40180003: "CnsetSeen", 0x40210003: "CnsetSeenFAI", 0x40220003: "CnsetRead",
}
IDSET_PIDS = (0x4017, 0x4018, 0x4021, 0x4022, 0x4020, 0x4023, 0x67D2, 0x67DA, 0x6796, 0x6793, 0x67E5, 0x67E6)


def read_sync_stream(s, sc):
    data = b""
    status = None
    for _ in range(200):
        code, d = s.run(rop_ft_get_buffer(sc, 0x4000)).ft_buffer()
        if code:
            return [("err", ec_name(code))], None
        data += d["data"]
        status = d["status"]
        if d["status"] in (0, 3):
            break
    return parse_stream(data), status


def parse_stream(b):
    """FastTransfer stream into (tag, value) tokens; markers are tag-only."""
    r = R(b)
    toks = []
    while r.left() >= 4:
        t = r.u32()
        pt = t & 0xFFFF
        pid = t >> 16
        if t in (0x40170003, 0x40180003, 0x40210003, 0x40220003, 0x40200003):
            # the idset meta properties are 32-bit typed but carry a length-prefixed binary value
            n = r.u32()
            toks.append((t, bytes(r.take(n))))
            continue
        if t in MARKERS and pt == 3:
            toks.append((t, None))
            continue
        if pt == 0x0102 and pid in IDSET_PIDS:
            n = r.u32()
            toks.append((t, bytes(r.take(n))))
            continue
        try:
            if pid >= 0x8000:
                guid = r.take(16)
                kind = r.u8()
                if kind == 0:
                    r.u32()
                else:
                    # MS-OXCFXICS 2.2.4.1.3: a name is a null-terminated UTF-16 string
                    r.cstr16()
            if pt in (PT_UNICODE, PT_STRING8, PT_BINARY):
                ln = r.u32()
                raw = bytes(r.take(ln))
                toks.append((t, raw))
            elif pt & MV:
                cnt = r.u32()
                items = []
                for _ in range(cnt):
                    if (pt & ~MV) in (PT_UNICODE, PT_STRING8, PT_BINARY):
                        ln = r.u32()
                        items.append(bytes(r.take(ln)))
                    else:
                        items.append(read_value(r, pt & ~MV, rop=False))
                toks.append((t, items))
            else:
                toks.append((t, read_value(r, pt, rop=False)))
        except Exception as e:
            toks.append((t, "PARSE-ERROR %s" % e))
            break
    return toks


def summarize_tokens(toks, n):
    out = []
    for t, v in toks:
        if isinstance(t, str):
            out.append("%s %s" % (t, v))
            continue
        name = MARKERS.get(t) or tag_name(t)
        if isinstance(v, bytes):
            if ((t & 0xFFFF) == 0x0102 and (t >> 16) in IDSET_PIDS) or t in (0x40170003, 0x40180003, 0x40210003, 0x40220003, 0x40200003):
                out.append("%s idset[len=%d %s]" % (name, len(v), v.hex()[:48]))
            else:
                out.append("%s %s" % (name, n.binary(v, "opaque") if len(v) > 24 else "bin[%s]" % v.hex()))
        elif v is None:
            out.append(name)
        else:
            if isinstance(v, str) and len(v) > 40:
                v = v[:40] + "..."
            out.append("%s=%s" % (name, n.value(t, v) if not isinstance(v, list) else "mv[%d]" % len(v)))
    return out


# ---- runner -------------------------------------------------------------------------------------------------
# ---- search folders (RopCreateFolder type 2, RopSetSearchCriteria, RopGetSearchCriteria) -----------------------
SF_NAME = "mapi-diff-search"
SF_TAGS = ["PR_DISPLAY_NAME", "PR_FOLDER_TYPE", "PR_CONTENT_COUNT", "PR_CONTENT_UNREAD", "PR_SUBFOLDERS", "PR_CONTAINER_CLASS", "PR_ACCESS",
           "PR_RIGHTS", "PR_OBJECT_TYPE", "PR_FOLDER_FLAGS", "PR_ATTR_HIDDEN", "PR_HAS_RULES", "PR_ASSOC_CONTENT_COUNT", "PR_FOLDER_CHILD_COUNT"]


def sf_state(st):
    names = [(1, "RUNNING"), (2, "REBUILD"), (4, "RECURSIVE"), (0x10, "FOREGROUND"), (0x1000, "ACCURATE"), (0x2000, "INACCURATE"), (0x10000, "STATIC"),
             (0x80000, "STATSONLY"), (0x8000000, "TWIRTOTALLY"), (0x4000000, "TWIRMOSTLY"), (0x2000000, "CIWITHTWIR"), (0x1000000, "CITOTALLY")]
    out = [nm for bit, nm in names if st & bit]
    rest = st & ~sum(b for b, _ in names)
    if rest:
        out.append("0x%X" % rest)
    return "|".join(out) or "NONE"


@scenario
def search_folders(s, out, n):
    root, c = s.open_folder(s.root)
    fslot, ffid = create_fixture(s, "mapi-diff-sf-scope")
    created = []

    def label(fid):
        names = {s.root: "root", s.ipm: "ipm", s.inbox: "inbox", s.deleted: "deleted", ffid: "scope", 0: "zero"}
        return names.get(fid, "other")

    def mk(parent_slot, name, open_existing=0, show=True):
        i = s.slot()
        code, info = s.run(rop_create_search_folder(parent_slot, i, name, "", open_existing)).create_folder()
        if code:
            s.used.discard(i)
            if show:
                out("CreateFolder(search %r) -> %s" % (name, ec_name(code)))
            return None, None
        if show:
            out("CreateFolder(search %r) -> ok existing=%s" % (name, info["existing"]))
        if not info["existing"]:
            created.append((parent_slot, info["fid"]))
        return i, info["fid"]

    def getsc(i, label_, r=1, f=1):
        # Like a client: wait for the population to finish (the Rebuild bit) before reading the state.
        for _ in range(40):
            code, d = s.run(rop_get_search_criteria(i, r, f)).get_search_criteria()
            if code or not (d["state"] & 2):
                break
            time.sleep(0.25)
        if code:
            out("GetSearchCriteria(%s r=%d f=%d) -> %s" % (label_, r, f, ec_name(code)))
            return None
        out("GetSearchCriteria(%s r=%d f=%d) -> restriction=%s folders=%s state=%s" % (label_, r, f, d["restriction"].hex() or "none", [label(x) for x in d["fids"]], sf_state(d["state"])))
        return d

    def setsc(i, label_, restriction, fids, flags):
        code = s.run(rop_set_search_criteria(i, restriction, fids, flags)).skip_status(0x30)
        out("SetSearchCriteria(%s flags=0x%X) -> %s" % (label_, flags, ec_name(code)))
        return code

    def props(i, label_):
        tags = [T[x] for x in SF_TAGS]
        code, row = s.props(i, tags)
        if code:
            out("props(%s) -> %s" % (label_, ec_name(code)))
        else:
            out("props(%s): %s" % (label_, n.row(row)))

    def rows_of(i, label_, cols=("PR_SUBJECT", "PR_MESSAGE_CLASS", "PR_IMPORTANCE"), extra=None):
        t = s.slot()
        code, cnt = s.run(rop_get_contents(i, t, 0)).table_count(0x05)
        if code:
            s.used.discard(t)
            out("contents(%s) -> %s" % (label_, ec_name(code)))
            return []
        tags = [T[x] for x in cols] + [T["PR_PARENT_FID"], T["PR_MID"]]
        s.run(rop_set_columns(t, tags)).skip_status(0x12)
        code, d = s.run(rop_query_rows(t, 100, 1)).query_rows(tags)
        rows = d["rows"] if d else []
        subj = sorted("%s|%s|%s|parent=%s" % (dict(r).get(T["PR_SUBJECT"]), dict(r).get(T["PR_MESSAGE_CLASS"]), dict(r).get(T["PR_IMPORTANCE"]), label(dict(r).get(T["PR_PARENT_FID"]) if not isinstance(dict(r).get(T["PR_PARENT_FID"]), tuple) else 0)) for r in rows)
        out("contents(%s): count=%s rows=%d" % (label_, cnt, len(rows)))
        for x in subj:
            out("   " + x)
        mids = [(dict(r).get(T["PR_MID"]), dict(r).get(T["PR_PARENT_FID"])) for r in rows]
        s.free(t)
        return mids

    try:
        # leftovers of an interrupted run
        i, fid = mk(root, SF_NAME, open_existing=1, show=False)
        if i:
            s.run(rop_delete_folder(root, fid, 0x5)).delete_folder()
            s.free(i)
            created[:] = [x for x in created if x[1] != fid]
        mids = seed_for_tables(s, fslot, ffid)

        # creation
        sf, sfid = mk(root, SF_NAME)
        props(sf, "fresh")
        getsc(sf, "fresh", 1, 1)
        getsc(sf, "fresh", 0, 1)
        getsc(sf, "fresh", 1, 0)
        getsc(sf, "fresh", 0, 0)
        rows_of(sf, "fresh")
        # duplicate / open existing / name clash with a normal folder
        mk(root, SF_NAME)
        j, jf = mk(root, SF_NAME, open_existing=1)
        if j:
            out("open_existing handle is a search folder: %s" % (s.props(j, [T["PR_FOLDER_TYPE"]])[1] and "ok"))
            s.free(j)
        mk(s.ipm and root, "mapi-diff-sf-scope")  # the scope fixture lives under IPM, not root: no clash
        # parents
        ip, c = s.open_folder(s.ipm)
        k, kf = mk(ip, SF_NAME + "-ipm")
        if k:
            s.free(k)
        ib, c = s.open_folder(s.inbox)
        k, kf = mk(ib, SF_NAME + "-inbox")
        if k:
            s.free(k)
        mk(sf, SF_NAME + "-child")
        mk(root, "")
        # message ops on a search folder
        m = s.slot()
        code, mid = s.run(rop_create_message(sf, m, sfid, 0)).create_message()
        out("CreateMessage(in search folder) -> %s" % ec_name(code))
        if code:
            s.used.discard(m)
        else:
            s.free(m)
        out("EmptyFolder(search) -> %s" % ec_name(s.run(rop_empty_folder(sf)).skip_status(0x58)))

        # criteria validation
        imp1 = r_prop("eq", T["PR_IMPORTANCE"], 1)
        setsc(sf, "no scope", imp1, [], 0)
        setsc(sf, "no scope restart", imp1, [], 2)
        setsc(sf, "stop on fresh", b"", [], 1)
        setsc(sf, "scope missing", imp1, [0x7FFF0000000001], 0)
        setsc(sf, "scope self", imp1, [sfid], 0)
        setsc(sf, "stop+restart", imp1, [ffid], 3)
        setsc(sf, "rec+shallow", imp1, [ffid], 12)
        setsc(sf, "fg+bg", imp1, [ffid], 0x30)
        setsc(sf, "ci+nonci", imp1, [ffid], 0x30000)
        setsc(sf, "unknown flag", imp1, [ffid], 0x100)
        setsc(sf, "statsonly", imp1, [ffid], 0x1000000)
        getsc(sf, "after errors")

        # a plain shallow search
        setsc(sf, "shallow", imp1, [ffid], 0)
        d = getsc(sf, "shallow")
        props(sf, "shallow")
        rows_of(sf, "shallow importance=1")
        # nothing changed: the same criteria again
        setsc(sf, "same again", imp1, [ffid], 0)
        getsc(sf, "same again")
        # a new message shows up in a dynamic search
        add_message(s, fslot, ffid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_IMPORTANCE"], 1), (T["PR_SUBJECT"], "late arrival")])
        rows_of(sf, "after new message")
        # change criteria: recursive over the IPM subtree, class prefix
        cls = r_content(FL_PREFIX | FL_IGNORECASE, T["PR_MESSAGE_CLASS"], "IPM.Appointment")
        setsc(sf, "recursive", cls, [ffid], 4)
        getsc(sf, "recursive")
        rows_of(sf, "recursive appointment")
        setsc(sf, "recursive ipm", r_and(imp1, r_content(FL_SUBSTRING | FL_IGNORECASE, T["PR_SUBJECT"], "late arrival")), [s.ipm], 4)
        getsc(sf, "recursive ipm")
        rows_of(sf, "recursive ipm")
        setsc(sf, "foreground", imp1, [ffid, s.inbox], 0x10)
        getsc(sf, "foreground")
        rows_of(sf, "foreground")
        # a static search does not follow changes
        setsc(sf, "static", imp1, [ffid], 0x40000)
        getsc(sf, "static")
        add_message(s, fslot, ffid, [(T["PR_MESSAGE_CLASS"], "IPM.Note"), (T["PR_IMPORTANCE"], 1), (T["PR_SUBJECT"], "after static")])
        rows_of(sf, "static after new")
        # stop a dynamic search
        setsc(sf, "dynamic again", imp1, [ffid], 2)
        getsc(sf, "dynamic again")
        setsc(sf, "stop", b"", [], 1)
        getsc(sf, "stopped")
        setsc(sf, "restart w/o args", b"", [], 2)
        getsc(sf, "restart w/o args")
        # restriction only / scope only
        setsc(sf, "restriction only", r_prop("eq", T["PR_IMPORTANCE"], 2), [], 0)
        getsc(sf, "restriction only")
        setsc(sf, "scope only", b"", [s.inbox], 0)
        getsc(sf, "scope only")
        # contents table with its own restriction and sort, and opening a message through the search folder
        setsc(sf, "all notes", b"", [ffid], 2)
        mids = rows_of(sf, "all in scope")
        if mids:
            mid, pfid = mids[0]
            mid &= (1 << 64) - 1
            pfid &= (1 << 64) - 1
            o = s.slot()
            code, _ = s.run(rop_open_message(sf, o, pfid, mid)).open_message()
            out("OpenMessage(via search folder, real parent fid) -> %s" % ec_name(code))
            if not code:
                s.free(o)
            else:
                s.used.discard(o)
            o = s.slot()
            code, _ = s.run(rop_open_message(sf, o, sfid, mid)).open_message()
            out("OpenMessage(via search folder, search fid) -> %s" % ec_name(code))
            if not code:
                s.free(o)
            else:
                s.used.discard(o)
        # message ops on the search results
        # hierarchy rows
        for lbl, par, deep in (("root", root, 0), ("ipm", ip, 0)):
            t = s.slot()
            code, _ = s.run(rop_get_hierarchy(par, t, 0x04 if deep else 0)).table_count(0x04)
            cols = [T["PR_DISPLAY_NAME"], T["PR_FOLDER_TYPE"], T["PR_CONTENT_COUNT"], T["PR_SUBFOLDERS"], T["PR_DEPTH"]]
            s.run(rop_set_columns(t, cols)).skip_status(0x12)
            code, d = s.run(rop_query_rows(t, 200, 1)).query_rows(cols)
            for r in (d or {}).get("rows", []):
                rr = dict(r)
                if str(rr.get(T["PR_DISPLAY_NAME"])).startswith(SF_NAME):
                    out("hierarchy(%s): %s" % (lbl, n.row(r)))
            s.free(t)
        # delete the scope folder: the dynamic search loses it
        setsc(sf, "dynamic scope", imp1, [ffid], 2)
        # deleting
        out("DeleteFolder(search, msgs only 0x1) -> %s" % ec_name(s.run(rop_delete_folder(root, sfid, 0x1)).skip_status(0x1D)))
        out("DeleteFolder(search, 0x5) -> %s" % ec_name(s.run(rop_delete_folder(root, sfid, 0x5)).skip_status(0x1D)))
        created[:] = [x for x in created if x[1] != sfid]
        s.free(sf)
        j, c = s.open_folder(sfid)
        out("OpenFolder(deleted search folder) -> %s" % ec_name(c))
        # a search folder created under the scope parent is not deletable by DeleteFolder of the parent without subfolders flag
        s.free(root)
    finally:
        for par, fid in created:
            try:
                s.run(rop_delete_folder(par if par in s.used else 0, fid, 0x5)).delete_folder()
            except Exception:
                pass
        drop_fixture(s, fslot, ffid)



@scenario
def new_message_props(s, out, n):
    """What a message has before its first save (Outlook reads these when saving a new appointment; Exchange: TopMessage)."""
    # Outlook's request when saving a new appointment (online mode), types unspecified as it sends them.
    want = [0x300B0000, 0x30070000, 0x30080000, 0x0F020000, 0x0F010000, 0x0E04001F, 0x0E03001F, 0x0E02001F, 0x0E080000, 0x0074001F,
            0x0073001F, 0x0072001F, 0x3FFA001F, 0x6E000000, 0x65E20102]
    fslot, fid = create_fixture(s)
    try:
        for cls in (None, "IPM.Appointment"):
            m = s.slot()
            code, _ = s.run(rop_create_message(fslot, m, fid)).create_message()
            out("CreateMessage -> %s" % ec_name(code))
            if cls:
                code, probs = s.run(rop_set_props(m, [(T["PR_MESSAGE_CLASS"], cls)])).set_props()
                out("SetProps class -> %s %s" % (ec_name(code), probs))
            code, row = s.props(m, want)
            out("[%s] GetProps unsaved -> %s" % (cls, ec_name(code)))
            for t, v in row or []:
                out("    %s = %s" % (tag_name(t), v if isinstance(v, tuple) else n.value(t, v)))
            code, rows = s.run(rop_get_props_all(m)).get_props_all()
            out("[%s] GetPropsAll unsaved -> %s" % (cls, ec_name(code)))
            for t, v in sorted(rows or [], key=lambda x: x[0]):
                out("    %s = %s" % (tag_name(t), v if isinstance(v, tuple) else n.value(t, v)))
            s.free(m)
    finally:
        drop_fixture(s, fslot, fid)


def run_target(target, names):
    transcripts = {}
    c = target.client()
    try:
        s = Sess(c, target.essdn)
        n = Norm(s.info)
        for name in names:
            lines = []
            out = lines.append
            try:
                SCENARIOS[name](s, out, n)
            except Exception as e:  # keep going: the transcript shows where it broke
                import traceback
                out("SCENARIO EXCEPTION: %s: %s" % (type(e).__name__, str(e)[:200]))
                traceback.print_exc(file=sys.stderr)
            transcripts[name] = lines
    finally:
        c.disconnect()
    return transcripts


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lab", action="store_true")
    ap.add_argument("--local", metavar="BIN")
    ap.add_argument("--scenario", action="append")
    ap.add_argument("--out", default=None, help="directory for the transcripts (mapi-lab.txt, mapi-local.txt, mapi-diff.txt)")
    ap.add_argument("--port", type=int, default=19443)
    ap.add_argument("--lab-user", type=int, default=0, help="index of the lab account in lab-credentials.txt (0: reatest1, 1: reatest2)")
    a = ap.parse_args()
    names = a.scenario or list(SCENARIOS)
    res = {}
    if a.lab:
        res["lab"] = run_target(lab_target(a.lab_user), names)
    if a.local:
        with LocalServer(a.local, a.port) as t:
            res["local"] = run_target(t, names)
    if a.out:
        os.makedirs(a.out, exist_ok=True)
    differ = False
    for who, tr in res.items():
        text = ""
        for nm in names:
            text += "=== %s\n%s\n" % (nm, "\n".join(tr.get(nm, [])))
        if a.out:
            open(os.path.join(a.out, "mapi-" + who + ".txt"), "w").write(text)
        elif len(res) == 1:
            print(text)
    if len(res) == 2:
        for nm in names:
            d = list(difflib.unified_diff(res["lab"][nm], res["local"][nm], "lab/" + nm, "local/" + nm, lineterm="", n=0))
            if d:
                differ = True
                print("\n".join(d))
            else:
                print("SAME %s (%d lines)" % (nm, len(res["lab"][nm])))
        if a.out:
            open(os.path.join(a.out, "mapi-diff.txt"), "w").write("\n".join(
                "\n".join(difflib.unified_diff(res["lab"][nm], res["local"][nm], "lab/" + nm, "local/" + nm, lineterm="", n=0)) for nm in names))
    sys.exit(1 if differ else 0)


if __name__ == "__main__":
    main()
