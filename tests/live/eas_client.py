#!/usr/bin/env python3
"""Scripted ActiveSync conformance client: run one phone-like scenario against a server, dump every decoded
request and response as XML, and diff two runs (lab Exchange SE vs exmail) with volatile values masked.

    # run (password file: either the bare password, or lines "address<TAB>password")
    tests/e2e/.venv/bin/python tests/live/eas_client.py run --base https://192.0.2.104 --user reatest1@contoso.com \\
        --password-file analysis/raw/lab-credentials.txt --out $SCRATCH/lab
    tests/e2e/.venv/bin/python tests/live/eas_client.py run --base https://198.51.100.19 --host exmail.example.com \\
        --user exmailtest2@example.com --password-file analysis/raw/exmailtest2-password.txt --out $SCRATCH/exmail
    # compare
    tests/e2e/.venv/bin/python tests/live/eas_client.py diff $SCRATCH/lab $SCRATCH/exmail

Scenario (one new device id per run): OPTIONS, Provision phase 1 + acknowledgement, FolderSync from key 0,
Sync Inbox (key 0, then GetChanges with a body preference), ItemOperations Fetch of the first item, SendMail to the
account itself, Ping on the Inbox started *before* the delivery (the Ping must answer status 2 with the Inbox
listed while it waits), Sync again for the new item, SmartReply to it, MoveItems of the new item to Deleted Items,
and clean-up (the messages the run created are deleted again).  The files are NN-name.req.xml / .resp.xml
(+ .meta with status and headers).  They hold mailbox content: keep the output directory out of git.
WBXML codec: tests/live/eas_wbxml.py (tag tables from analysis/schemas/activesync/wbxml-codepages.tsv, which
mirrors crates/ex-wbxml).  Passwords are never printed or written.
"""
import argparse
import difflib
import os
import re
import sys
import threading
import time
import warnings

import requests

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from eas_wbxml import E, El, decode, encode  # noqa: E402

warnings.filterwarnings("ignore")
PATH = "/Microsoft-Server-ActiveSync"
WBXML = "application/vnd.ms-sync.wbxml"
RUN = "%05d" % int(time.time() % 100000)

# Values that differ per run or per server (ids, keys, times) are masked in the diff.
MASK = {"SyncKey", "PolicyKey", "ServerId", "CollectionId", "Id", "ParentId", "SrcMsgId", "DstMsgId", "SrcFldId",
        "DstFldId", "DateReceived", "ConversationId", "ConversationIndex", "InstanceId", "LongId", "Estimate",
        "MessageId", "Mime", "Data", "EstimatedDataSize", "Size", "ClientId", "InternetCPID", "Folder", "To", "From", "DisplayTo", "Cc", "ReplyTo"}
HDR_KEEP = ("ms-server-activesync", "ms-asprotocolversions", "ms-asprotocolcommands", "ms-asprotocolversion",
            "allow", "public", "content-type", "x-ms-policykey")


class Client:
    def __init__(self, base, user, password, host=None, ver="14.1", device=None, dtype="iPhone"):
        self.url = base.rstrip("/") + PATH
        self.user, self.password, self.ver = user, password, ver
        self.device = device or f"EASCL{RUN}"
        self.dtype = dtype
        self.host = host
        self.policy = None
        self.s = requests.Session()
        self.s.verify = False
        self.log = []

    def _headers(self, extra=None):
        h = {"User-Agent": "Apple-iPhone/1805.2", "MS-ASProtocolVersion": self.ver}
        if self.host:
            h["Host"] = self.host
        if self.policy:
            h["X-MS-PolicyKey"] = self.policy
        h.update(extra or {})
        return h

    def options(self):
        h = self._headers()
        h.pop("MS-ASProtocolVersion")
        r = self.s.options(self.url, headers=h, auth=(self.user, self.password), timeout=60)
        self.log.append(("OPTIONS", None, r))
        return r

    def mail(self, name, client_id, mime, source=None, tag=None):
        """SendMail / SmartReply / SmartForward.  Before 14.0 the message is the raw body of the request
        (message/rfc822, `SaveInSent=T`, the source in the query); from 14.0 on it is a WBXML document."""
        if float(self.ver) >= 14.0:
            kids = [E("ClientId", client_id), E("SaveInSentItems")]
            if source:
                kids.append(E("Source", E("FolderId", source[0]), E("ItemId", source[1])))
            kids.append(E("Mime", mime))
            return self.cmd(name, E("ComposeMail:" + name, *kids), tag=tag)
        q = f"?Cmd={name}&User={self.user}&DeviceId={self.device}&DeviceType={self.dtype}&SaveInSent=T"
        if source:
            q += f"&CollectionId={source[0]}&ItemId={source[1]}"
        r = self.s.post(self.url + q, data=mime, headers=self._headers({"Content-Type": "message/rfc822"}),
                        auth=(self.user, self.password), timeout=90)
        self.log.append((tag or name, None, r))
        return r

    def cmd(self, name, body=None, timeout=90, tag=None):
        q = f"?Cmd={name}&User={self.user}&DeviceId={self.device}&DeviceType={self.dtype}"
        h = self._headers({"Content-Type": WBXML} if body is not None else None)
        r = self.s.post(self.url + q, data=encode(body) if body is not None else None, headers=h,
                        auth=(self.user, self.password), timeout=timeout)
        self.log.append((tag or name, body, r))
        return r


def doc(r):
    return decode(r.content) if r.content and WBXML in r.headers.get("Content-Type", "") else None


def render(el, indent=0, out=None):
    out = [] if out is None else out
    pad = "  " * indent
    kids = [c for c in el.children if isinstance(c, El)]
    t = el.text
    if isinstance(t, bytes):
        t = t.decode("utf-8", "replace")
    if not kids:
        if t in (None, ""):
            out.append(f"{pad}<{el.name}/>")
        else:
            out.append(f"{pad}<{el.name}>{t}</{el.name}>")
    else:
        out.append(f"{pad}<{el.name}>")
        for k in kids:
            render(k, indent + 1, out)
        out.append(f"{pad}</{el.name}>")
    return out


def save(c, outdir):
    os.makedirs(outdir, exist_ok=True)
    for i, (name, body, r) in enumerate(c.log, 1):
        base = os.path.join(outdir, f"{i:02d}-{name}")
        if body is not None:
            open(base + ".req.xml", "w").write("\n".join(render(body)) + "\n")
        d = doc(r) if r.request.method != "OPTIONS" else None
        if d is not None:
            open(base + ".resp.xml", "w").write("\n".join(render(d)) + "\n")
        meta = [f"{r.request.method} -> {r.status_code}"]
        meta += [f"{k.lower()}: {v}" for k, v in sorted(r.headers.items()) if k.lower() in HDR_KEEP]
        if d is None and r.content and r.request.method != "OPTIONS":
            meta.append(f"body: {len(r.content)} bytes {r.content[:200]!r}")
        open(base + ".meta", "w").write("\n".join(meta) + "\n")


def read_password(path, user):
    lines = [x.rstrip("\r\n") for x in open(path, encoding="utf-8") if x.strip()]
    for x in lines:
        p = x.split("\t")
        if len(p) >= 2 and p[0].lower() == user.lower():
            return p[1]
    if len(lines) == 1 and "\t" not in lines[0]:
        return lines[0]
    raise SystemExit("no password for the user in the password file")


def adds(col, token=None):
    cmds = col.find("Commands")
    for ad in (cmds.find_all("Add") if cmds is not None else []):
        subj = (ad.find("ApplicationData").get("Subject") or "") if ad.find("ApplicationData") is not None else ""
        if token is None or token in subj:
            yield ad.get("ServerId")


def cleanup(c, folders, bp, token):
    """Deletes the messages with `token` in the subject from Inbox, Deleted Items and Sent Items."""
    def sync(k, extra, cid, tag):
        col = E("AirSync:Collection", E("SyncKey", k), E("CollectionId", cid), *extra)
        return c.cmd("Sync", E("AirSync:Sync", E("Collections", col)), tag=tag)

    def colof(r):
        d = doc(r)
        return (d.find("Collections").find("Collection") if d is not None else None) or E("AirSync:Collection", E("SyncKey", "?"))

    for name in ("Inbox", "Sent Items", "Deleted Items"):  # deletes move items to Deleted Items: it goes last
        cid = folders[name]
        k = colof(sync("0", (), cid, "CleanInit")).get("SyncKey")
        dels = []
        for _ in range(50):
            col = colof(sync(k, (E("GetChanges"), E("WindowSize", "100"), E("Options", bp)), cid, "CleanList"))
            k = col.get("SyncKey")
            dels += list(adds(col, token))
            if col.find("MoreAvailable") is None:
                break
        if dels:
            sync(k, (E("Commands", *[E("Delete", E("ServerId", s)) for s in dels]),), cid, "CleanDelete")


def run(a):
    c = Client(a.base, a.user, read_password(a.password_file, a.user), a.host, a.ver)
    token = f"easclient-{RUN}"

    def status(r):
        d = doc(r)
        return d.get("Status") if d is not None else r.status_code

    try:
        c.options()
        pol = lambda *x: E("Provision:Policies", E("Provision:Policy", E("Provision:PolicyType", "MS-EAS-Provisioning-WBXML"), *x))  # noqa: E731
        r = c.cmd("Provision", E("Provision:Provision", E("Settings:DeviceInformation", E("Settings:Set", E("Settings:Model", "EASClient"),
                                                                                        E("Settings:OS", "TestOS"))), pol()), tag="Provision1")
        d = doc(r)
        key = d.find("Policies").find("Policy").get("PolicyKey") if d is not None and d.find("Policies") is not None else None
        if key:
            r = c.cmd("Provision", E("Provision:Provision", pol(E("Provision:PolicyKey", key), E("Provision:Status", "1"))), tag="Provision2")
            d = doc(r)
            c.policy = d.find("Policies").find("Policy").get("PolicyKey") if d is not None else key
        r = c.cmd("FolderSync", E("FolderHierarchy:FolderSync", E("SyncKey", "0")))
        folders = {x.get("DisplayName"): x.get("ServerId") for x in doc(r).find("Changes").find_all("Add")}
        inbox, deleted = folders["Inbox"], folders["Deleted Items"]

        def sync(k, extra=(), cid=None, tag="Sync"):
            col = E("AirSync:Collection", E("SyncKey", k), E("CollectionId", cid or inbox), *extra)
            return c.cmd("Sync", E("AirSync:Sync", E("Collections", col)), tag=tag)

        def colof(r):
            d = doc(r)  # an empty answer means: nothing changed
            return (d.find("Collections").find("Collection") if d is not None else None) or E("AirSync:Collection", E("SyncKey", "?"))

        bp = E("AirSyncBase:BodyPreference", E("AirSyncBase:Type", str(a.body_type)), E("AirSyncBase:TruncationSize", "4096"))
        opt = E("Options", E("FilterType", str(a.filter)), E("Class", "Email"), bp) if a.filter else E("Options", bp)
        gc = (E("DeletesAsMoves"), E("GetChanges"), E("WindowSize", "20"), opt)
        key = colof(sync("0", tag="SyncInboxInit")).get("SyncKey")
        first = None
        for _ in range(20):  # drain the initial download
            col = colof(sync(key, gc, tag="SyncInboxItems"))
            key = col.get("SyncKey")
            first = first or next(adds(col), None)
            if col.find("MoreAvailable") is None:
                break
        if first:
            c.cmd("ItemOperations", E("ItemOperations:ItemOperations", E("ItemOperations:Fetch", E("ItemOperations:Store", "Mailbox"),
                  E("AirSync:CollectionId", inbox), E("AirSync:ServerId", first), E("ItemOperations:Options", bp))), tag="ItemOpsFetch")

        # Ping first (it waits), the delivery follows 4 s later
        head = f"From: {a.user}\r\nTo: {a.user}\r\nSubject: {token}\r\nMessage-ID: <{token}@easclient.invalid>\r\nMIME-Version: 1.0\r\n"
        if a.multipart:  # what a phone or webmail sends: text and HTML alternatives, with umlauts
            mime = (head + 'Content-Type: multipart/alternative; boundary="b1"\r\n\r\n--b1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n'
                    "sent by tests/live/eas_client.py: Gr\u00fc\u00dfe\r\n--b1\r\nContent-Type: text/html; charset=utf-8\r\n\r\n"
                    "<html><body><p>sent by <b>eas_client</b>: Gr\u00fc\u00dfe</p></body></html>\r\n--b1--\r\n").encode()
        else:
            mime = (head + "Content-Type: text/plain; charset=utf-8\r\n\r\nsent by tests/live/eas_client.py\r\n").encode()
        res = {"t0": time.time()}

        def pinger():
            if a.push == "ping":
                res["r"] = c.cmd("Ping", E("Ping:Ping", E("HeartbeatInterval", str(a.heartbeat)),
                                           E("Folders", E("Ping:Folder", E("Id", inbox), E("Class", "Email")))), timeout=a.heartbeat + 30)
            else:  # Sync with Wait (minutes): the answer carries the new item itself
                col = E("AirSync:Collection", E("SyncKey", key), E("CollectionId", inbox), *gc)
                res["r"] = c.cmd("Sync", E("AirSync:Sync", E("Collections", col), E("Wait", str(max(1, a.heartbeat // 60)))),
                                 timeout=a.heartbeat + 60, tag="SyncWait")
                res["sync"] = doc(res["r"])
            res["t"] = time.time() - res["t0"]
        th = threading.Thread(target=pinger)
        th.start()
        time.sleep(4)
        if a.deliver == "smtp":
            import smtplib
            with smtplib.SMTP(a.smtp_host or a.base.split("//")[1].split(":")[0], 25, timeout=30) as m:
                m.sendmail("outside@example.invalid", [a.user], mime)
        else:
            c.mail("SendMail", "s" + RUN, mime)
        th.join()
        print(f"{a.push} answered after {res['t']:.1f} s with status {status(res['r'])} (Ping: 2 = changes, 1 = heartbeat expired)")
        if a.push == "sync":
            col = res["sync"].find("Collections").find("Collection")
            key = col.get("SyncKey")
            print("new item in the Sync Wait answer:", "yes" if next(adds(col, token), None) else "NO")
            res["syncwait"] = key
        col = colof(sync(key, gc, tag="SyncAfterPing"))
        key = col.get("SyncKey")
        new = next(adds(col, token), None)
        print("new item in the Sync right after the Ping:", "yes" if new else "NO")
        if not new:  # a late delivery is a different finding from a missing one
            time.sleep(3)
            col = colof(sync(key, gc, tag="SyncRetry"))
            key = col.get("SyncKey")
            new = next(adds(col, token), None)
            print("new item in the retry:", "yes" if new else "NO")
        if new:
            c.mail("SmartReply", "r" + RUN, (f"From: {a.user}\r\nTo: {a.user}\r\nSubject: RE: {token}\r\n"
                                             "Content-Type: text/plain\r\n\r\nreply text\r\n").encode(), source=(inbox, new))
            c.cmd("MoveItems", E("Move:MoveItems", E("Move:Move", E("SrcMsgId", new), E("SrcFldId", inbox), E("DstFldId", deleted))))
            sync(key, gc, tag="SyncAfterMove")
        cleanup(c, folders, bp, token)
    finally:
        save(c, a.out)
        print("written to", a.out)


def session(a):
    """OPTIONS, Provision (two phases), FolderSync from 0: returns (client, {display name: ServerId})."""
    c = Client(a.base, a.user, read_password(a.password_file, a.user), a.host, a.ver)
    c.options()
    pol = lambda *x: E("Provision:Policies", E("Provision:Policy", E("Provision:PolicyType", "MS-EAS-Provisioning-WBXML"), *x))  # noqa: E731
    r = c.cmd("Provision", E("Provision:Provision", E("Settings:DeviceInformation", E("Settings:Set", E("Settings:Model", "EASClient"),
                                                                                    E("Settings:OS", "TestOS"))), pol()), tag="Provision1")
    d = doc(r)
    key = d.find("Policies").find("Policy").get("PolicyKey") if d is not None and d.find("Policies") is not None else None
    if key:
        r = c.cmd("Provision", E("Provision:Provision", pol(E("Provision:PolicyKey", key), E("Provision:Status", "1"))), tag="Provision2")
        d = doc(r)
        c.policy = d.find("Policies").find("Policy").get("PolicyKey") if d is not None else key
    r = c.cmd("FolderSync", E("FolderHierarchy:FolderSync", E("SyncKey", "0")))
    folders = {x.get("DisplayName"): x.get("ServerId") for x in doc(r).find("Changes").find_all("Add")}
    return c, folders


# Messages with every kind of body the text/HTML converters have to handle (name, MIME body lines).
BODY_CASES = [
    ("text-misc", "text/plain; charset=utf-8",
     "a  b\r\n  indented\r\n\ttab\r\n> quoted\r\n>> deeper\r\nlast & <x> \"q\" \u00e9 end \r\n"
     "http://example.com/path www.example.com me@example.com\r\n\r\n\r\nafter blank\r\n"),
    ("text-noeol", "text/plain; charset=utf-8", "no newline at the end"),
    ("html-simple", "text/html; charset=utf-8",
     "<html><body><p>one</p><p>two <a href=\"http://x.example/\">link</a><br>line</p><div>d</div>"
     "<ul><li>a</li><li>b</li></ul><table><tr><td>c</td></tr></table></body></html>"),
    ("html-fragment", "text/html; charset=utf-8", "<p>fragment</p>\r\nplain tail"),
    ("text-long", "text/plain; charset=utf-8",
     ("lorem ipsum dolor sit amet " * 8) + "\r\n" + "x" * 150 + "\r\n(http://a.example/x) <http://a.example/y> http://a.example/z. ftp://f.example/file mailto:a@b.example\r\n"),
    ("html-rich", "text/html; charset=utf-8",
     "<html><body><h1>Head</h1><ol><li>one<ul><li>nested</li></ul></li><li>two</li></ol><pre>pre  text\r\n  indented</pre>"
     "<blockquote>quoted</blockquote><hr><table><tr><td>c1</td><td>c2</td></tr><tr><td>c3</td><td>c4</td></tr></table>"
     "<a href=\"http://same.example/\">http://same.example/</a> <a href=\"mailto:m@x.example\">mail</a> <a name=\"top\">anchor</a>"
     "<img src=\"cid:a1\" alt=\"alt text\" width=\"100\" height=\"50\"> &nbsp;&nbsp;x&amp;y&lt;z&gt; <b>bold</b> <i>it</i><br/>end</body></html>"),
    ("html-long", "text/html; charset=utf-8",
     "<html><body><div><span style=\"font-family:Arial\"><font face=\"Calibri\" size=\"3\">" + "word " * 40 + "</font></span></div>"
     "<div style=\"margin:0;mso-line-height-rule:exactly\"><p class=\"MsoNormal\">ms para</p><p class=\"MsoNormal\">second</p></div></body></html>"),
    ("html-full", "text/html; charset=utf-8",
     "<!DOCTYPE html>\r\n<html>\r\n<head>\r\n<title>T</title>\r\n<meta charset=\"us-ascii\">\r\n<style>p {color:red}</style>\r\n"
     "<script>alert(1)</script>\r\n</head>\r\n<body bgcolor=\"red\">\r\n<!-- c -->\r\n"
     "<p style=\"color:red;mso-x:1\" class=\"c\" onclick=\"x()\">styled</p> text with  spaces\r\n and newline <img src=\"http://x/y.png\">\r\n"
     "</body>\r\n</html>\r\n"),
]


def bodies_cmd(a):
    """Sends BODY_CASES to the account itself and syncs the Inbox with a text, an HTML and a MIME body preference."""
    c, folders = session(a)
    inbox = folders["Inbox"]
    token = f"easclient-{RUN}"
    try:
        import json
        os.makedirs(a.out, exist_ok=True)
        json.dump([{"name": n, "ctype": t, "body": b} for n, t, b in BODY_CASES], open(os.path.join(a.out, "cases.json"), "w"))
        for name, ctype, body in BODY_CASES:
            mime = (f"From: {a.user}\r\nTo: {a.user}\r\nSubject: {token} {name}\r\nMessage-ID: <{token}-{name}@easclient.invalid>\r\n"
                    f"MIME-Version: 1.0\r\nContent-Type: {ctype}\r\n\r\n{body}").encode()
            c.mail("SendMail", name + RUN, mime, tag="SendMail-" + name)
        time.sleep(4)
        for label, prefs in (("text", [(1, None)]), ("html", [(2, None)]), ("html-trunc", [(2, 100)]), ("text-trunc", [(1, 10)]),
                             ("mime-nosupport", [(4, None)]), ("html-then-text", [(2, None), (1, None)]), ("text-then-html", [(1, None), (2, None)]),
                             ("preview", [(2, None)])):
            bps = [E("AirSyncBase:BodyPreference", E("AirSyncBase:Type", str(t)), *([E("AirSyncBase:TruncationSize", str(n))] if n else []),
                    *([E("AirSyncBase:Preview", "50")] if label == "preview" else [])) for t, n in prefs]
            opts = E("Options", *bps)
            k = "0"
            col = E("AirSync:Collection", E("SyncKey", k), E("CollectionId", inbox))
            r = c.cmd("Sync", E("AirSync:Sync", E("Collections", col)), tag="Init-" + label)
            k = doc(r).find("Collections").find("Collection").get("SyncKey")
            for _ in range(20):
                col = E("AirSync:Collection", E("SyncKey", k), E("CollectionId", inbox), E("GetChanges"), E("WindowSize", "50"), opts)
                r = c.cmd("Sync", E("AirSync:Sync", E("Collections", col)), tag="Sync-" + label)
                cc = doc(r).find("Collections").find("Collection")
                k = cc.get("SyncKey")
                if cc.find("MoreAvailable") is None:
                    break
        cleanup(c, folders, E("AirSyncBase:BodyPreference", E("AirSyncBase:Type", "1"), E("AirSyncBase:TruncationSize", "10")), token)
    finally:
        save(c, a.out)
        print("written to", a.out)


def pim_cmd(a):
    """Phone-like use beyond mail: calendar (create, change, MeetingResponse), contacts, flags and read state, GetItemEstimate,
    Search (GAL and mailbox), ItemOperations Fetch of an attachment, FolderCreate/Update/Delete.  Everything created is deleted again."""
    import base64
    import smtplib
    c, folders = session(a)
    token = f"easclient-{RUN}"
    inbox, cal, con = folders["Inbox"], folders["Calendar"], folders["Contacts"]
    made = {cal: [], con: []}  # ServerIds to delete at the end
    org_ids = []
    fkey = {}
    me = a.user
    tz = base64.b64encode(bytes(172)).decode()
    bp = E("AirSyncBase:BodyPreference", E("AirSyncBase:Type", "1"), E("AirSyncBase:TruncationSize", "4096"))
    # 16.0 and later: the location is AirSyncBase:Location
    loc = (lambda v: E("AirSyncBase:Location", E("AirSyncBase:DisplayName", v))) if float(a.ver) >= 16 else (lambda v: E("Calendar:Location", v))  # noqa: E731

    def ssync(cid, key, cmds=None, cls="Email", get=True, tag="Sync", extra=(), cl=None):
        cl = cl or c
        col = E("AirSync:Collection", E("SyncKey", key), E("CollectionId", cid))
        if key != "0":
            if get:
                col.children += [E("GetChanges"), E("WindowSize", "50")]
            col.children.append(E("Options", E("Class", cls), bp)) if get else None
            if cmds:
                col.children.append(E("Commands", *cmds))
        r = cl.cmd("Sync", E("AirSync:Sync", E("Collections", col), *extra), tag=tag)
        d = doc(r)
        cc = d.find("Collections").find("Collection") if d is not None and d.find("Collections") is not None else None
        return (cc.get("SyncKey") if cc is not None else key), cc

    def drain(cid, key, cls, tag, cl=None):
        items = []
        for _ in range(20):
            key, cc = ssync(cid, key, cls=cls, tag=tag, cl=cl)
            if cc is None:
                break
            cmds = cc.find("Commands")
            items += [x for x in (cmds.children if cmds is not None else []) if isinstance(x, El)]
            if cc.find("MoreAvailable") is None:
                break
        return key, items

    def sid_of(cc, ctag, client_id):
        resp = cc.find("Responses") if cc is not None else None
        for x in (resp.children if resp is not None else []):
            if isinstance(x, El) and x.tag == ctag and x.get("ClientId") == client_id:
                return x.get("ServerId")

    def step(name, fn):
        try:
            return fn()
        except Exception as e:  # keep going: one failing step must not leave items behind
            print(f"step {name} failed: {type(e).__name__}: {e}")

    try:
        # ---------------------------------------------------------------- folders
        def folders_step():
            r = c.cmd("FolderSync", E("FolderHierarchy:FolderSync", E("SyncKey", "0")), tag="FolderSync0")
            key = doc(r).get("SyncKey")
            r = c.cmd("FolderCreate", E("FolderHierarchy:FolderCreate", E("SyncKey", key), E("ParentId", "0"), E("DisplayName", token + " dir"), E("Type", "12")))
            d = doc(r)
            key, fid = d.get("SyncKey"), d.get("ServerId")
            r = c.cmd("FolderSync", E("FolderHierarchy:FolderSync", E("SyncKey", key)), tag="FolderSyncAfterCreate")
            key = doc(r).get("SyncKey")
            r = c.cmd("FolderUpdate", E("FolderHierarchy:FolderUpdate", E("SyncKey", key), E("ServerId", fid), E("ParentId", "0"), E("DisplayName", token + " dir2")))
            key = doc(r).get("SyncKey")
            r = c.cmd("FolderCreate", E("FolderHierarchy:FolderCreate", E("SyncKey", key), E("ParentId", "0"), E("DisplayName", token + " dir2"), E("Type", "12")), tag="FolderCreateDup")
            r = c.cmd("FolderDelete", E("FolderHierarchy:FolderDelete", E("SyncKey", doc(r).get("SyncKey") or key), E("ServerId", fid)))
            key = doc(r).get("SyncKey") or key
            c.cmd("FolderDelete", E("FolderHierarchy:FolderDelete", E("SyncKey", key), E("ServerId", fid)), tag="FolderDeleteAgain")
            # a Sync after a hierarchy change needs the device to have seen it (status 12 otherwise)
            r = c.cmd("FolderSync", E("FolderHierarchy:FolderSync", E("SyncKey", key)), tag="FolderSyncAfterDelete")
        step("folders", folders_step)

        # ---------------------------------------------------------------- contacts
        def contacts_step():
            key, _ = ssync(con, "0", tag="ContactsInit")
            add = E("AirSync:Add", E("ClientId", "ct" + RUN), E("ApplicationData",
                    E("Contacts:FileAs", token + " Contact"), E("Contacts:FirstName", "Eas"), E("Contacts:LastName", "Client " + RUN),
                    E("Contacts:Email1Address", "eas.client@example.invalid"), E("Contacts:MobilePhoneNumber", "+1 555 0100"),
                    E("Contacts:CompanyName", "Example Co"), E("AirSyncBase:Body", E("AirSyncBase:Type", "1"), E("AirSyncBase:Data", "contact note"))))
            key, cc = ssync(con, key, [add], cls="Contacts", tag="ContactsAdd")
            sid = sid_of(cc, "Add", "ct" + RUN)
            if sid:
                made[con].append(sid)
            key, _ = drain(con, key, "Contacts", "ContactsList")
            if sid:
                chg = E("AirSync:Change", E("ServerId", sid), E("ApplicationData", E("Contacts:JobTitle", "Tester"), E("Contacts:BusinessPhoneNumber", "+1 555 0101")))
                key, cc = ssync(con, key, [chg], cls="Contacts", tag="ContactsChange")
                key, _ = drain(con, key, "Contacts", "ContactsList2")
        step("contacts", contacts_step)

        # ---------------------------------------------------------------- calendar
        def calendar_step():
            key, _ = ssync(cal, "0", tag="CalendarInit")
            t0, t1 = "20261231T100000Z", "20261231T110000Z"
            add = E("AirSync:Add", E("ClientId", "ev" + RUN), E("ApplicationData", E("Calendar:TimeZone", tz), E("Calendar:AllDayEvent", "0"),
                    E("Calendar:BusyStatus", "2"), E("Calendar:DtStamp", "20261201T000000Z"), E("Calendar:EndTime", t1), loc("Room 1"),
                    E("Calendar:Reminder", "15"), E("Calendar:Sensitivity", "0"), E("Calendar:Subject", token + " event"), E("Calendar:StartTime", t0),
                    E("Calendar:UID", f"{token}-uid@easclient.invalid"), E("Calendar:MeetingStatus", "0"),
                    E("AirSyncBase:Body", E("AirSyncBase:Type", "1"), E("AirSyncBase:Data", "event body"))))
            key, cc = ssync(cal, key, [add], cls="Calendar", tag="CalendarAdd")
            sid = sid_of(cc, "Add", "ev" + RUN)
            if sid:
                made[cal].append(sid)
            key, _ = drain(cal, key, "Calendar", "CalendarList")
            if sid:
                chg = E("AirSync:Change", E("ServerId", sid), E("ApplicationData", E("Calendar:Subject", token + " event changed"), loc("Room 2"),
                        E("Calendar:Reminder", "30"), E("Calendar:EndTime", "20261231T113000Z")))
                key, cc = ssync(cal, key, [chg], cls="Calendar", tag="CalendarChange")
                key, _ = drain(cal, key, "Calendar", "CalendarList2")
            # a meeting request arrives; accept it.  The lab has a second account that organises one (what a phone does);
            # exmail has only one test account, so the request comes in over SMTP from outside.
            mime = None
            org = None
            if a.organizer_user:
                import cal_lab
                org = cal_lab.Lab(a.organizer_user.split("@")[0])
            else:
                ics = ("BEGIN:VCALENDAR\r\nPRODID:-//easclient//EN\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n"
                       f"UID:{token}-meet@easclient.invalid\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20270105T100000Z\r\nDTEND:20270105T110000Z\r\n"
                       f"SUMMARY:{token} meeting\r\nLOCATION:Room 9\r\nSEQUENCE:0\r\nORGANIZER;CN=Organizer:mailto:organizer@example.com\r\n"
                       f"ATTENDEE;CN=Me;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{me}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")
                mime = (f"From: Organizer <organizer@example.com>\r\nTo: {me}\r\nSubject: {token} meeting\r\nMessage-ID: <{token}-meet@easclient.invalid>\r\n"
                        "MIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"m1\"\r\n\r\n--m1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n"
                        "You are invited\r\n--m1\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\n" + ics + "--m1--\r\n").encode()
            ikey, _ = drain(inbox, "0" if False else ssync(inbox, "0", tag="InboxInit")[0], "Email", "InboxBeforeMeeting")
            if org is not None:
                # the organizer is the second lab account, driven through EWS (CreateItem sends the invitation)
                org.call(f'''<m:CreateItem SendMeetingInvitations="SendToAllAndSaveCopy"><m:Items><t:CalendarItem><t:Subject>{token} meeting</t:Subject>
                    <t:Start>2027-01-05T10:00:00Z</t:Start><t:End>2027-01-05T11:00:00Z</t:End><t:Location>Room 9</t:Location>
                    <t:RequiredAttendees><t:Attendee><t:Mailbox><t:EmailAddress>{me}</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees>
                    </t:CalendarItem></m:Items></m:CreateItem>''')
            else:
                with smtplib.SMTP(a.smtp_host or a.base.split("//")[1].split(":")[0], 25, timeout=30) as m:
                    m.sendmail("organizer@example.com", [me], mime)
            time.sleep(6)
            ikey, items = drain(inbox, ikey, "Email", "InboxAfterMeeting")
            req = next((x for x in items if token in (x.find("ApplicationData").get("Subject") or "") and x.find("ApplicationData").find("MeetingRequest") is not None), None)
            if req is not None:
                rid = req.get("ServerId")
                r = c.cmd("MeetingResponse", E("MeetingResponse:MeetingResponse", E("Request", E("UserResponse", "1"), E("CollectionId", inbox), E("RequestId", rid))))
                d = doc(r)
                calid = d.find("Result").get("CalendarId") if d is not None and d.find("Result") is not None else None
                if calid:
                    made[cal].append(calid)
                key, items2 = drain(cal, key, "Calendar", "CalendarAfterAccept")
                for x in items2:
                    sid2 = x.get("ServerId")
                    if sid2 and sid2 not in made[cal] and token in (x.find("ApplicationData").get("Subject") or ""):
                        made[cal].append(sid2)
            else:
                print("no meeting request arrived")
        step("calendar", calendar_step)

        # ---------------------------------------------------------------- mail: flags, read state, estimate, search, attachment
        def mail_step():
            for n in (1, 2):
                mime = (f"From: {me}\r\nTo: {me}\r\nSubject: {token} flag{n}\r\nMessage-ID: <{token}-f{n}@easclient.invalid>\r\nMIME-Version: 1.0\r\n"
                        "Content-Type: text/plain; charset=utf-8\r\n\r\nflag me\r\n").encode()
                c.mail("SendMail", f"fl{n}{RUN}", mime, tag=f"SendMail-flag{n}")
            att = base64.encodebytes(b"attachment payload " * 20).decode().replace("\n", "\r\n")
            mime = (f"From: {me}\r\nTo: {me}\r\nSubject: {token} attach\r\nMessage-ID: <{token}-a@easclient.invalid>\r\nMIME-Version: 1.0\r\n"
                    "Content-Type: multipart/mixed; boundary=\"a1\"\r\n\r\n--a1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nsee attachment\r\n--a1\r\n"
                    "Content-Type: text/plain; name=\"note.txt\"\r\nContent-Disposition: attachment; filename=\"note.txt\"\r\nContent-Transfer-Encoding: base64\r\n\r\n"
                    + att + "--a1--\r\n").encode()
            c.mail("SendMail", "at" + RUN, mime, tag="SendMail-attach")
            time.sleep(6)
            key, _ = ssync(inbox, "0", tag="MailInit")
            est = lambda k, tag: c.cmd("GetItemEstimate", E("GetItemEstimate:GetItemEstimate", E("Collections", E("Collection", E("AirSync:SyncKey", k),  # noqa: E731
                                       E("CollectionId", inbox), E("AirSync:Options", E("AirSync:FilterType", "0"))))), tag=tag)
            est(key, "EstimateBefore")
            key, items = drain(inbox, key, "Email", "MailList")
            mine = [x for x in items if token in (x.find("ApplicationData").get("Subject") or "")]
            flag = [x for x in mine if "flag" in x.find("ApplicationData").get("Subject")]
            est(key, "EstimateAfter")
            if flag:
                s1 = flag[0].get("ServerId")
                key, _ = ssync(inbox, key, [E("AirSync:Change", E("ServerId", s1), E("ApplicationData", E("Email:Read", "1")))], tag="MarkRead")
                key, _ = drain(inbox, key, "Email", "ListAfterRead")
                fl = E("Email:Flag", E("Email:Status", "2"), E("Email:FlagType", "Flag for follow up"))
                key, _ = ssync(inbox, key, [E("AirSync:Change", E("ServerId", s1), E("ApplicationData", fl))], tag="SetFlag")
                key, _ = drain(inbox, key, "Email", "ListAfterFlag")
                fl = E("Email:Flag", E("Email:Status", "1"), E("Email:FlagType", "Flag for follow up"), E("Email:CompleteTime", "2026-12-06T10:00:00.000Z"))
                key, _ = ssync(inbox, key, [E("AirSync:Change", E("ServerId", s1), E("ApplicationData", fl))], tag="CompleteFlag")
                key, _ = drain(inbox, key, "Email", "ListAfterComplete")
                key, _ = ssync(inbox, key, [E("AirSync:Change", E("ServerId", s1), E("ApplicationData", E("Email:Flag")))], tag="ClearFlag")
                key, _ = drain(inbox, key, "Email", "ListAfterClear")
                key, _ = ssync(inbox, key, [E("AirSync:Change", E("ServerId", s1), E("ApplicationData", E("Email:Read", "0")))], tag="MarkUnread")
                key, _ = drain(inbox, key, "Email", "ListAfterUnread")
            # Search: GAL and mailbox
            local = me.split("@")[0]
            c.cmd("Search", E("Search:Search", E("Store", E("Name", "GAL"), E("Query", local), E("Options", E("Range", "0-9")))), tag="SearchGAL")
            c.cmd("Search", E("Search:Search", E("Store", E("Name", "GAL"), E("Query", "zzznomatchzzz"), E("Options", E("Range", "0-9")))), tag="SearchGALNone")
            qry = E("Query", E("And", E("AirSync:Class", "Email"), E("AirSync:CollectionId", inbox), E("FreeText", token)))
            c.cmd("Search", E("Search:Search", E("Store", E("Name", "Mailbox"), qry, E("Options", E("Range", "0-9"), E("AirSyncBase:BodyPreference", E("AirSyncBase:Type", "1"))))), tag="SearchMailbox")
            # attachment: the reference comes with the item
            at = next((x for x in mine if "attach" in x.find("ApplicationData").get("Subject")), None)
            ref = None
            if at is not None:
                atts = at.find("ApplicationData").find("Attachments")
                ref = atts.find("Attachment").get("FileReference") if atts is not None and atts.find("Attachment") is not None else None
            if ref:
                c.cmd("ItemOperations", E("ItemOperations:ItemOperations", E("ItemOperations:Fetch", E("ItemOperations:Store", "Mailbox"), E("AirSyncBase:FileReference", ref))), tag="FetchAttachment")
                q = f"?Cmd=GetAttachment&AttachmentName={ref}&User={a.user}&DeviceId={c.device}&DeviceType={c.dtype}"
                r = c.s.post(c.url + q, headers=c._headers(), auth=(c.user, c.password), timeout=60)
                c.log.append(("GetAttachment", None, r))
            # ItemOperations Fetch of a calendar/contact item and a mail item with body options
            if mine:
                c.cmd("ItemOperations", E("ItemOperations:ItemOperations", E("ItemOperations:Fetch", E("ItemOperations:Store", "Mailbox"), E("AirSync:CollectionId", inbox),
                      E("AirSync:ServerId", mine[0].get("ServerId")), E("ItemOperations:Options", bp))), tag="FetchMail")
        step("mail", mail_step)
    finally:
        def cleanup_pim():
            for cid, ids in made.items():
                if not ids:
                    continue
                k, _ = ssync(cid, "0", tag="PurgeInit")
                k, items = drain(cid, k, "Calendar" if cid == cal else "Contacts", "PurgeList")
                present = [x.get("ServerId") for x in items]
                dels = [E("AirSync:Delete", E("ServerId", i)) for i in dict.fromkeys(ids) if i in present]
                if dels:
                    ssync(cid, k, dels, get=False, tag="PurgeDelete")
            cleanup(c, folders, E("AirSyncBase:BodyPreference", E("AirSyncBase:Type", "1"), E("AirSyncBase:TruncationSize", "10")), token)
            if a.organizer_user:
                import cal_send_series
                import cal_lab
                lab = cal_lab.Lab(a.organizer_user.split("@")[0])
                time.sleep(3)
                for who in (lab, cal_lab.Lab(a.user.split("@")[0])):
                    for folder in ("inbox", "calendar", "sentitems", "deleteditems"):
                        for iid, ck, cls, sj in cal_send_series.folder_items(who, folder, token):
                            who.call(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')
        step("cleanup", cleanup_pim)
        save(c, a.out)
        print("written to", a.out)


def clean_cmd(a):
    """Removes the leftovers of interrupted runs (every subject containing "easclient-")."""
    c = Client(a.base, a.user, read_password(a.password_file, a.user), a.host, a.ver)
    r = c.cmd("FolderSync", E("FolderHierarchy:FolderSync", E("SyncKey", "0")))
    folders = {x.get("DisplayName"): x.get("ServerId") for x in doc(r).find("Changes").find_all("Add")}
    bp = E("AirSyncBase:BodyPreference", E("AirSyncBase:Type", "1"), E("AirSyncBase:TruncationSize", "10"))
    cleanup(c, folders, bp, "easclient-")
    print("cleaned")


def norm_files(d):
    out = {}
    for f in sorted(x for x in os.listdir(d) if x.endswith((".xml", ".meta"))):
        s = open(os.path.join(d, f), encoding="utf-8").read()
        s = "".join(ch if ch.isprintable() or ch in "\n" else "?" for ch in s)
        s = re.sub(r"easclient-\d+", "TOKEN", s)
        s = re.sub(r"EASCL\d+|\bs\d{5}\b|\br\d{5}\b", "ID", s)
        s = re.sub(r"\b20\d\d-\d\d-\d\dT[\d:.]+Z", "DATE", s)
        s = re.sub(r"<([A-Za-z0-9]+:)?(" + "|".join(sorted(MASK)) + r")>[^<]*</", r"<\1\2>#</", s)
        s = re.sub(r"^(x-ms-policykey|ms-server-activesync): .*$", r"\1: #", s, flags=re.M | re.I)
        if f.endswith(".meta"):
            s = re.sub(r"^[A-Za-z-]+: ", lambda m: m.group(0).lower(), s, flags=re.M)
        out[re.sub(r"^\d+-", "", f)] = s
    return out


def diff(a):
    A, B = norm_files(a.dir_a), norm_files(a.dir_b)
    if not a.all:  # mailbox content differs between accounts: only compare the steps about the new message
        skip = ("CleanInit", "CleanList", "CleanDelete", "SyncInboxItems", "ItemOpsFetch", "FolderSync.resp")
        A = {k: v for k, v in A.items() if not k.startswith(skip)}
        B = {k: v for k, v in B.items() if not k.startswith(skip)}
    n = 0
    for name in sorted(set(A) | set(B)):
        x, y = A.get(name, "<missing>\n"), B.get(name, "<missing>\n")
        if x != y:
            n += 1
            print("".join(difflib.unified_diff(x.splitlines(True), y.splitlines(True), f"A/{name}", f"B/{name}")))
    print(f"{n} file(s) differ of {len(set(A) | set(B))}")
    return 1 if n else 0


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    sp = ap.add_subparsers(dest="c", required=True)
    r = sp.add_parser("run")
    r.add_argument("--base", required=True)
    r.add_argument("--host", help="Host header (when --base is an IP)")
    r.add_argument("--user", required=True)
    r.add_argument("--password-file", required=True)
    r.add_argument("--out", required=True)
    r.add_argument("--ver", default="14.1")
    r.add_argument("--heartbeat", type=int, default=60)
    r.add_argument("--push", choices=("ping", "sync"), default="ping", help="Ping, or Sync with Wait")
    r.add_argument("--deliver", choices=("sendmail", "smtp"), default="sendmail", help="how the new message arrives")
    r.add_argument("--smtp-host")
    r.add_argument("--body-type", type=int, default=1, help="BodyPreference type: 1 text, 2 HTML, 4 MIME")
    r.add_argument("--multipart", action="store_true", help="send a multipart/alternative message")
    r.add_argument("--filter", type=int, default=0, help="Sync FilterType (3 = one week, as phones send)")
    r.set_defaults(f=run)
    pm = sp.add_parser("pim")
    for n in ("--base", "--host", "--user", "--password-file", "--out", "--smtp-host", "--organizer-user", "--organizer-password-file"):
        pm.add_argument(n, required=n in ("--base", "--user", "--password-file", "--out"))
    pm.add_argument("--ver", default="14.1")
    pm.set_defaults(f=pim_cmd)
    b = sp.add_parser("bodies")
    for n in ("--base", "--host", "--user", "--password-file", "--out"):
        b.add_argument(n, required=n != "--host")
    b.add_argument("--ver", default="14.1")
    b.set_defaults(f=bodies_cmd)
    cl = sp.add_parser("clean")
    for n in ("--base", "--host", "--user", "--password-file"):
        cl.add_argument(n, required=n != "--host")
    cl.add_argument("--ver", default="14.1")
    cl.set_defaults(f=clean_cmd)
    d = sp.add_parser("diff")
    d.add_argument("dir_a")
    d.add_argument("dir_b")
    d.add_argument("--all", action="store_true", help="also compare steps that list existing mailbox content")
    d.set_defaults(f=diff)
    a = ap.parse_args()
    sys.exit(a.f(a) or 0)
