#!/usr/bin/env python3
"""Differential EWS check: identical SOAP requests to the lab Exchange SE and to a local exmail.

Usage: tests/e2e/.venv/bin/python tests/live/ews_compare.py [--bin target/debug/exmail] [--only substr] [--save out.txt] [-v]

Starts exmail with a throwaway config/store (user bob@example.com), creates comparable fixtures on both
sides (folder "ZZEwsDiff" under the mailbox root with messages, an appointment, a contact, a task), sends
each request of CASES to both, normalises ids/change keys/dates/hosts/addresses and diffs the responses
element by element (presence, order, attributes, text) plus HTTP status and selected headers.
Lab credentials come from analysis/raw/lab-credentials.txt (account reatest1) and are never printed.
Everything created on the lab is deleted at the end.
"""
import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import warnings

import requests
from lxml import etree

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
warnings.filterwarnings("ignore")

NS = ('xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" '
      'xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" '
      'xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"')
LAB_EWS = os.environ.get("LAB_EWS", "https://192.0.2.104/EWS/Exchange.asmx")
PORT = 0
LINES = int(os.environ.get("EWSDIFF_LINES", "60"))
LOCAL_BIN = LOCAL_CFG = None
SCRATCH = os.environ.get("EWSDIFF_TMP", "/tmp/exmail/ewsd")


def envelope(body, header="", version="Exchange2013_SP1"):
    ver = f'<t:RequestServerVersion Version="{version}"/>' if version else ""
    return (f'<?xml version="1.0" encoding="utf-8"?><s:Envelope {NS}><s:Header>{ver}{header}</s:Header>'
            f'<s:Body>{body}</s:Body></s:Envelope>')


class Side:
    def __init__(self, name, url, auth, smtp):
        self.name, self.url, self.smtp = name, url, smtp
        self.s = requests.Session()
        self.s.verify = False
        self.s.auth = auth
        self.vars = {}

    def post(self, body, header="", version="Exchange2013_SP1", raw=None, headers=None):
        data = raw if raw is not None else envelope(body, header, version)
        h = {"Content-Type": "text/xml; charset=utf-8"}
        h.update(headers or {})
        r = self.s.post(self.url, data=data.encode() if isinstance(data, str) else data, headers=h, timeout=90)
        return r

    def sub(self, text):
        for k, v in self.vars.items():
            text = text.replace("{" + k + "}", v)
        return text


def lab_side():
    from requests_ntlm import HttpNtlmAuth
    raw = os.environ.get("EX_RAW_DIR", "/srv/exchange/analysis/raw")
    if not os.path.isdir(raw):
        raw = os.path.join(ROOT, "analysis", "raw")
    for line in open(os.path.join(raw, "lab-credentials.txt"), encoding="utf-8"):
        line = line.rstrip("\r\n")
        if "\t" in line and line.split("\t", 1)[0].split("@")[0].lower() == "reatest1":
            upn, pw = line.split("\t", 1)
            return Side("lab", LAB_EWS, HttpNtlmAuth(upn, pw), upn)
    raise SystemExit("reatest1 not in lab-credentials.txt")


def lab_other_side():
    from requests_ntlm import HttpNtlmAuth
    raw = os.environ.get("EX_RAW_DIR", "/srv/exchange/analysis/raw")
    if not os.path.isdir(raw):
        raw = os.path.join(ROOT, "analysis", "raw")
    for line in open(os.path.join(raw, "lab-credentials.txt"), encoding="utf-8"):
        line = line.rstrip("\r\n")
        if "\t" in line and line.split("\t", 1)[0].split("@")[0].lower() == "reatest2":
            upn, pw = line.split("\t", 1)
            return Side("lab2", LAB_EWS, HttpNtlmAuth(upn, pw), upn)
    raise SystemExit("reatest2 not in lab-credentials.txt")


def local_side(url):
    return Side("local", url, ("bob@example.com", "Secret-1"), "bob@example.com")


def local_other_side(url):
    return Side("local2", url, ("bob2@example.com", "Secret-3"), "bob2@example.com")


def start_local(binp):
    global PORT
    import socket
    os.makedirs(SCRATCH, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="run-", dir=SCRATCH)
    socks = [socket.socket() for _ in range(7)]
    for k in socks:
        k.bind(("127.0.0.1", 0))
    ps = [k.getsockname()[1] for k in socks]
    for k in socks:
        k.close()
    PORT = ps[0]
    cfg = os.path.join(tmp, "exmail.toml")
    global LOCAL_BIN, LOCAL_CFG
    LOCAL_BIN, LOCAL_CFG = binp, cfg
    ports = dict(https=ps[0], smtp=ps[1], submission=ps[2], imaps=ps[3], imap=ps[4], pop3=ps[5], pop3s=ps[6])
    listen = "\n".join(f'{k} = "127.0.0.1:{v}"' for k, v in ports.items())
    with open(cfg, "w") as f:
        f.write(f'hostname = "mail.example.com"\ndomains = ["example.com"]\ndata_dir = "{tmp}/data"\n[listen]\n{listen}\n')
    for addr, name, pw in [("bob@example.com", "REA Test reatest1", "Secret-1"), ("zzrcpt@zz.example.org", "Alice", "Secret-2")]:
        subprocess.run([binp, "-c", cfg, "user", "add", addr, "--name", name], input=pw + "\n", text=True, check=True, capture_output=True)
    # The lab account's directory person data (what ResolveNames reads): Name is the alias, FirstName/LastName its
    # given/surname (the display name alone would answer empty ones).
    subprocess.run([binp, "-c", cfg, "Set-User", "-Identity", "bob@example.com", "-Name", "reatest1", "-FirstName", "REA", "-LastName", "reatest1"], check=True, capture_output=True)
    log = open(os.path.join(tmp, "exmail.log"), "w")
    srv = subprocess.Popen([binp, "-c", cfg], stdout=log, stderr=subprocess.STDOUT, env=dict(os.environ, RUST_LOG="info,ex_ews=debug"))
    for _ in range(100):
        if srv.poll() is not None:
            raise SystemExit("exmail exited: " + open(os.path.join(tmp, "exmail.log")).read()[-500:])
        try:
            socket.create_connection(("127.0.0.1", PORT), 0.2).close()
            break
        except OSError:
            time.sleep(0.2)
    return srv, tmp


# ---------------------------------------------------------------- normalisation
ID_ATTRS = {"Id", "ChangeKey", "RootFolderId", "ParentFolderId", "ConversationId", "SyncState"}


class Norm:
    def __init__(self, side):
        self.side = side
        self.ids = {}

    def idmap(self, v, kind):
        key = (kind, v)
        if key not in self.ids:
            self.ids[key] = f"<{kind}{len(self.ids) + 1}>"
        return self.ids[key]

    def text(self, t):
        t = re.sub(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)?", "<date>", t)
        t = re.sub(r"[A-Za-z][A-Za-z0-9._-]*@(example\.com|[A-Za-z0-9.-]+\.(local|lab|test|net|com))", "<smtp>", t, flags=re.I)
        t = re.sub(r"Exchange2013_SP1|V2017_08_18", "<ver>", t)
        # the server name an availability fault reports is the machine name (lab data)
        t = re.sub(r"(originated: )(TEXCH|MAIL)\b|^(TEXCH|MAIL)$", lambda m: (m.group(1) or "") + "<server>", t)
        # the legacy DN of a mailbox ends in <guid>-<alias>: both come from the account (lab data), the rest of the DN is compared
        t = re.sub(r"(?i)(/cn=recipients/cn=)[0-9a-f]{32}-[^/\s<]*", r"\1<guid>-<alias>", t)
        return t


ID_TAGS = {"FolderId", "ItemId", "AttachmentId", "ParentFolderId", "RootFolderId", "ConversationId", "OccurrenceItemId", "RecurringMasterItemId", "ItemParentId"}
OPAQUE_TAGS = {"SyncState", "SubscriptionId", "ConversationId", "ItemId", "RuleId", "InstanceKey", "ConversationIndex", "ConversationIndexTracking",
               "InternetMessageId", "EntryId", "UID", "ConversationFamilyId", "ConversationTopicHash", "MaxMessageSize"}
DATE_TAGS = {"DateTimeSent", "DateTimeReceived", "DateTimeCreated", "LastModifiedTime", "Start", "End", "TimeStamp", "ReminderDueBy", "DateTimeStamp",
             "ReminderNextTime", "StartWallClock", "EndWallClock", "PasswordExpirationDate"}

# Class (a): content that only exists in the lab mailbox (the lab test account holds user data and seed items that the
# throwaway exmail mailbox does not). Folders with these names and non-"ZZ" items of the compared folders are dropped.
LAB_ONLY_FOLDERS = {"Archive", "\u00c4rger & \u00dcbung", "Birthdays", "ExternalContacts", "Facebook Contacts", "Flickr Contacts", "LinkedIn Contacts",
                    "Yahoo Contacts", "Companies", "GAL Contacts", "Organizational Contacts", "PeopleCentricConversation Buddies", "Recipient Cache",
                    "SharedBusinessContacts", "Files", "Yammer Root", "AllContacts", "AllItems", "AllPersonMetadata",
                    "Team calendar", "Projects", "Q4", "Quick Step Settings1", "Reminders1", "Google Contacts", "People You May Know on Skype",
                    "Sina Weibo Contacts", "Skype Contacts", "Twitter Contacts", "Orion Notes", "OneDriveRoot", "Feeds", "Inbound", "Outbound"}
ZZ_ONLY_PARENTS = {"Items", "Changes"}   # children whose subject/name does not start with "ZZ" come from lab seed data
MISSING_FOLDERS = set()                 # filled by main(): names the lab has and exmail lacks (class (c), reported separately)


def wm_shape(t):
    """Watermarks are opaque; compare only their encoded length (the format)."""
    import base64
    try:
        raw = base64.b64decode(t + "=" * (-len(t) % 4))
        return f"<watermark {len(raw)} bytes>"
    except Exception:  # noqa: BLE001
        return "<watermark ?>"


FOLDER_TAGS = ("Folder", "CalendarFolder", "ContactsFolder", "TasksFolder", "SearchFolder")


def drop(child, parent_tag):
    name = etree.QName(child).localname
    inner = child[0] if name in ("Create", "Update", "Delete") and len(child) else child
    if etree.QName(inner).localname in FOLDER_TAGS:
        dn = inner.find("{*}DisplayName")
        if dn is not None and dn.text is not None and (dn.text in (LAB_ONLY_FOLDERS | MISSING_FOLDERS) or (NOISE_FOLDER.match(dn.text) and not dn.text.startswith("ZZ"))):
            return True
    ITEMS = ("Message", "Contact", "Task", "DistributionList", "CalendarItem", "PostItem", "MeetingRequest", "MeetingResponse", "MeetingCancellation")
    node = child[0] if name in ("Create", "Update") and len(child) else child
    if etree.QName(node).localname in ITEMS and (parent_tag in ZZ_ONLY_PARENTS):
        # the first of FileAs / Subject / DisplayName that exists names the item (a lab Contact has Subject and DisplayName "Zed Zeta", or none in the Default shape;
        # Subject, and its computed DisplayName "Zed Zeta" does not start with ZZ: that must not drop the seeded contact)
        for t in ("FileAs", "Subject", "DisplayName"):
            e = node.find("{*}" + t)
            if e is not None and e.text:
                # the answers to the fixtures' meetings: "Canceled: ZZ ...", "Accepted: ZZ ..."
                return not re.sub(r"^(Canceled|Accepted|Declined|Tentative|Tentatively accepted): ", "", e.text).startswith("ZZ")
    return False


# Calendar and task items that were in the lab folders before the fixtures were made (leftovers of a killed run, with a blanked
# subject and so not named ZZ, next to the "Seed:" items). They are lab data: removed from the lab's answers before comparing.
NOISE_ITEMS = []   # dicts: id, start, end, loc -- filled by snapshot_noise(lab)


def snapshot_noise(side):
    NOISE_ITEMS.clear()
    for fid in ("calendar", "tasks"):
        r = side.post('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/>'
                      '<t:FieldURI FieldURI="calendar:Start"/><t:FieldURI FieldURI="calendar:End"/><t:FieldURI FieldURI="calendar:Location"/></t:AdditionalProperties></m:ItemShape>'
                      '<m:IndexedPageItemView MaxEntriesReturned="500" Offset="0" BasePoint="Beginning"/>'
                      f'<m:ParentFolderIds><t:DistinguishedFolderId Id="{fid}"/></m:ParentFolderIds></m:FindItem>')
        try:
            root = etree.fromstring(r.content)
        except etree.XMLSyntaxError:
            continue
        for it in root.iter("{*}CalendarItem", "{*}Task"):
            iid = it.find("{*}ItemId")
            if iid is None or (it.findtext("{*}Subject") or "").startswith("ZZ"):
                continue
            NOISE_ITEMS.append({"id": iid.get("Id"), "start": it.findtext("{*}Start"), "end": it.findtext("{*}End"), "loc": it.findtext("{*}Location")})


def drop_lab_noise(root):
    """Remove the pre-existing lab items from FindItem lists and the matching events from GetUserAvailability answers."""
    if not NOISE_ITEMS:
        return
    ids = {n["id"] for n in NOISE_ITEMS}
    for rf in list(root.iter("{*}RootFolder")):
        items = rf.find("{*}Items")
        if items is None:
            continue
        gone = 0
        for it in list(items):
            iid = it.find("{*}ItemId")
            if iid is not None and iid.get("Id") in ids:
                items.remove(it)
                gone += 1
        if gone and rf.get("TotalItemsInView") is not None:
            rf.set("TotalItemsInView", str(max(0, int(rf.get("TotalItemsInView")) - gone)))
    # free/busy events carry no item id: each noise item accounts for one event with the same start, end and location
    for arr in root.iter("{*}CalendarEventArray"):
        for n in NOISE_ITEMS:
            if not n["start"]:
                continue
            for ev in list(arr):
                loc = ev.find("{*}CalendarEventDetails/{*}Location")
                if (ev.findtext("{*}StartTime") or "")[:19] == n["start"][:19] and (ev.findtext("{*}EndTime") or "")[:19] == n["end"][:19] \
                        and (ev.find("{*}CalendarEventDetails") is None or not (ev.findtext("{*}CalendarEventDetails/{*}Subject") or "").startswith("ZZ")) \
                        and (ev.find("{*}CalendarEventDetails") is None or (loc.text if loc is not None else None) == n["loc"]):
                    arr.remove(ev)
                    break


TNEF_CASE = False     # set per case: the messages are the ones the lab sent between its own mailboxes
FOLDER_CASE = False   # set per case: folder listings differ in size between lab and exmail, so totals/offsets are not compared


def norm_tree(xml, side):
    """Return list of (path, value) lines for comparison."""
    n = Norm(side)
    out = []
    try:
        root = etree.fromstring(xml if isinstance(xml, bytes) else xml.encode())
    except Exception as e:  # noqa: BLE001
        return [("(unparseable)", xml[:200] if isinstance(xml, str) else xml[:200].decode("latin1"))]
    if side == "lab":
        drop_lab_noise(root)

    def walk(el, path):
        tag = etree.QName(el).localname if isinstance(el.tag, str) else "?"
        p = f"{path}/{tag}"
        attrs = {}
        for k, v in el.attrib.items():
            k2 = etree.QName(k).localname
            # ids and change keys are opaque and never equal across servers (class (a) noise)
            if k2 in ("ChangeKey", "RootItemId", "RootItemChangeKey", "ParentFolderId", "RootFolderId", "ConversationId"):
                v = "<id>"
            elif k2 == "Id" and (len(v) > 20 or tag in ID_TAGS):
                v = "<id>"
            if FOLDER_CASE and k2 in ("TotalItemsInView", "IndexedPagingOffset", "IncludesLastItemInRange"):
                v = "<n>"
            attrs[k2] = n.text(v)
        astr = "".join(f' @{k}="{v}"' for k, v in sorted(attrs.items()))
        txt = (el.text or "").strip()
        if txt:
            if tag in OPAQUE_TAGS or (len(txt) > 60 and re.fullmatch(r"[A-Za-z0-9+/=_-]+", txt)):
                txt = "<opaque>"
            elif tag == "WebClientReadFormQueryString":
                txt = re.sub(r"(?i)(itemid=)[A-Za-z0-9%]+", r"\1<id>", txt)
            elif tag in ("LastModifiedName", "ReceivedBy", "ReceivedRepresenting"):
                txt = "<name>"
            elif tag in ("Watermark", "PreviousWatermark"):
                txt = wm_shape(txt)
            elif tag in DATE_TAGS:
                txt = "<date>"
            else:
                txt = n.text(txt)
            if tag in ("TotalCount", "UnreadCount", "ChildFolderCount", "Size") and not os.environ.get("EWSDIFF_COUNTS"):
                txt = "<n>"
        out.append((p + astr, txt))
        for c in el:
            if not isinstance(c.tag, str):
                continue
            if drop(c, tag):
                continue
            if TNEF_CASE and tag == "InternetMessageHeaders":
                continue   # the lab keeps a message sent between its mailboxes as TNEF: its header list is the converted form, not comparable
            walk(c, p)

    walk(root, "")
    return out


def diff_lines(a, b):
    import difflib
    sa = [f"{p} = {t}" for p, t in a]
    sb = [f"{p} = {t}" for p, t in b]
    return [l for l in difflib.unified_diff(sa, sb, "lab", "local", lineterm="", n=1) if not l.startswith(("---", "+++"))]


HDRS = ["Content-Type", "X-Powered-By", "Server", "X-AspNet-Version", "Cache-Control", "WWW-Authenticate"]


def hdr_summary(r):
    d = {}
    for k in HDRS:
        v = r.headers.get(k)
        if v is not None:
            d[k] = re.sub(r"[A-Z0-9]{8,}", "<x>", v) if k in ("X-FEServer", "X-CalculatedBETarget", "request-id") else v
    d["_status"] = str(r.status_code)
    skip = {"request-id", "x-feserver", "x-calculatedbetarget", "content-encoding", "transfer-encoding", "content-length", "date", "set-cookie", "vary", "x-diaginfo", "x-beserver"}
    d["_hdrnames"] = ",".join(sorted(k.lower() for k in r.headers if k.lower() not in skip))
    return d


# ---------------------------------------------------------------- fixtures

def _ok(r):
    return 'ResponseClass="Success"' in r.text


def sweep(side):
    """Delete everything this tool creates (names start with "ZZ"); report failures."""
    p = side.post
    # "Automatic reply: ZZ ..." are the out-of-office answers to the tool's own ZZ messages.
    for fid, prefix in [(f, pre) for f in ("inbox", "drafts", "sentitems", "deleteditems", "outbox", "calendar", "tasks", "contacts", "junkemail", "msgfolderroot")
                        for pre in ("ZZ", "Accepted: ZZ", "Canceled: ZZ", "Automatic reply: ZZ")]:
        field = "contacts:FileAs" if fid == "contacts" else "item:Subject"
        r = p(f'<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:IndexedPageItemView MaxEntriesReturned="200" Offset="0" BasePoint="Beginning"/>'
              f'<m:Restriction><t:Contains ContainmentMode="Prefixed" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="{field}"/><t:Constant Value="{prefix}"/></t:Contains></m:Restriction>'
              f'<m:ParentFolderIds><t:DistinguishedFolderId Id="{fid}"/></m:ParentFolderIds></m:FindItem>')
        for m in re.finditer(r'<t:ItemId Id="([^"]+)"', r.text):
            d = p(f'<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone" AffectedTaskOccurrences="AllOccurrences"><m:ItemIds><t:ItemId Id="{m.group(1)}"/></m:ItemIds></m:DeleteItem>')
            if not _ok(d):
                print(f"WARN {side.name}: delete of leftover item in {fid} failed: {d.text[:200]}", file=sys.stderr)
    # folders anywhere below the mailbox root whose name starts with ZZ
    r = p('<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="folder:DisplayName"/></t:AdditionalProperties></m:FolderShape>'
          '<m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>')
    found = re.findall(r'<t:FolderId Id="([^"]+)"[^>]*/><t:DisplayName>(ZZ[^<]*)</t:DisplayName>', r.text)
    for fid, name in found:
        d = p(f'<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{fid}"/></m:FolderIds></m:DeleteFolder>')
        if not _ok(d) and "ErrorItemNotFound" not in d.text and "ErrorFolderNotFound" not in d.text:
            print(f"WARN {side.name}: delete of folder {name} failed: {d.text[:200]}", file=sys.stderr)
    r = p("<m:GetInboxRules/>")
    try:
        root = etree.fromstring(r.content)
        for rule in root.iter("{*}Rule"):
            dn, rid = rule.find("{*}DisplayName"), rule.find("{*}RuleId")
            if dn is not None and rid is not None and (dn.text or "").startswith("ZZ"):
                p(f'<m:UpdateInboxRules><m:Operations><t:DeleteRuleOperation><t:RuleId>{rid.text}</t:RuleId></t:DeleteRuleOperation></m:Operations></m:UpdateInboxRules>')
    except etree.XMLSyntaxError:
        pass


def restore_oof(side, saved):
    st = re.search(r"<(?:t:)?OofState>([^<]*)<", saved)
    ea = re.search(r"<(?:t:)?ExternalAudience>([^<]*)<", saved)
    msgs = re.findall(r"<(?:t:)?(InternalReply|ExternalReply)[^>]*>\s*<(?:t:)?Message>(.*?)</(?:t:)?Message>", saved, re.S)
    body = "".join(f"<t:{k}><t:Message>{v}</t:Message></t:{k}>" for k, v in msgs)
    side.post(f'<m:SetUserOofSettingsRequest><t:Mailbox><t:Address>{side.smtp}</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>{st.group(1) if st else "Disabled"}</t:OofState>'
              f'<t:ExternalAudience>{ea.group(1) if ea else "None"}</t:ExternalAudience>{body}</t:UserOofSettings></m:SetUserOofSettingsRequest>')

def oof_summary(text):
    """(state, audience, internal reply, external reply, duration) of a GetUserOofSettings answer, for the end-of-run check."""
    g = lambda rx: (re.search(rx, text, re.S).group(1) if re.search(rx, text, re.S) else None)  # noqa: E731
    return (g(r"<(?:t:)?OofState>([^<]*)<"), g(r"<(?:t:)?ExternalAudience>([^<]*)<"),
            g(r"<(?:t:)?InternalReply[^>]*>\s*<(?:t:)?Message>(.*?)</(?:t:)?Message>"), g(r"<(?:t:)?ExternalReply[^>]*>\s*<(?:t:)?Message>(.*?)</(?:t:)?Message>"),
            g(r"<(?:t:)?StartTime>([^<]*)<"), g(r"<(?:t:)?EndTime>([^<]*)<"))


SEEDED_OOF = ("Disabled", "All", "in", "out", None, None)
OOF_REQ = '<m:GetUserOofSettingsRequest><t:Mailbox><t:Address>{}</t:Address></t:Mailbox></m:GetUserOofSettingsRequest>'


def count_zz(side):
    """Number of ZZ items left in the folders the sweep cleans (reported at the end of a run)."""
    n = 0
    for fid in ("inbox", "drafts", "sentitems", "deleteditems", "outbox", "calendar", "tasks", "contacts", "junkemail", "msgfolderroot"):
        field = "contacts:FileAs" if fid == "contacts" else "item:Subject"
        r = side.post(f'<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:IndexedPageItemView MaxEntriesReturned="200" Offset="0" BasePoint="Beginning"/>'
                      f'<m:Restriction><t:Contains ContainmentMode="Prefixed" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="{field}"/><t:Constant Value="ZZ"/></t:Contains></m:Restriction>'
                      f'<m:ParentFolderIds><t:DistinguishedFolderId Id="{fid}"/></m:ParentFolderIds></m:FindItem>')
        n += len(re.findall(r'<t:ItemId Id="', r.text))
        for pre in ("Accepted: ZZ", "Canceled: ZZ"):
            r = side.post(f'<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:IndexedPageItemView MaxEntriesReturned="200" Offset="0" BasePoint="Beginning"/>'
                          f'<m:Restriction><t:Contains ContainmentMode="Prefixed" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="{field}"/><t:Constant Value="{pre}"/></t:Contains></m:Restriction>'
                          f'<m:ParentFolderIds><t:DistinguishedFolderId Id="{fid}"/></m:ParentFolderIds></m:FindItem>')
            n += len(re.findall(r'<t:ItemId Id="', r.text))
    return n


def seed_oof(side):
    """Same Automatic Replies state on both sides so GetUserOofSettings compares like with like."""
    side.post(f'<m:SetUserOofSettingsRequest><t:Mailbox><t:Address>{side.smtp}</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Disabled</t:OofState>'
              '<t:ExternalAudience>All</t:ExternalAudience><t:InternalReply><t:Message>in</t:Message></t:InternalReply>'
              '<t:ExternalReply><t:Message>out</t:Message></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettingsRequest>')


def seed_configs(lab, loc):
    """The lab mailbox carries a WorkHours and a Calendar user configuration (made by Outlook/OWA use); the same ones are
    created locally so GetUserAvailability and GetUserConfiguration compare mailbox states that are alike."""
    r = lab.post('<m:GetUserConfiguration><m:UserConfigurationName Name="WorkHours"><t:DistinguishedFolderId Id="calendar"/></m:UserConfigurationName>'
                 '<m:UserConfigurationProperties>XmlData</m:UserConfigurationProperties></m:GetUserConfiguration>')
    m = re.search(r"<t:XmlData>([^<]*)</t:XmlData>", r.text)
    if m:
        loc.post('<m:CreateUserConfiguration><m:UserConfiguration><t:UserConfigurationName Name="WorkHours"><t:DistinguishedFolderId Id="calendar"/></t:UserConfigurationName>'
                 f'<t:XmlData>{m.group(1)}</t:XmlData></m:UserConfiguration></m:CreateUserConfiguration>')
    r = lab.post('<m:GetUserConfiguration><m:UserConfigurationName Name="Calendar"><t:DistinguishedFolderId Id="calendar"/></m:UserConfigurationName>'
                 '<m:UserConfigurationProperties>Dictionary</m:UserConfigurationProperties></m:GetUserConfiguration>')
    if "MaximumDurationInMinutes" in r.text:
        loc.post('<m:CreateUserConfiguration><m:UserConfiguration><t:UserConfigurationName Name="Calendar"><t:DistinguishedFolderId Id="calendar"/></t:UserConfigurationName>'
                 '<t:Dictionary><t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>MaximumDurationInMinutes</t:Value></t:DictionaryKey>'
                 '<t:DictionaryValue><t:Type>Integer32</t:Type><t:Value>0</t:Value></t:DictionaryValue></t:DictionaryEntry></t:Dictionary></m:UserConfiguration></m:CreateUserConfiguration>')


NOISE_FOLDER = re.compile(r"^(\d+|AirSync-.*|EAS Search Device:.*|OwaFV15.*|mapi-diff-sf-scope|Autd|ZZ.*)$")


def folder_names(side):
    """name -> (element kind, FolderClass, parent display name) for every folder below the root."""
    ids, rows = {}, []
    for trav, base in (("Shallow", "root"), ("Deep", "msgfolderroot")):
        r = side.post(f'<m:FindFolder Traversal="{trav}"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="folder:DisplayName"/>'
                      '<t:FieldURI FieldURI="folder:FolderClass"/><t:FieldURI FieldURI="folder:ParentFolderId"/></t:AdditionalProperties></m:FolderShape>'
                      f'<m:ParentFolderIds><t:DistinguishedFolderId Id="{base}"/></m:ParentFolderIds></m:FindFolder>')
        tree = etree.fromstring(r.content)
        for f in tree.iter("{*}Folder", "{*}CalendarFolder", "{*}ContactsFolder", "{*}TasksFolder", "{*}SearchFolder"):
            fid = f.find("{*}FolderId").get("Id")
            dn = f.findtext("{*}DisplayName") or ""
            ids[fid] = dn
            pf = f.find("{*}ParentFolderId")
            rows.append((dn, etree.QName(f).localname, f.findtext("{*}FolderClass") or "", pf.get("Id") if pf is not None else "", base))
    return {dn: (kind, cls, ids.get(par) or ("(root)" if base == "root" else "Top of Information Store")) for dn, kind, cls, par, base in rows}


def folder_coverage(lab, loc, out):
    """Class (c): default folders the lab provisions that exmail does not (ex-store). They are removed from every
    comparison and listed once, so the per-case diffs show only real differences."""
    global MISSING_FOLDERS
    ln, xn = folder_names(lab), folder_names(loc)
    missing = {n: v for n, v in ln.items() if n not in xn and n not in LAB_ONLY_FOLDERS and not NOISE_FOLDER.match(n)}
    MISSING_FOLDERS = set(missing)
    out.append("### [class c] default folders the lab provisions that exmail lacks (ex-store; not compared below): name | element | FolderClass | parent\n"
               + "\n".join(f"  {n} | {k} | {c} | {p}" for n, (k, c, p) in sorted(missing.items())))


def fx_create(side):
    """Create ZZEwsDiff fixture; fill side.vars. Returns nothing."""
    p = side.post
    r = p('<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId>'
          '<m:Folders><t:Folder><t:DisplayName>ZZEwsDiff</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>')
    m = re.search(r'<t:FolderId Id="([^"]+)" ChangeKey="([^"]+)"', r.text)
    assert m, r.text[:600]
    side.vars["FOLDER"] = m.group(1)
    side.vars["FOLDERCK"] = m.group(2)
    r = p('<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId>'
          '<m:Folders><t:Folder><t:DisplayName>ZZEwsDiffSub</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>')
    for pg in ("ZZ pg1", "ZZ pg2", "ZZ pg3", "ZZ pg4"):   # children for the FindFolder paging cases
        p('<m:CreateFolder><m:ParentFolderId><t:FolderId Id="' + side.vars["FOLDER"] + '"/></m:ParentFolderId>'
          f'<m:Folders><t:Folder><t:DisplayName>{pg}</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>')
    # items
    msgs = []
    for i, (subj, imp) in enumerate([("ZZ alpha", "Normal"), ("ZZ beta", "High"), ("ZZ gamma", "Low")]):
        r = p('<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:FolderId Id="{FOLDER}"/></m:SavedItemFolderId><m:Items>'
              f'<t:Message><t:Subject>{subj}</t:Subject><t:Body BodyType="Text">body number {i}</t:Body>'
              f'<t:Importance>{imp}</t:Importance>'
              '<t:ToRecipients><t:Mailbox><t:EmailAddress>zzrcpt@zz.example.org</t:EmailAddress></t:Mailbox></t:ToRecipients>'
              '</t:Message></m:Items></m:CreateItem>'.replace("{FOLDER}", side.vars["FOLDER"]))
        m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]+)"', r.text)
        assert m, r.text[:800]
        msgs.append((m.group(1), m.group(2)))
    side.vars["MSG1"], side.vars["MSG1CK"] = msgs[0]
    side.vars["MSG2"], side.vars["MSG2CK"] = msgs[1]
    side.vars["MSG3"], side.vars["MSG3CK"] = msgs[2]
    r = p('<m:CreateItem SendMeetingInvitations="SendToNone"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items>'
          '<t:CalendarItem><t:Subject>ZZ meeting</t:Subject><t:Body BodyType="Text">agenda</t:Body>'
          '<t:Start>2031-03-04T10:00:00Z</t:Start><t:End>2031-03-04T11:00:00Z</t:End><t:Location>Room Z</t:Location></t:CalendarItem></m:Items></m:CreateItem>')
    m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]+)"', r.text)
    assert m, r.text[:800]
    side.vars["CAL1"], side.vars["CAL1CK"] = m.group(1), m.group(2)
    r = p('<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="contacts"/></m:SavedItemFolderId><m:Items>'
          '<t:Contact><t:FileAs>ZZ Contact</t:FileAs><t:GivenName>Zed</t:GivenName><t:Surname>Zeta</t:Surname>'
          '<t:EmailAddresses><t:Entry Key="EmailAddress1">zed@zz.example.org</t:Entry></t:EmailAddresses>'
          '<t:PhoneNumbers><t:Entry Key="MobilePhone">+1 555 0100</t:Entry></t:PhoneNumbers></t:Contact></m:Items></m:CreateItem>')
    m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]+)"', r.text)
    assert m, r.text[:800]
    side.vars["CON1"], side.vars["CON1CK"] = m.group(1), m.group(2)
    r = p('<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="tasks"/></m:SavedItemFolderId><m:Items>'
          '<t:Task><t:Subject>ZZ task</t:Subject><t:Body BodyType="Text">do it</t:Body><t:DueDate>2031-05-05T00:00:00Z</t:DueDate></t:Task></m:Items></m:CreateItem>')
    m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]+)"', r.text)
    assert m, r.text[:800]
    side.vars["TSK1"], side.vars["TSK1CK"] = m.group(1), m.group(2)
    # attachment on msg1
    r = p('<m:CreateAttachment><m:ParentItemId Id="{MSG1}"/><m:Attachments><t:FileAttachment><t:Name>a.txt</t:Name>'
          '<t:ContentType>text/plain</t:ContentType><t:Content>aGVsbG8gd29ybGQ=</t:Content></t:FileAttachment></m:Attachments></m:CreateAttachment>'.replace("{MSG1}", side.vars["MSG1"]))
    m = re.search(r'<t:AttachmentId Id="([^"]+)"', r.text)
    assert m, r.text[:800]
    side.vars["ATT1"] = m.group(1)
    m = re.search(r'RootItemChangeKey="([^"]+)"', r.text)
    if m:
        side.vars["MSG1CK"] = m.group(1)


def wait_inbox(side, subject_prefix, cls, tries=20):
    """Id of the first inbox item of `side` whose subject starts with the prefix and whose class is `cls` (delivery is asynchronous)."""
    for _ in range(tries):
        r = side.post('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/>'
                      '<t:FieldURI FieldURI="item:ItemClass"/></t:AdditionalProperties></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>')
        for m in re.finditer(r'<t:ItemId Id="([^"]+)"[^>]*/>(?:(?!</t:Message>|</t:MeetingRequest>|</t:MeetingResponse>|</t:MeetingCancellation>).)*?<t:ItemClass>([^<]*)</t:ItemClass><t:Subject>([^<]*)</t:Subject>', r.text):
            if m.group(2) == cls and m.group(3).startswith(subject_prefix):
                return m.group(1)
        time.sleep(1)
    return None


def fx_meetings(side):
    """Meeting messages: a request (and the response to it) and a cancellation, between the main account and side.other."""
    p, o = side.post, side.other
    if side.name == "local":
        # The second account is made when the meeting cases need it (a directory search of the other cases would find it).
        subprocess.run([LOCAL_BIN, "-c", LOCAL_CFG, "user", "add", "bob2@example.com", "--name", "REA Test reatest2"], input="Secret-3\n", text=True, check=True, capture_output=True)
    slots = {"ZZ mtg A": "10", "ZZ mtg R": "13", "ZZ mtg B": "16"}
    def invite(subject):
        h = slots[subject]
        r = p('<m:CreateItem SendMeetingInvitations="SendToAllAndSaveCopy"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items>'
              f'<t:CalendarItem><t:Subject>{subject}</t:Subject><t:Body BodyType="Text">agenda</t:Body><t:Start>2031-03-04T{h}:00:00Z</t:Start>'
              f'<t:End>2031-03-04T{h}:30:00Z</t:End><t:Location>Room Z</t:Location><t:RequiredAttendees><t:Attendee><t:Mailbox><t:EmailAddress>'
              f'{o.smtp}</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees></t:CalendarItem></m:Items></m:CreateItem>')
        m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]+)"', r.text)
        assert m, r.text[:800]
        return m.group(1), m.group(2)
    cal, ck = invite("ZZ mtg A")
    side.vars["MTGCAL"], side.vars["MTGCALCK"] = cal, ck
    o.vars["MREQ"] = wait_inbox(o, "ZZ mtg A", "IPM.Schedule.Meeting.Request") or ""
    # a second meeting that the attendee accepts: the response lands in the organizer's inbox (and Exchange moves the accepted request away)
    invite("ZZ mtg R")
    mr = wait_inbox(o, "ZZ mtg R", "IPM.Schedule.Meeting.Request")
    if mr:
        o.post('<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:AcceptItem><t:ReferenceItemId Id="' + mr + '"/></t:AcceptItem></m:Items></m:CreateItem>')
        side.vars["MRESP"] = wait_inbox(side, "Accepted: ZZ mtg R", "IPM.Schedule.Meeting.Resp.Pos") or ""
    p('<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:Message><t:Subject>ZZ plain</t:Subject><t:Body BodyType="Text">plain body</t:Body><t:ToRecipients><t:Mailbox><t:EmailAddress>'
      + o.smtp + '</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>')
    o.vars["MPLAIN"] = wait_inbox(o, "ZZ plain", "IPM.Note") or ""
    cal2, ck2 = invite("ZZ mtg B")
    side.vars["MTGCAL2"] = cal2
    wait_inbox(o, "ZZ mtg B", "IPM.Schedule.Meeting.Request")
    p('<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:CancelCalendarItem><t:ReferenceItemId Id="' + cal2 + '" ChangeKey="' + ck2 + '"/></t:CancelCalendarItem></m:Items></m:CreateItem>')
    o.vars["MCAN"] = wait_inbox(o, "Canceled: ZZ mtg B", "IPM.Schedule.Meeting.Canceled") or ""
    print(f"meeting fixture {side.name}: request={bool(o.vars['MREQ'])} response={bool(side.vars.get('MRESP'))} cancellation={bool(o.vars['MCAN'])}", file=sys.stderr)


def mtg_placement(side):
    """Where the meeting messages of the fixture sit (folder: class of each ZZ mtg item), for lab and local to compare."""
    rows = []
    for fid in ("inbox", "deleteditems", "sentitems", "calendar"):
        r = side.post('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/>'
                      '<t:FieldURI FieldURI="item:ItemClass"/></t:AdditionalProperties></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="' + fid + '"/></m:ParentFolderIds></m:FindItem>')
        for m in re.finditer(r"<t:ItemClass>([^<]*)</t:ItemClass><t:Subject>(ZZ mtg[^<]*|[A-Za-z]+: ZZ mtg[^<]*)</t:Subject>", r.text):
            rows.append(f"{fid}: {m.group(1)} | {m.group(2)}")
    return sorted(rows)


def fx_delete(side):
    for body in ('<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{FOLDER}"/></m:FolderIds></m:DeleteFolder>',):
        try:
            side.post(side.sub(body))
        except Exception:  # noqa: BLE001
            pass
    for k in ("CAL1", "CON1", "TSK1"):
        if k in side.vars:
            try:
                side.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{side.vars[k]}"/></m:ItemIds></m:DeleteItem>')
            except Exception:  # noqa: BLE001
                pass
    # leftover subfolders from FindFolder runs
    try:
        r = side.post('<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindFolder>')
        for m in re.finditer(r'<t:(?:Folder)><t:FolderId Id="([^"]+)"', r.text):
            pass
    except Exception:  # noqa: BLE001
        pass


# ---------------------------------------------------------------- cases
def F(shape="Default", extra=""):
    return f'<m:FolderShape><t:BaseShape>{shape}</t:BaseShape>{extra}</m:FolderShape>'


def I(shape="Default", extra="", body=""):
    return f'<m:ItemShape><t:BaseShape>{shape}</t:BaseShape>{body}{extra}</m:ItemShape>'


DF = lambda n: f'<t:DistinguishedFolderId Id="{n}"/>'  # noqa: E731

CASES = []


def case(name, body, **kw):
    CASES.append((name, body, kw))


for fid in ["msgfolderroot", "inbox", "drafts", "sentitems", "deleteditems", "outbox", "junkemail", "calendar", "contacts", "tasks", "notes", "journal", "searchfolders", "root", "publicfoldersroot", "recoverableitemsroot", "conversationhistory", "archiveroot", "syncissues", "localfailures", "serverfailures", "conflicts", "voicemail", "recipientcache", "quickcontacts", "imcontactlist", "peopleconnect", "favorites", "scheduled", "yammerroot", "adminauditlogs", "clutter", "inferencedata"]:
    case(f"GetFolder {fid} Default", f'<m:GetFolder>{F()}<m:FolderIds>{DF(fid)}</m:FolderIds></m:GetFolder>')
for fid in ["inbox", "calendar", "contacts", "tasks", "msgfolderroot", "root"]:
    case(f"GetFolder {fid} AllProperties", f'<m:GetFolder>{F("AllProperties")}<m:FolderIds>{DF(fid)}</m:FolderIds></m:GetFolder>')
    case(f"GetFolder {fid} IdOnly", f'<m:GetFolder>{F("IdOnly")}<m:FolderIds>{DF(fid)}</m:FolderIds></m:GetFolder>')
case("GetFolder inbox additional props",
     '<m:GetFolder>' + F("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="folder:DisplayName"/><t:FieldURI FieldURI="folder:TotalCount"/><t:FieldURI FieldURI="folder:UnreadCount"/><t:FieldURI FieldURI="folder:ChildFolderCount"/><t:FieldURI FieldURI="folder:FolderClass"/><t:FieldURI FieldURI="folder:ParentFolderId"/><t:FieldURI FieldURI="folder:EffectiveRights"/><t:FieldURI FieldURI="folder:PermissionSet"/><t:FieldURI FieldURI="folder:ManagedFolderInformation"/><t:FieldURI FieldURI="folder:PolicyTag"/><t:FieldURI FieldURI="folder:ArchiveTag"/><t:FieldURI FieldURI="folder:SearchParameters"/><t:FieldURI FieldURI="folder:DistinguishedFolderId"/></t:AdditionalProperties>') + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>')
case("GetFolder extended props",
     '<m:GetFolder>' + F("IdOnly", '<t:AdditionalProperties><t:ExtendedFieldURI PropertyTag="0x3613" PropertyType="String"/><t:ExtendedFieldURI PropertyTag="0x36D0" PropertyType="Binary"/><t:ExtendedFieldURI PropertyTag="0x3602" PropertyType="Integer"/><t:ExtendedFieldURI PropertyTag="0x3603" PropertyType="Integer"/><t:ExtendedFieldURI PropertyTag="0x6638" PropertyType="Integer"/><t:ExtendedFieldURI DistinguishedPropertySetId="Common" PropertyId="34050" PropertyType="Integer"/><t:ExtendedFieldURI PropertySetId="00062008-0000-0000-C000-000000000046" PropertyName="NoSuch" PropertyType="String"/></t:AdditionalProperties>') + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>')
case("GetFolder by fixture id", '<m:GetFolder>' + F() + '<m:FolderIds><t:FolderId Id="{FOLDER}"/></m:FolderIds></m:GetFolder>')
case("GetFolder bad id", '<m:GetFolder>' + F() + '<m:FolderIds><t:FolderId Id="AAAA"/></m:FolderIds></m:GetFolder>')
case("GetFolder unknown dist id", '<m:GetFolder>' + F() + '<m:FolderIds><t:DistinguishedFolderId Id="nosuch"/></m:FolderIds></m:GetFolder>')
case("GetFolder two", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + DF("nosuchx") + '</m:FolderIds></m:GetFolder>')
case("GetFolder no FolderIds", '<m:GetFolder>' + F() + '</m:GetFolder>')
case("GetFolder no shape", '<m:GetFolder><m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>')
case("GetFolder bad basesshape", '<m:GetFolder><m:FolderShape><t:BaseShape>Bogus</t:BaseShape></m:FolderShape><m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>')
case("GetFolder with Mailbox", '<m:GetFolder>' + F() + '<m:FolderIds><t:DistinguishedFolderId Id="inbox"><t:Mailbox><t:EmailAddress>{SMTP}</t:EmailAddress></t:Mailbox></t:DistinguishedFolderId></m:FolderIds></m:GetFolder>')
case("GetFolder other mailbox", '<m:GetFolder>' + F() + '<m:FolderIds><t:DistinguishedFolderId Id="inbox"><t:Mailbox><t:EmailAddress>nobody@nowhere.example</t:EmailAddress></t:Mailbox></t:DistinguishedFolderId></m:FolderIds></m:GetFolder>')

for trav in ["Shallow", "Deep", "SoftDeleted"]:
    case(f"FindFolder msgfolderroot {trav}", f'<m:FindFolder Traversal="{trav}">{F("IdOnly", "<t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/><t:FieldURI FieldURI=\"folder:FolderClass\"/><t:FieldURI FieldURI=\"folder:TotalCount\"/></t:AdditionalProperties>")}<m:ParentFolderIds>{DF("msgfolderroot")}</m:ParentFolderIds></m:FindFolder>')
case("FindFolder root Shallow default", f'<m:FindFolder Traversal="Shallow">{F()}<m:ParentFolderIds>{DF("root")}</m:ParentFolderIds></m:FindFolder>')
case("FindFolder paging", f'<m:FindFolder Traversal="Shallow">{F("IdOnly", "<t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/></t:AdditionalProperties>")}<m:IndexedPageFolderView MaxEntriesReturned="3" Offset="2" BasePoint="Beginning"/><m:ParentFolderIds><t:FolderId Id="{{FOLDER}}"/></m:ParentFolderIds></m:FindFolder>')
case("FindFolder paging end", f'<m:FindFolder Traversal="Shallow">{F("IdOnly", "<t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/></t:AdditionalProperties>")}<m:IndexedPageFolderView MaxEntriesReturned="2" Offset="0" BasePoint="End"/><m:ParentFolderIds><t:FolderId Id="{{FOLDER}}"/></m:ParentFolderIds></m:FindFolder>')
case("FindFolder restriction", f'<m:FindFolder Traversal="Deep">{F("IdOnly", "<t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/></t:AdditionalProperties>")}<m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="folder:DisplayName"/><t:FieldURIOrConstant><t:Constant Value="ZZEwsDiff"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction><m:ParentFolderIds>{DF("msgfolderroot")}</m:ParentFolderIds></m:FindFolder>')
case("FindFolder contains", f'<m:FindFolder Traversal="Deep">{F("IdOnly", "<t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/></t:AdditionalProperties>")}<m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="folder:DisplayName"/><t:Constant Value="zzewsd"/></t:Contains></m:Restriction><m:ParentFolderIds>{DF("msgfolderroot")}</m:ParentFolderIds></m:FindFolder>')
case("FindFolder bad parent", f'<m:FindFolder Traversal="Shallow">{F()}<m:ParentFolderIds><t:FolderId Id="AAAA"/></m:ParentFolderIds></m:FindFolder>')
case("FindFolder no traversal", f'<m:FindFolder>{F()}<m:ParentFolderIds>{DF("inbox")}</m:ParentFolderIds></m:FindFolder>')
case("FindFolder bad traversal", f'<m:FindFolder Traversal="Sideways">{F()}<m:ParentFolderIds>{DF("inbox")}</m:ParentFolderIds></m:FindFolder>')

case("SyncFolderHierarchy initial", f'<m:SyncFolderHierarchy>{F("IdOnly", "<t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/></t:AdditionalProperties>")}</m:SyncFolderHierarchy>')
case("SyncFolderHierarchy msgfolderroot", f'<m:SyncFolderHierarchy>{F("IdOnly", "<t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/></t:AdditionalProperties>")}<m:SyncFolderId>{DF("msgfolderroot")}</m:SyncFolderId></m:SyncFolderHierarchy>')
case("SyncFolderHierarchy bad state", f'<m:SyncFolderHierarchy>{F("IdOnly")}<m:SyncState>garbage</m:SyncState></m:SyncFolderHierarchy>')
case("SyncFolderItems initial", f'<m:SyncFolderItems>{I("IdOnly", "<t:AdditionalProperties><t:FieldURI FieldURI=\"item:Subject\"/></t:AdditionalProperties>")}<m:SyncFolderId><t:FolderId Id="{{FOLDER}}"/></m:SyncFolderId><m:MaxChangesReturned>2</m:MaxChangesReturned></m:SyncFolderItems>')
case("SyncFolderItems default shape", f'<m:SyncFolderItems>{I("Default")}<m:SyncFolderId><t:FolderId Id="{{FOLDER}}"/></m:SyncFolderId><m:MaxChangesReturned>10</m:MaxChangesReturned></m:SyncFolderItems>')
case("SyncFolderItems ignore", f'<m:SyncFolderItems>{I("IdOnly")}<m:SyncFolderId><t:FolderId Id="{{FOLDER}}"/></m:SyncFolderId><m:Ignore><t:ItemId Id="{{MSG1}}"/></m:Ignore><m:MaxChangesReturned>10</m:MaxChangesReturned></m:SyncFolderItems>')
case("SyncFolderItems bad state", f'<m:SyncFolderItems>{I("IdOnly")}<m:SyncFolderId><t:FolderId Id="{{FOLDER}}"/></m:SyncFolderId><m:SyncState>xx</m:SyncState><m:MaxChangesReturned>10</m:MaxChangesReturned></m:SyncFolderItems>')
case("SyncFolderItems max 0", f'<m:SyncFolderItems>{I("IdOnly")}<m:SyncFolderId><t:FolderId Id="{{FOLDER}}"/></m:SyncFolderId><m:MaxChangesReturned>0</m:MaxChangesReturned></m:SyncFolderItems>')
case("SyncFolderItems no max", f'<m:SyncFolderItems>{I("IdOnly")}<m:SyncFolderId><t:FolderId Id="{{FOLDER}}"/></m:SyncFolderId></m:SyncFolderItems>')
case("SyncFolderItems max 513", f'<m:SyncFolderItems>{I("IdOnly")}<m:SyncFolderId><t:FolderId Id="{{FOLDER}}"/></m:SyncFolderId><m:MaxChangesReturned>513</m:MaxChangesReturned></m:SyncFolderItems>')

SUBJ = '<t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/><t:FieldURI FieldURI="item:Importance"/></t:AdditionalProperties>'
FI = lambda view, extra="", shape=None, parent="<t:FolderId Id=\"{FOLDER}\"/>", trav="Shallow": f'<m:FindItem Traversal="{trav}">{shape or I("IdOnly", SUBJ)}{view}{extra}<m:ParentFolderIds>{parent}</m:ParentFolderIds></m:FindItem>'  # noqa: E731
SORT_SUBJ = '<m:SortOrder><t:FieldOrder Order="Ascending"><t:FieldURI FieldURI="item:Subject"/></t:FieldOrder></m:SortOrder>'
SORT_SUBJ_D = '<m:SortOrder><t:FieldOrder Order="Descending"><t:FieldURI FieldURI="item:Subject"/></t:FieldOrder></m:SortOrder>'
case("FindItem indexed", FI('<m:IndexedPageItemView MaxEntriesReturned="2" Offset="0" BasePoint="Beginning"/>', SORT_SUBJ))
case("FindItem indexed offset", FI('<m:IndexedPageItemView MaxEntriesReturned="2" Offset="1" BasePoint="Beginning"/>', SORT_SUBJ))
case("FindItem indexed end", FI('<m:IndexedPageItemView MaxEntriesReturned="2" Offset="0" BasePoint="End"/>', SORT_SUBJ))
case("FindItem indexed past end", FI('<m:IndexedPageItemView MaxEntriesReturned="2" Offset="10" BasePoint="Beginning"/>', SORT_SUBJ))
case("FindItem indexed desc", FI('<m:IndexedPageItemView MaxEntriesReturned="5" Offset="0" BasePoint="Beginning"/>', SORT_SUBJ_D))
case("FindItem fractional", FI('<m:FractionalPageItemView Numerator="1" Denominator="3"/>', SORT_SUBJ))
case("FindItem no view", FI('', ''))
case("FindItem max 0", FI('<m:IndexedPageItemView MaxEntriesReturned="0" Offset="0" BasePoint="Beginning"/>', SORT_SUBJ))
case("FindItem negative offset", FI('<m:IndexedPageItemView MaxEntriesReturned="2" Offset="-1" BasePoint="Beginning"/>', SORT_SUBJ))
case("FindItem restriction equals", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '<m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="item:Subject"/><t:FieldURIOrConstant><t:Constant Value="ZZ beta"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction>' + SORT_SUBJ))
case("FindItem restriction importance", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '<m:Restriction><t:IsGreaterThan><t:FieldURI FieldURI="item:Importance"/><t:FieldURIOrConstant><t:Constant Value="Normal"/></t:FieldURIOrConstant></t:IsGreaterThan></m:Restriction>' + SORT_SUBJ))
case("FindItem restriction contains", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '<m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/><t:Constant Value="ALPHA"/></t:Contains></m:Restriction>' + SORT_SUBJ))
case("FindItem restriction prefixed", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '<m:Restriction><t:Contains ContainmentMode="Prefixed" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/><t:Constant Value="zz g"/></t:Contains></m:Restriction>' + SORT_SUBJ))
case("FindItem restriction and/or/not", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '<m:Restriction><t:And><t:Not><t:IsEqualTo><t:FieldURI FieldURI="item:Subject"/><t:FieldURIOrConstant><t:Constant Value="ZZ beta"/></t:FieldURIOrConstant></t:IsEqualTo></t:Not><t:Or><t:Exists><t:FieldURI FieldURI="item:Subject"/></t:Exists><t:IsEqualTo><t:FieldURI FieldURI="message:IsRead"/><t:FieldURIOrConstant><t:Constant Value="false"/></t:FieldURIOrConstant></t:IsEqualTo></t:Or></t:And></m:Restriction>' + SORT_SUBJ))
case("FindItem restriction bad field", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '<m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="item:Bogus"/><t:FieldURIOrConstant><t:Constant Value="x"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction>'))
case("FindItem restriction bool", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '<m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="message:IsRead"/><t:FieldURIOrConstant><t:Constant Value="maybe"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction>'))
case("FindItem querystring", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '', parent='<t:FolderId Id="{FOLDER}"/>').replace('</m:ParentFolderIds>', '</m:ParentFolderIds><m:QueryString>subject:beta</m:QueryString>'))
case("FindItem default shape", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', SORT_SUBJ, shape=I("Default")))
case("FindItem allproperties", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', SORT_SUBJ, shape=I("AllProperties")))
case("FindItem grouped", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '<m:GroupBy Order="Ascending"><t:FieldURI FieldURI="item:Importance"/><t:AggregateOn Aggregate="Maximum"><t:FieldURI FieldURI="item:Subject"/></t:AggregateOn></m:GroupBy>'))
case("FindItem calendarview", f'<m:FindItem Traversal="Shallow">{I("IdOnly", "<t:AdditionalProperties><t:FieldURI FieldURI=\"item:Subject\"/><t:FieldURI FieldURI=\"calendar:Start\"/><t:FieldURI FieldURI=\"calendar:End\"/><t:FieldURI FieldURI=\"calendar:Location\"/></t:AdditionalProperties>")}<m:CalendarView StartDate="2031-03-01T00:00:00Z" EndDate="2031-03-31T00:00:00Z"/><m:ParentFolderIds>{DF("calendar")}</m:ParentFolderIds></m:FindItem>')
case("FindItem calendarview default", f'<m:FindItem Traversal="Shallow">{I("Default")}<m:CalendarView StartDate="2031-03-01T00:00:00Z" EndDate="2031-03-31T00:00:00Z"/><m:ParentFolderIds>{DF("calendar")}</m:ParentFolderIds></m:FindItem>')
case("FindItem calendarview max", f'<m:FindItem Traversal="Shallow">{I("IdOnly")}<m:CalendarView MaxEntriesReturned="1" StartDate="2031-03-01T00:00:00Z" EndDate="2031-03-31T00:00:00Z"/><m:ParentFolderIds>{DF("calendar")}</m:ParentFolderIds></m:FindItem>')
case("FindItem calendarview end<start", f'<m:FindItem Traversal="Shallow">{I("IdOnly")}<m:CalendarView StartDate="2031-03-31T00:00:00Z" EndDate="2031-03-01T00:00:00Z"/><m:ParentFolderIds>{DF("calendar")}</m:ParentFolderIds></m:FindItem>')
case("FindItem calendarview in inbox", f'<m:FindItem Traversal="Shallow">{I("IdOnly")}<m:CalendarView StartDate="2031-03-01T00:00:00Z" EndDate="2031-03-31T00:00:00Z"/><m:ParentFolderIds><t:FolderId Id="{{FOLDER}}"/></m:ParentFolderIds></m:FindItem>')
case("FindItem contacts", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '', shape=I("Default"), parent=DF("contacts")))
case("FindItem contactsview", f'<m:FindItem Traversal="Shallow">{I("IdOnly", "<t:AdditionalProperties><t:FieldURI FieldURI=\"contacts:DisplayName\"/><t:FieldURI FieldURI=\"contacts:EmailAddress1\"/><t:FieldURI FieldURI=\"contacts:MobilePhone\"/></t:AdditionalProperties>")}<m:ContactsView InitialName="A" FinalName="Z"/><m:ParentFolderIds>{DF("contacts")}</m:ParentFolderIds></m:FindItem>')
case("FindItem tasks", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '', shape=I("Default"), parent=DF("tasks")))
case("FindItem bad parent", FI('', '', parent='<t:FolderId Id="AAAA"/>'))
case("FindItem deep", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', SORT_SUBJ, parent=DF("inbox"), trav="Deep"))
case("FindItem associated", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '', parent='<t:FolderId Id="{FOLDER}"/>', trav="Associated"))
case("FindItem softdeleted", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '', parent='<t:FolderId Id="{FOLDER}"/>', trav="SoftDeleted"))
case("FindItem sort two", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '<m:SortOrder><t:FieldOrder Order="Descending"><t:FieldURI FieldURI="item:Importance"/></t:FieldOrder><t:FieldOrder Order="Ascending"><t:FieldURI FieldURI="item:Subject"/></t:FieldOrder></m:SortOrder>'))
case("FindItem sort extended", FI('<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>', '<m:SortOrder><t:FieldOrder Order="Ascending"><t:ExtendedFieldURI PropertyTag="0x0037" PropertyType="String"/></t:FieldOrder></m:SortOrder>'))
# variants that find out what the sort / SoftDeleted answers above depend on
IDX = '<m:IndexedPageItemView MaxEntriesReturned="10" Offset="0" BasePoint="Beginning"/>'
case("FindItem sort extended int", FI(IDX, '<m:SortOrder><t:FieldOrder Order="Ascending"><t:ExtendedFieldURI PropertyTag="0x0E08" PropertyType="Integer"/></t:FieldOrder></m:SortOrder>'))
case("FindItem sort extended named", FI(IDX, '<m:SortOrder><t:FieldOrder Order="Ascending"><t:ExtendedFieldURI DistinguishedPropertySetId="PublicStrings" PropertyName="zzsort" PropertyType="String"/></t:FieldOrder></m:SortOrder>'))
case("FindItem sort extended subject tag", FI(IDX, '<m:SortOrder><t:FieldOrder Order="Ascending"><t:ExtendedFieldURI PropertyTag="0x0037" PropertyType="String"/></t:FieldOrder><t:FieldOrder Order="Ascending"><t:FieldURI FieldURI="item:Subject"/></t:FieldOrder></m:SortOrder>'))
case("FindItem softdeleted noview", FI('', '', parent='<t:FolderId Id="{FOLDER}"/>', trav="SoftDeleted"))
case("FindItem softdeleted inbox", FI(IDX, '', parent=DF("inbox"), trav="SoftDeleted"))

GI = lambda ids, shape: f'<m:GetItem>{shape}<m:ItemIds>{ids}</m:ItemIds></m:GetItem>'  # noqa: E731
M1 = '<t:ItemId Id="{MSG1}"/>'
case("GetItem msg idonly", GI(M1, I("IdOnly")))
# The stored message size (PidTagMessageSize): item:Size and 0x0E08 are the same value as the lab reports.
case("GetItem msg size", GI(M1, I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="item:Size"/><t:ExtendedFieldURI PropertyTag="0x0E08" PropertyType="Integer"/></t:AdditionalProperties>')))
# GetUserPhoto: a mailbox with no photo (HTTP 404 with a success body), bad size / type / address.
_GUP = '<m:GetUserPhoto><m:Email>{OTHER}</m:Email>{x}</m:GetUserPhoto>'
case("GetUserPhoto none", _GUP.replace("{x}", "<m:SizeRequested>HR96x96</m:SizeRequested>"))
case("GetUserPhoto default size", _GUP.replace("{x}", ""))
case("GetUserPhoto profile header", _GUP.replace("{x}", "<m:TypeRequested>ProfileHeaderPhoto</m:TypeRequested>"))
case("GetUserPhoto bad type", _GUP.replace("{x}", "<m:TypeRequested>Bogus</m:TypeRequested>"))
case("GetUserPhoto bad size", _GUP.replace("{x}", "<m:SizeRequested>HR1024x1024</m:SizeRequested>"))
case("GetUserPhoto bad email", '<m:GetUserPhoto><m:Email>nobody</m:Email></m:GetUserPhoto>')
case("GetItem msg default", GI(M1, I("Default")))
case("GetItem msg allproperties", GI(M1, I("AllProperties")))
case("GetItem msg default text", GI(M1, I("Default", '', '<t:BodyType>Text</t:BodyType>')))
case("GetItem msg default html", GI(M1, I("Default", '', '<t:BodyType>HTML</t:BodyType>')))
case("GetItem msg best", GI(M1, I("Default", '', '<t:BodyType>Best</t:BodyType>')))
case("GetItem msg mime", GI(M1, I("IdOnly", '', '<t:IncludeMimeContent>true</t:IncludeMimeContent>')))
case("GetItem msg filterhtml", GI(M1, I("Default", '', '<t:FilterHtmlContent>true</t:FilterHtmlContent><t:BodyType>HTML</t:BodyType>')))
case("GetItem msg convertcss", GI(M1, I("Default", '', '<t:ConvertHtmlCodePageToUTF8>true</t:ConvertHtmlCodePageToUTF8>')))
case("GetItem msg add props", GI(M1, I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/><t:FieldURI FieldURI="item:Body"/><t:FieldURI FieldURI="item:UniqueBody"/><t:FieldURI FieldURI="item:NormalizedBody"/><t:FieldURI FieldURI="item:Attachments"/><t:FieldURI FieldURI="item:HasAttachments"/><t:FieldURI FieldURI="item:Size"/><t:FieldURI FieldURI="item:Categories"/><t:FieldURI FieldURI="item:Sensitivity"/><t:FieldURI FieldURI="item:InternetMessageHeaders"/><t:FieldURI FieldURI="item:DisplayTo"/><t:FieldURI FieldURI="item:DisplayCc"/><t:FieldURI FieldURI="item:Flag"/><t:FieldURI FieldURI="item:EffectiveRights"/><t:FieldURI FieldURI="item:ItemClass"/><t:FieldURI FieldURI="item:ParentFolderId"/><t:FieldURI FieldURI="item:ConversationId"/><t:FieldURI FieldURI="item:Preview"/><t:FieldURI FieldURI="item:TextBody"/><t:FieldURI FieldURI="message:From"/><t:FieldURI FieldURI="message:Sender"/><t:FieldURI FieldURI="message:ToRecipients"/><t:FieldURI FieldURI="message:IsRead"/><t:FieldURI FieldURI="message:IsDraft"/><t:FieldURI FieldURI="message:ReceivedBy"/><t:FieldURI FieldURI="message:ConversationTopic"/><t:FieldURI FieldURI="message:InternetMessageId"/></t:AdditionalProperties>')))
case("GetItem msg extended", GI(M1, I("IdOnly", '<t:AdditionalProperties><t:ExtendedFieldURI PropertyTag="0x0E08" PropertyType="Integer"/><t:ExtendedFieldURI PropertyTag="0x001A" PropertyType="String"/><t:ExtendedFieldURI PropertyTag="0x0E1B" PropertyType="Boolean"/><t:ExtendedFieldURI DistinguishedPropertySetId="Common" PropertyId="34070" PropertyType="Integer"/><t:ExtendedFieldURI PropertyTag="0x1000" PropertyType="String"/><t:ExtendedFieldURI PropertyTag="0x0FFF" PropertyType="Binary"/></t:AdditionalProperties>')))
case("GetItem two + bad", GI(M1 + '<t:ItemId Id="AAAA"/>', I("IdOnly")))
case("GetItem bad id", GI('<t:ItemId Id="AAAA"/>', I("IdOnly")))
case("GetItem empty id", GI('<t:ItemId Id=""/>', I("IdOnly")))
case("GetItem folder id as item", GI('<t:ItemId Id="{FOLDER}"/>', I("IdOnly")))
case("GetItem no ids", f'<m:GetItem>{I("IdOnly")}</m:GetItem>')
case("GetItem cal default", GI('<t:ItemId Id="{CAL1}"/>', I("Default")))
case("GetItem cal allproperties", GI('<t:ItemId Id="{CAL1}"/>', I("AllProperties")))
case("GetItem cal props", GI('<t:ItemId Id="{CAL1}"/>', I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="calendar:Start"/><t:FieldURI FieldURI="calendar:End"/><t:FieldURI FieldURI="calendar:IsAllDayEvent"/><t:FieldURI FieldURI="calendar:LegacyFreeBusyStatus"/><t:FieldURI FieldURI="calendar:Location"/><t:FieldURI FieldURI="calendar:CalendarItemType"/><t:FieldURI FieldURI="calendar:MyResponseType"/><t:FieldURI FieldURI="calendar:Organizer"/><t:FieldURI FieldURI="calendar:Duration"/><t:FieldURI FieldURI="calendar:TimeZone"/><t:FieldURI FieldURI="calendar:StartTimeZone"/><t:FieldURI FieldURI="calendar:EndTimeZone"/><t:FieldURI FieldURI="calendar:AppointmentSequenceNumber"/><t:FieldURI FieldURI="calendar:AppointmentState"/><t:FieldURI FieldURI="calendar:UID"/><t:FieldURI FieldURI="calendar:IsMeeting"/><t:FieldURI FieldURI="calendar:IsRecurring"/><t:FieldURI FieldURI="calendar:IsOnlineMeeting"/><t:FieldURI FieldURI="calendar:AllowNewTimeProposal"/><t:FieldURI FieldURI="calendar:ConferenceType"/></t:AdditionalProperties>')))
case("GetItem contact default", GI('<t:ItemId Id="{CON1}"/>', I("Default")))
case("GetItem contact allproperties", GI('<t:ItemId Id="{CON1}"/>', I("AllProperties")))
case("GetItem task default", GI('<t:ItemId Id="{TSK1}"/>', I("Default")))
case("GetItem task allproperties", GI('<t:ItemId Id="{TSK1}"/>', I("AllProperties")))
MTG_PROPS = ("meeting:AssociatedCalendarItemId", "meeting:IsDelegated", "meeting:IsOutOfDate", "meeting:HasBeenProcessed", "meeting:ResponseType", "meetingRequest:MeetingRequestType",
             "meetingRequest:IntendedFreeBusyStatus", "meetingRequest:ChangeHighlights", "calendar:Start", "calendar:End", "calendar:Location", "calendar:Organizer",
             "calendar:RequiredAttendees", "calendar:OptionalAttendees", "calendar:Resources", "calendar:IsAllDayEvent", "calendar:LegacyFreeBusyStatus", "calendar:Duration",
             "calendar:TimeZone", "calendar:StartTimeZone", "calendar:EndTimeZone", "calendar:AppointmentSequenceNumber", "calendar:AppointmentState", "calendar:UID",
             "calendar:IsRecurring", "calendar:CalendarItemType", "calendar:ConflictingMeetingCount", "calendar:AdjacentMeetingCount", "calendar:ConferenceType",
             "calendar:IsOnlineMeeting", "calendar:IsResponseRequested", "calendar:IsMeeting", "calendar:IsCancelled", "calendar:MeetingRequestWasSent", "calendar:IsOrganizer",
             "calendar:RecurrenceId", "calendar:DateTimeStamp", "calendar:AllowNewTimeProposal", "calendar:AppointmentReplyTime", "calendar:AppointmentReplyName", "calendar:AttendeeCounts", "item:IconIndex", "item:InternetMessageHeaders", "item:IsUnmodified",
             "calendar:MyResponseType", "item:NormalizedBody", "item:Body", "item:UniqueBody", "item:ReminderIsSet", "item:ReminderMinutesBeforeStart", "item:ResponseObjects",
             "item:DisplayTo", "message:Sender", "message:ToRecipients", "message:From", "message:ReceivedBy", "message:ReceivedRepresenting", "message:IsResponseRequested")
MTG_ADD = "<t:AdditionalProperties>" + "".join(f'<t:FieldURI FieldURI="{u}"/>' for u in MTG_PROPS) + "</t:AdditionalProperties>"
for _nm, _var, _o in (("request", "MREQ", True), ("response", "MRESP", False), ("cancellation", "MCAN", True)):
    case(f"GetItem meeting {_nm} allproperties", GI('<t:ItemId Id="{%s}"/>' % _var, I("AllProperties")), other=_o)
    case(f"GetItem meeting {_nm} default", GI('<t:ItemId Id="{%s}"/>' % _var, I("Default")), other=_o)
    case(f"GetItem meeting {_nm} props", GI('<t:ItemId Id="{%s}"/>' % _var, I("IdOnly", MTG_ADD)), other=_o)
    case(f"FindItem meeting {_nm}", '<m:FindItem Traversal="Shallow">' + I("AllProperties") + '<m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>', other=_o)
case("GetItem delivered message allproperties", GI('<t:ItemId Id="{MPLAIN}"/>', I("AllProperties")), other=True)
case("GetItem delivered message props", GI('<t:ItemId Id="{MPLAIN}"/>', I("IdOnly", MTG_ADD)), other=True)
case("GetItem task doittime", GI('<t:ItemId Id="{TSK1}"/>', I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="task:DoItTime"/></t:AdditionalProperties>')))
case("GetItem unsupported field", GI(M1, I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="calendar:Start"/></t:AdditionalProperties>')))
case("GetItem bad field", GI(M1, I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="item:Nope"/></t:AdditionalProperties>')))
case("GetItem bad bodytype", GI(M1, I("Default", '', '<t:BodyType>Rtf</t:BodyType>')))
case("GetItem mimecontent contact", GI('<t:ItemId Id="{CON1}"/>', I("IdOnly", '', '<t:IncludeMimeContent>true</t:IncludeMimeContent>')))
case("GetItem mimecontent cal", GI('<t:ItemId Id="{CAL1}"/>', I("IdOnly", '', '<t:IncludeMimeContent>true</t:IncludeMimeContent>')))
case("GetItem with attachment props", GI(M1, I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="item:Attachments"/></t:AdditionalProperties>')))

case("GetAttachment", '<m:GetAttachment><m:AttachmentIds><t:AttachmentId Id="{ATT1}"/></m:AttachmentIds></m:GetAttachment>')
case("GetAttachment bad id", '<m:GetAttachment><m:AttachmentIds><t:AttachmentId Id="AAAA"/></m:AttachmentIds></m:GetAttachment>')
case("GetAttachment shape", '<m:GetAttachment><m:AttachmentShape><t:IncludeMimeContent>true</t:IncludeMimeContent></m:AttachmentShape><m:AttachmentIds><t:AttachmentId Id="{ATT1}"/></m:AttachmentIds></m:GetAttachment>')
case("GetAttachment no ids", '<m:GetAttachment/>')

case("ResolveNames self", '<m:ResolveNames ReturnFullContactData="true" SearchScope="ActiveDirectory"><m:UnresolvedEntry>{LOCALPART}</m:UnresolvedEntry></m:ResolveNames>')
case("ResolveNames none", '<m:ResolveNames ReturnFullContactData="false" SearchScope="ActiveDirectory"><m:UnresolvedEntry>zzqqnobody</m:UnresolvedEntry></m:ResolveNames>')
case("ResolveNames contacts", '<m:ResolveNames ReturnFullContactData="true" SearchScope="ContactsActiveDirectory"><m:UnresolvedEntry>Zed</m:UnresolvedEntry></m:ResolveNames>')
case("ResolveNames contacts only", '<m:ResolveNames ReturnFullContactData="true" SearchScope="Contacts"><m:UnresolvedEntry>Zed</m:UnresolvedEntry></m:ResolveNames>')
case("ResolveNames bad scope", '<m:ResolveNames ReturnFullContactData="true" SearchScope="Bogus"><m:UnresolvedEntry>x</m:UnresolvedEntry></m:ResolveNames>')
case("ResolveNames empty", '<m:ResolveNames ReturnFullContactData="true" SearchScope="ActiveDirectory"><m:UnresolvedEntry></m:UnresolvedEntry></m:ResolveNames>')
case("ResolveNames no attrs", '<m:ResolveNames><m:UnresolvedEntry>x</m:UnresolvedEntry></m:ResolveNames>')
case("ExpandDL unknown", '<m:ExpandDL><m:Mailbox><t:EmailAddress>nosuchdl@example.com</t:EmailAddress></m:Mailbox></m:ExpandDL>')
case("ExpandDL no mailbox", '<m:ExpandDL/>')

case("GetUserOofSettings", '<m:GetUserOofSettingsRequest><t:Mailbox><t:Address>{SMTP}</t:Address></t:Mailbox></m:GetUserOofSettingsRequest>')
case("GetUserOofSettings other", '<m:GetUserOofSettingsRequest><t:Mailbox><t:Address>nobody@nowhere.example</t:Address></t:Mailbox></m:GetUserOofSettingsRequest>')
case("SetUserOofSettings", '<m:SetUserOofSettingsRequest><t:Mailbox><t:Address>{SMTP}</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Scheduled</t:OofState><t:ExternalAudience>Known</t:ExternalAudience><t:Duration><t:StartTime>{OOF_START}</t:StartTime><t:EndTime>{OOF_END}</t:EndTime></t:Duration><t:InternalReply><t:Message>in</t:Message></t:InternalReply><t:ExternalReply><t:Message>out</t:Message></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettingsRequest>')
case("GetUserOofSettings after set", '<m:GetUserOofSettingsRequest><t:Mailbox><t:Address>{SMTP}</t:Address></t:Mailbox></m:GetUserOofSettingsRequest>')
case("SetUserOofSettings bad duration", '<m:SetUserOofSettingsRequest><t:Mailbox><t:Address>{SMTP}</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Scheduled</t:OofState><t:ExternalAudience>All</t:ExternalAudience><t:Duration><t:StartTime>{OOF_END}</t:StartTime><t:EndTime>{OOF_START}</t:EndTime></t:Duration></t:UserOofSettings></m:SetUserOofSettingsRequest>')
case("SetUserOofSettings disabled", '<m:SetUserOofSettingsRequest><t:Mailbox><t:Address>{SMTP}</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Disabled</t:OofState><t:ExternalAudience>None</t:ExternalAudience></t:UserOofSettings></m:SetUserOofSettingsRequest>')
case("GetUserOofSettings final", '<m:GetUserOofSettingsRequest><t:Mailbox><t:Address>{SMTP}</t:Address></t:Mailbox></m:GetUserOofSettingsRequest>')

case("GetUserAvailability", '<m:GetUserAvailabilityRequest><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>10</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>0</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>4</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>{SMTP}</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType><t:ExcludeConflicts>false</t:ExcludeConflicts></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2031-03-04T00:00:00</t:StartTime><t:EndTime>2031-03-05T00:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>30</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>DetailedMerged</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailabilityRequest>')
case("GetUserAvailability freebusy", '<m:GetUserAvailabilityRequest><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>10</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>0</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>4</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>{SMTP}</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType><t:ExcludeConflicts>false</t:ExcludeConflicts></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2031-03-04T00:00:00</t:StartTime><t:EndTime>2031-03-05T00:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>60</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>FreeBusy</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailabilityRequest>')
case("GetUserAvailability unknown", '<m:GetUserAvailabilityRequest><t:TimeZone><t:Bias>0</t:Bias><t:StandardTime><t:Bias>0</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>10</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime><t:DaylightTime><t:Bias>0</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>4</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone><m:MailboxDataArray><t:MailboxData><t:Email><t:Address>nobody@nowhere.example</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType><t:ExcludeConflicts>false</t:ExcludeConflicts></t:MailboxData></m:MailboxDataArray><t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>2031-03-04T00:00:00</t:StartTime><t:EndTime>2031-03-05T00:00:00</t:EndTime></t:TimeWindow><t:MergedFreeBusyIntervalInMinutes>30</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>FreeBusy</t:RequestedView></t:FreeBusyViewOptions></m:GetUserAvailabilityRequest>')
case("GetMailTips", '<m:GetMailTips><m:SendingAs><t:EmailAddress>{SMTP}</t:EmailAddress></m:SendingAs><m:Recipients><t:Mailbox><t:EmailAddress>{SMTP}</t:EmailAddress></t:Mailbox></m:Recipients><m:MailTipsRequested>All</m:MailTipsRequested></m:GetMailTips>')
case("GetMailTips unknown", '<m:GetMailTips><m:SendingAs><t:EmailAddress>{SMTP}</t:EmailAddress></m:SendingAs><m:Recipients><t:Mailbox><t:EmailAddress>nobody@nowhere.example</t:EmailAddress></t:Mailbox></m:Recipients><m:MailTipsRequested>OutOfOfficeMessage MailboxFullStatus</m:MailTipsRequested></m:GetMailTips>')
case("GetRoomLists", '<m:GetRoomLists/>')
case("GetRooms", '<m:GetRooms><m:RoomList><t:EmailAddress>nolist@example.com</t:EmailAddress></m:RoomList></m:GetRooms>')
case("GetServerTimeZones", '<m:GetServerTimeZones ReturnFullTimeZoneData="false"><m:Ids><t:Id>W. Europe Standard Time</t:Id><t:Id>Pacific Standard Time</t:Id></m:Ids></m:GetServerTimeZones>')
case("GetServerTimeZones full", '<m:GetServerTimeZones ReturnFullTimeZoneData="true"><m:Ids><t:Id>W. Europe Standard Time</t:Id></m:Ids></m:GetServerTimeZones>')
case("GetServerTimeZones bad", '<m:GetServerTimeZones ReturnFullTimeZoneData="false"><m:Ids><t:Id>Nowhere</t:Id></m:Ids></m:GetServerTimeZones>')
case("GetUserConfiguration", '<m:GetUserConfiguration><m:UserConfigurationName Name="Calendar"><t:DistinguishedFolderId Id="calendar"/></m:UserConfigurationName><m:UserConfigurationProperties>All</m:UserConfigurationProperties></m:GetUserConfiguration>')
case("GetUserConfiguration none", '<m:GetUserConfiguration><m:UserConfigurationName Name="NoSuchConfig"><t:DistinguishedFolderId Id="inbox"/></m:UserConfigurationName><m:UserConfigurationProperties>All</m:UserConfigurationProperties></m:GetUserConfiguration>')
case("GetInboxRules", '<m:GetInboxRules/>')
case("GetDelegate", '<m:GetDelegate IncludePermissions="true"><m:Mailbox><t:EmailAddress>{SMTP}</t:EmailAddress></m:Mailbox></m:GetDelegate>')
case("GetPasswordExpirationDate", '<m:GetPasswordExpirationDate><m:MailboxSmtpAddress>{SMTP}</m:MailboxSmtpAddress></m:GetPasswordExpirationDate>')
case("GetPasswordExpirationDate none", '<m:GetPasswordExpirationDate/>')
case("ConvertId", '<m:ConvertId DestinationFormat="HexEntryId"><m:SourceIds><t:AlternateId Format="EwsId" Id="{FOLDER}" Mailbox="{SMTP}"/></m:SourceIds></m:ConvertId>')
case("ConvertId ews->ews", '<m:ConvertId DestinationFormat="EwsId"><m:SourceIds><t:AlternateId Format="EwsId" Id="{FOLDER}" Mailbox="{SMTP}"/></m:SourceIds></m:ConvertId>')
case("ConvertId bad", '<m:ConvertId DestinationFormat="EwsLegacyId"><m:SourceIds><t:AlternateId Format="EwsId" Id="AAAA" Mailbox="{SMTP}"/></m:SourceIds></m:ConvertId>')
case("ConvertId bad format", '<m:ConvertId DestinationFormat="Bogus"><m:SourceIds><t:AlternateId Format="EwsId" Id="AAAA" Mailbox="{SMTP}"/></m:SourceIds></m:ConvertId>')
case("MarkAllItemsAsRead", '<m:MarkAllItemsAsRead><m:ReadFlag>true</m:ReadFlag><m:SuppressReadReceipts>true</m:SuppressReadReceipts><m:FolderIds><t:FolderId Id="{FOLDER}"/></m:FolderIds></m:MarkAllItemsAsRead>')
case("GetFolder fixture counts", '<m:GetFolder>' + F("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="folder:TotalCount"/><t:FieldURI FieldURI="folder:UnreadCount"/></t:AdditionalProperties>') + '<m:FolderIds><t:FolderId Id="{FOLDER}"/></m:FolderIds></m:GetFolder>')

# subscription
case("Subscribe pull", '<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:FolderId Id="{FOLDER}"/></t:FolderIds><t:EventTypes><t:EventType>NewMailEvent</t:EventType><t:EventType>CreatedEvent</t:EventType><t:EventType>ModifiedEvent</t:EventType></t:EventTypes><t:Timeout>5</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>', capture="SUB")
case("GetEvents", '<m:GetEvents><m:SubscriptionId>{SUB}</m:SubscriptionId><m:Watermark>{SUBWM}</m:Watermark></m:GetEvents>')
case("Unsubscribe", '<m:Unsubscribe><m:SubscriptionId>{SUB}</m:SubscriptionId></m:Unsubscribe>')
case("Unsubscribe again", '<m:Unsubscribe><m:SubscriptionId>{SUB}</m:SubscriptionId></m:Unsubscribe>')
case("Subscribe timeout 0", '<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:FolderId Id="{FOLDER}"/></t:FolderIds><t:EventTypes><t:EventType>CreatedEvent</t:EventType></t:EventTypes><t:Timeout>0</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>')
case("Subscribe timeout 1500", '<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:FolderId Id="{FOLDER}"/></t:FolderIds><t:EventTypes><t:EventType>CreatedEvent</t:EventType></t:EventTypes><t:Timeout>1500</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>')
case("Subscribe no events", '<m:Subscribe><m:PullSubscriptionRequest><t:FolderIds><t:FolderId Id="{FOLDER}"/></t:FolderIds><t:Timeout>5</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>')

# write ops
case("CreateItem message save", '<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>ZZ draft</t:Subject><t:Body BodyType="HTML">&lt;b&gt;hi&lt;/b&gt;</t:Body><t:ToRecipients><t:Mailbox><t:EmailAddress>zzrcpt@zz.example.org</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>', capture="DRAFT")
case("UpdateItem draft", '<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{DRAFT}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:Message><t:Subject>ZZ draft2</t:Subject></t:Message></t:SetItemField><t:SetItemField><t:FieldURI FieldURI="item:Importance"/><t:Message><t:Importance>High</t:Importance></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("UpdateItem delete field", '<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{DRAFT}"/><t:Updates><t:DeleteItemField><t:FieldURI FieldURI="item:Importance"/></t:DeleteItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("UpdateItem append body", '<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{DRAFT}"/><t:Updates><t:AppendToItemField><t:FieldURI FieldURI="item:Body"/><t:Message><t:Body BodyType="HTML">&lt;i&gt;more&lt;/i&gt;</t:Body></t:Message></t:AppendToItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("UpdateItem readonly field", '<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{DRAFT}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:DateTimeSent"/><t:Message><t:DateTimeSent>2031-01-01T00:00:00Z</t:DateTimeSent></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("UpdateItem no updates", '<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{DRAFT}"/><t:Updates/></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("UpdateItem no resolution", '<m:UpdateItem MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{DRAFT}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:Message><t:Subject>ZZ x</t:Subject></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("UpdateItem stale changekey", '<m:UpdateItem ConflictResolution="NeverOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{DRAFT}" ChangeKey="{MSG1CK}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:Message><t:Subject>ZZ x</t:Subject></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("UpdateItem isread", '<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{MSG2}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="message:IsRead"/><t:Message><t:IsRead>true</t:IsRead></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("UpdateItem wrong class field", '<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{MSG2}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="calendar:Location"/><t:CalendarItem><t:Location>x</t:Location></t:CalendarItem></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("UpdateItem extended prop", '<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{MSG2}"/><t:Updates><t:SetItemField><t:ExtendedFieldURI DistinguishedPropertySetId="PublicStrings" PropertyName="zzprop" PropertyType="String"/><t:Message><t:ExtendedProperty><t:ExtendedFieldURI DistinguishedPropertySetId="PublicStrings" PropertyName="zzprop" PropertyType="String"/><t:Value>v1</t:Value></t:ExtendedProperty></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("GetItem ext after update", GI('<t:ItemId Id="{MSG2}"/>', I("IdOnly", '<t:AdditionalProperties><t:ExtendedFieldURI DistinguishedPropertySetId="PublicStrings" PropertyName="zzprop" PropertyType="String"/><t:FieldURI FieldURI="message:IsRead"/></t:AdditionalProperties>')))
case("CopyItem", '<m:CopyItem><m:ToFolderId><t:DistinguishedFolderId Id="drafts"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{MSG3}"/></m:ItemIds></m:CopyItem>', capture="COPY")
case("MoveItem same folder", '<m:MoveItem><m:ToFolderId><t:DistinguishedFolderId Id="drafts"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{COPY}"/></m:ItemIds></m:MoveItem>')
case("MoveItem", '<m:MoveItem><m:ToFolderId><t:FolderId Id="{FOLDER}"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{COPY}"/></m:ItemIds></m:MoveItem>', capture="MOVED")
case("MoveItem bad", '<m:MoveItem><m:ToFolderId><t:DistinguishedFolderId Id="drafts"/></m:ToFolderId><m:ItemIds><t:ItemId Id="AAAA"/></m:ItemIds></m:MoveItem>')
case("MoveItem to nonexistent", '<m:MoveItem><m:ToFolderId><t:FolderId Id="AAAA"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{MOVED}"/></m:ItemIds></m:MoveItem>')
case("DeleteItem MoveToDeletedItems", '<m:DeleteItem DeleteType="MoveToDeletedItems"><m:ItemIds><t:ItemId Id="{MOVED}"/></m:ItemIds></m:DeleteItem>')
case("DeleteItem again", '<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{MOVED}"/></m:ItemIds></m:DeleteItem>')
case("DeleteItem draft hard", '<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{DRAFT}"/></m:ItemIds></m:DeleteItem>')
case("DeleteItem no type", '<m:DeleteItem><m:ItemIds><t:ItemId Id="{DRAFT}"/></m:ItemIds></m:DeleteItem>')
case("DeleteItem bad type", '<m:DeleteItem DeleteType="Burn"><m:ItemIds><t:ItemId Id="{DRAFT}"/></m:ItemIds></m:DeleteItem>')
case("CreateItem bad disposition", '<m:CreateItem MessageDisposition="Nope"><m:Items><t:Message><t:Subject>ZZ x</t:Subject></t:Message></m:Items></m:CreateItem>')
case("CreateItem no items", '<m:CreateItem MessageDisposition="SaveOnly"/>')
case("CreateItem send no recipients", '<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>ZZ x</t:Subject></t:Message></m:Items></m:CreateItem>')
case("CreateItem unknown element", '<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:Subject>ZZ x</t:Subject><t:Bogus>1</t:Bogus></t:Message></m:Items></m:CreateItem>')
case("CreateItem wrong order", '<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:Body BodyType="Text">b</t:Body><t:Subject>ZZ x</t:Subject></t:Message></m:Items></m:CreateItem>')
case("CreateItem folder not exist", '<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:FolderId Id="AAAA"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>ZZ x</t:Subject></t:Message></m:Items></m:CreateItem>')
case("CreateItem unknown class", '<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:ItemClass>IPM.Bogus.Class</t:ItemClass><t:Subject>ZZ x</t:Subject></t:Message></m:Items></m:CreateItem>')
case("CreateItem message in calendar", '<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>ZZ x</t:Subject></t:Message></m:Items></m:CreateItem>', capture="WEIRD")
case("DeleteItem weird", '<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{WEIRD}"/></m:ItemIds></m:DeleteItem>')
case("CreateItem send", '<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:SavedItemFolderId><t:DistinguishedFolderId Id="sentitems"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>ZZ sent</t:Subject><t:Body BodyType="Text">x</t:Body><t:ToRecipients><t:Mailbox><t:EmailAddress>{SMTP}</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>')
case("SendItem draft", '<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:Subject>ZZ d2</t:Subject><t:ToRecipients><t:Mailbox><t:EmailAddress>{SMTP}</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>', capture="DRAFT2")
case("SendItem", '<m:SendItem SaveItemToFolder="true"><m:ItemIds><t:ItemId Id="{DRAFT2}"/></m:ItemIds><m:SavedItemFolderId><t:DistinguishedFolderId Id="sentitems"/></m:SavedItemFolderId></m:SendItem>')
case("SendItem again", '<m:SendItem SaveItemToFolder="true"><m:ItemIds><t:ItemId Id="{DRAFT2}"/></m:ItemIds></m:SendItem>')
case("SendItem bad", '<m:SendItem SaveItemToFolder="false"><m:ItemIds><t:ItemId Id="AAAA"/></m:ItemIds></m:SendItem>')
case("EmptyFolder", '<m:EmptyFolder DeleteType="HardDelete" DeleteSubFolders="false"><m:FolderIds><t:FolderId Id="{FOLDER}"/></m:FolderIds></m:EmptyFolder>')
case("EmptyFolder no attr", '<m:EmptyFolder><m:FolderIds><t:FolderId Id="{FOLDER}"/></m:FolderIds></m:EmptyFolder>')
case("EmptyFolder bad", '<m:EmptyFolder DeleteType="HardDelete" DeleteSubFolders="false"><m:FolderIds><t:FolderId Id="AAAA"/></m:FolderIds></m:EmptyFolder>')
case("CreateFolder", '<m:CreateFolder><m:ParentFolderId><t:FolderId Id="{FOLDER}"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>ZZ child</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>', capture="CHILD")
case("CreateFolder duplicate", '<m:CreateFolder><m:ParentFolderId><t:FolderId Id="{FOLDER}"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>ZZ child</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>')
case("CreateFolder calendar class", '<m:CreateFolder><m:ParentFolderId><t:FolderId Id="{FOLDER}"/></m:ParentFolderId><m:Folders><t:CalendarFolder><t:DisplayName>ZZ cal</t:DisplayName></t:CalendarFolder></m:Folders></m:CreateFolder>', capture="CHILD2")
case("CreateFolder no name", '<m:CreateFolder><m:ParentFolderId><t:FolderId Id="{FOLDER}"/></m:ParentFolderId><m:Folders><t:Folder/></m:Folders></m:CreateFolder>')
case("CreateFolder under distinguished", '<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="deleteditems"/></m:ParentFolderId><m:Folders><t:Folder><t:DisplayName>ZZ indel</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>', capture="INDEL")
case("FindFolder child state", f'<m:FindFolder Traversal="Shallow">{F("Default")}<m:ParentFolderIds><t:FolderId Id="{{FOLDER}}"/></m:ParentFolderIds></m:FindFolder>')
case("UpdateFolder", '<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:FolderId Id="{CHILD}"/><t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:DisplayName"/><t:Folder><t:DisplayName>ZZ renamed</t:DisplayName></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>')
case("UpdateFolder class", '<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:FolderId Id="{CHILD}"/><t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:FolderClass"/><t:Folder><t:FolderClass>IPF.Note.Zz</t:FolderClass></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>')
case("UpdateFolder readonly", '<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:FolderId Id="{CHILD}"/><t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:TotalCount"/><t:Folder><t:TotalCount>5</t:TotalCount></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>')
case("UpdateFolder rename distinguished", '<m:UpdateFolder><m:FolderChanges><t:FolderChange><t:DistinguishedFolderId Id="inbox"/><t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:DisplayName"/><t:Folder><t:DisplayName>Inbox2</t:DisplayName></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>')
case("MoveFolder", '<m:MoveFolder><m:ToFolderId><t:DistinguishedFolderId Id="drafts"/></m:ToFolderId><m:FolderIds><t:FolderId Id="{CHILD}"/></m:FolderIds></m:MoveFolder>')
case("MoveFolder into self child", '<m:MoveFolder><m:ToFolderId><t:FolderId Id="{CHILD}"/></m:ToFolderId><m:FolderIds><t:FolderId Id="{CHILD}"/></m:FolderIds></m:MoveFolder>')
case("CopyFolder", '<m:CopyFolder><m:ToFolderId><t:DistinguishedFolderId Id="drafts"/></m:ToFolderId><m:FolderIds><t:FolderId Id="{CHILD2}"/></m:FolderIds></m:CopyFolder>')
case("DeleteFolder inbox", '<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:DistinguishedFolderId Id="inbox"/></m:FolderIds></m:DeleteFolder>')
case("DeleteFolder child", '<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{CHILD2}"/></m:FolderIds></m:DeleteFolder>')
case("DeleteFolder bad", '<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="AAAA"/></m:FolderIds></m:DeleteFolder>')
case("DeleteFolder indel", '<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{INDEL}"/></m:FolderIds></m:DeleteFolder>')
case("CreateAttachment bad parent", '<m:CreateAttachment><m:ParentItemId Id="AAAA"/><m:Attachments><t:FileAttachment><t:Name>a</t:Name><t:Content>aA==</t:Content></t:FileAttachment></m:Attachments></m:CreateAttachment>')
case("CreateAttachment item att", '<m:CreateAttachment><m:ParentItemId Id="{MSG2}"/><m:Attachments><t:ItemAttachment><t:Name>emb</t:Name><t:Message><t:Subject>embedded</t:Subject></t:Message></t:ItemAttachment></m:Attachments></m:CreateAttachment>', capture="ATT2", capture_re=r'<t:AttachmentId Id="([^"]+)"')
case("GetAttachment item att", '<m:GetAttachment><m:AttachmentIds><t:AttachmentId Id="{ATT2}"/></m:AttachmentIds></m:GetAttachment>')
case("DeleteAttachment", '<m:DeleteAttachment><m:AttachmentIds><t:AttachmentId Id="{ATT2}"/></m:AttachmentIds></m:DeleteAttachment>')
case("DeleteAttachment again", '<m:DeleteAttachment><m:AttachmentIds><t:AttachmentId Id="{ATT2}"/></m:AttachmentIds></m:DeleteAttachment>')
case("UpdateInboxRules", '<m:UpdateInboxRules><m:RemoveOutlookRuleBlob>false</m:RemoveOutlookRuleBlob><m:Operations><t:CreateRuleOperation><t:Rule><t:DisplayName>ZZ rule</t:DisplayName><t:Priority>1</t:Priority><t:IsEnabled>true</t:IsEnabled><t:Conditions><t:ContainsSubjectStrings><t:String>zzmatch</t:String></t:ContainsSubjectStrings></t:Conditions><t:Actions><t:MarkAsRead>true</t:MarkAsRead></t:Actions></t:Rule></t:CreateRuleOperation></m:Operations></m:UpdateInboxRules>')
case("GetInboxRules after", '<m:GetInboxRules/>', capture="RULE", capture_re=r'<(?:t:)?RuleId>([^<]+)</(?:t:)?RuleId>')
case("UpdateInboxRules delete", '<m:UpdateInboxRules><m:Operations><t:DeleteRuleOperation><t:RuleId>{RULE}</t:RuleId></t:DeleteRuleOperation></m:Operations></m:UpdateInboxRules>')
case("UpdateInboxRules bad", '<m:UpdateInboxRules><m:Operations><t:DeleteRuleOperation><t:RuleId>nonexistent</t:RuleId></t:DeleteRuleOperation></m:Operations></m:UpdateInboxRules>')

# protocol level
case("unknown operation", '<m:NoSuchOperation/>')
case("empty body", '')
case("unknown child of request", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds><m:Bogus/></m:GetFolder>')
case("wrong namespace", '<t:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></t:GetFolder>')
case("RSV 2007", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', version="Exchange2007")
case("RSV 2007_SP1", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', version="Exchange2007_SP1")
case("RSV 2010", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', version="Exchange2010")
case("RSV 2010_SP2", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', version="Exchange2010_SP2")
case("RSV 2013", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', version="Exchange2013")
case("RSV 2016", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', version="Exchange2016")
case("RSV V2018", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', version="V2018_01_08")
case("RSV bogus", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', version="Exchange2099")
case("RSV none", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', version=None)
case("RSV 2007 GetItem mime", GI(M1, I("IdOnly", '', '<t:IncludeMimeContent>true</t:IncludeMimeContent>')), version="Exchange2007_SP1")
case("RSV 2010 GetUserOof", '<m:GetUserOofSettingsRequest><t:Mailbox><t:Address>{SMTP}</t:Address></t:Mailbox></m:GetUserOofSettingsRequest>', version="Exchange2010")
case("RSV 2007 find via FieldURI new", GI(M1, I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="item:Preview"/></t:AdditionalProperties>')), version="Exchange2010")
case("header impersonation", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:ExchangeImpersonation><t:ConnectingSID><t:PrimarySmtpAddress>zznobody@zz.example.org</t:PrimarySmtpAddress></t:ConnectingSID></t:ExchangeImpersonation>')
# the caller's own mailbox: no exception (ImpersonationProcessorBase.ValidateImpersonationRights)
case("header impersonation self", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:ExchangeImpersonation><t:ConnectingSID><t:PrimarySmtpAddress>{SELF}</t:PrimarySmtpAddress></t:ConnectingSID></t:ExchangeImpersonation>')
# an existing mailbox the caller may not impersonate: the lab's second test account (only named in this header, nothing is read
# from it) and exmail's second user
case("header impersonation forbidden", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:ExchangeImpersonation><t:ConnectingSID><t:PrimarySmtpAddress>{OTHER}</t:PrimarySmtpAddress></t:ConnectingSID></t:ExchangeImpersonation>')
case("header mailboxculture", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:MailboxCulture>de-DE</t:MailboxCulture>')
case("header bad mailboxculture", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:MailboxCulture>zz-QQ-nope</t:MailboxCulture>')
case("header timezonecontext", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:TimeZoneContext><t:TimeZoneDefinition Id="Pacific Standard Time"/></t:TimeZoneContext>')
case("header bad timezonecontext", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:TimeZoneContext><t:TimeZoneDefinition Id="Nowhere"/></t:TimeZoneContext>')
case("header unknown", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:Bogus/>')
case("header mustunderstand unknown", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:Bogus s:mustUnderstand="1"/>')
case("header DateTimePrecision", GI('<t:ItemId Id="{CAL1}"/>', I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="item:DateTimeCreated"/></t:AdditionalProperties>')), header='<t:DateTimePrecision>Milliseconds</t:DateTimePrecision>')
case("header ManagementRole", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:ManagementRole><t:UserRoles><t:UserRole>MyBaseOptions</t:UserRole></t:UserRoles></t:ManagementRole>')
case("header SerializedSecurityContext", '<m:GetFolder>' + F() + '<m:FolderIds>' + DF("inbox") + '</m:FolderIds></m:GetFolder>', header='<t:SerializedSecurityContext><t:UserSid>S-1-5-21-1-2-3-4</t:UserSid></t:SerializedSecurityContext>')
case("batch exception stop", '<m:GetItem>' + I("IdOnly") + '<m:ItemIds><t:ItemId Id="AAAA"/><t:ItemId Id="{MSG1}"/></m:ItemIds></m:GetItem>')
case("DeleteItem stop on error", '<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="AAAA"/></m:ItemIds></m:DeleteItem>', header='')


# FieldURI coverage (all PropertyUriEnum members; see crates/ex-ews/src/uri_caps.txt): one GetItem per fixture class with every
# URI, then one case per distinct validation outcome of sort, restriction and update.
_ALL_URIS = [u for u in open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../crates/ex-ews/src/field_uris.txt")).read().split()]
_ITEM_URIS = [u for u in _ALL_URIS if not u.startswith(("folder:", "conversation:", "persona:", "abchperson:", "rolemember:"))]


def _props(uris):
    return '<t:AdditionalProperties>' + ''.join(f'<t:FieldURI FieldURI="{u}"/>' for u in uris) + '</t:AdditionalProperties>'


for _key, _nm in (("MSG1", "msg"), ("CAL1", "cal"), ("CON1", "con"), ("TSK1", "tsk")):
    # Lab quirk: an appointment's ConversationThreadId is an internal error, MeetingTimeZone an ErrorInvalidPropertySet.
    # Known residuals, left out so the case shows only new differences: StoreEntryId (the lab's entry id is another binary format),
    # EnhancedLocation, the lab calendar's own neighbours (conflict/adjacent counts and lists) and a task's generated MIME.
    _skip = {"item:StoreEntryId", "calendar:EnhancedLocation", "calendar:ConflictingMeetingCount", "calendar:AdjacentMeetingCount",
             "calendar:ConflictingMeetings", "calendar:AdjacentMeetings"}
    if _nm == "cal":
        _skip |= {"item:ConversationThreadId", "calendar:MeetingTimeZone"}
    if _nm == "tsk":
        _skip |= {"item:MimeContent", "item:MimeContentUTF8"}
    _us = [u for u in _ALL_URIS if u not in _skip]
    case(f"FieldURI all GetItem {_nm}", GI(f'<t:ItemId Id="{{{_key}}}"/>', I("IdOnly", _props(_us))))
_SORT = lambda u: f'<m:SortOrder><t:FieldOrder Order="Ascending"><t:FieldURI FieldURI="{u}"/></t:FieldOrder></m:SortOrder>'  # noqa: E731
_RESTR = lambda r: f'<m:Restriction>{r}</m:Restriction>'  # noqa: E731
_FI = lambda extra: f'<m:FindItem Traversal="Shallow">{I("IdOnly")}{extra}<m:ParentFolderIds><t:FolderId Id="{{FOLDER}}"/></m:ParentFolderIds></m:FindItem>'  # noqa: E731


# Calendar Importance, user configurations as FAI messages, completed recurring tasks, comparison constants of the wrong type.
for _op, _uri, _v in [("IsEqualTo", "item:Size", "abc"), ("IsEqualTo", "item:Size", "1.5"), ("IsGreaterThan", "item:Size", "3000000000"),
                      ("IsEqualTo", "item:DateTimeReceived", "not a date"), ("IsEqualTo", "message:IsRead", "maybe"), ("IsEqualTo", "item:Importance", "high"),
                      ("IsEqualTo", "item:Sensitivity", "Secret"), ("IsEqualTo", "calendar:LegacyFreeBusyStatus", "free"), ("IsEqualTo", "task:PercentComplete", "half"),
                      ("IsEqualTo", "message:ConversationIndex", "1"), ("IsEqualTo", "item:Size", "10"), ("IsEqualTo", "message:IsRead", "1"),
                      ("IsEqualTo", "item:Importance", "High"), ("IsNotEqualTo", "item:DateTimeReceived", "2020-01-01T00:00:00Z")]:
    case(f"FindItem {_op} {_uri} {_v}", f'<m:FindItem Traversal="Shallow">{I("IdOnly")}<m:Restriction><t:{_op}><t:FieldURI FieldURI="{_uri}"/><t:FieldURIOrConstant><t:Constant Value="{_v}"/></t:FieldURIOrConstant></t:{_op}></m:Restriction><m:ParentFolderIds><t:FolderId Id="{{FOLDER}}"/></m:ParentFolderIds></m:FindItem>')

case("CreateItem calendar importance", '<m:CreateItem SendMeetingInvitations="SendToNone"><m:SavedItemFolderId>' + DF("calendar") + '</m:SavedItemFolderId><m:Items><t:CalendarItem><t:Subject>ZZ imp</t:Subject><t:Importance>High</t:Importance><t:Start>2031-05-05T10:00:00Z</t:Start><t:End>2031-05-05T11:00:00Z</t:End></t:CalendarItem></m:Items></m:CreateItem>', capture="ZZIMP")
case("GetItem calendar importance", '<m:GetItem>' + I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="item:Importance"/><t:FieldURI FieldURI="item:MimeContent"/></t:AdditionalProperties>') + '<m:ItemIds><t:ItemId Id="{ZZIMP}"/></m:ItemIds></m:GetItem>')
case("UpdateItem calendar importance", '<m:UpdateItem ConflictResolution="AlwaysOverwrite" SendMeetingInvitationsOrCancellations="SendToNone"><m:ItemChanges><t:ItemChange><t:ItemId Id="{ZZIMP}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Importance"/><t:CalendarItem><t:Importance>Low</t:Importance></t:CalendarItem></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
case("GetItem calendar importance after", '<m:GetItem>' + I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="item:Importance"/></t:AdditionalProperties>') + '<m:ItemIds><t:ItemId Id="{ZZIMP}"/></m:ItemIds></m:GetItem>')

_ZUC = '<t:UserConfigurationName Name="ZZCfg"><t:DistinguishedFolderId Id="calendar"/></t:UserConfigurationName>'
case("CreateUserConfiguration ZZCfg", '<m:CreateUserConfiguration><m:UserConfiguration>' + _ZUC + '<t:Dictionary><t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>k1</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Integer32</t:Type><t:Value>7</t:Value></t:DictionaryValue></t:DictionaryEntry></t:Dictionary><t:XmlData>PHg+MTwveD4=</t:XmlData></m:UserConfiguration></m:CreateUserConfiguration>')
case("GetUserConfiguration ZZCfg", '<m:GetUserConfiguration><m:UserConfigurationName Name="ZZCfg">' + DF("calendar") + '</m:UserConfigurationName><m:UserConfigurationProperties>All</m:UserConfigurationProperties></m:GetUserConfiguration>')
case("UpdateUserConfiguration ZZCfg", '<m:UpdateUserConfiguration><m:UserConfiguration>' + _ZUC + '<t:Dictionary><t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>k2</t:Value></t:DictionaryKey><t:DictionaryValue><t:Type>Boolean</t:Type><t:Value>true</t:Value></t:DictionaryValue></t:DictionaryEntry></t:Dictionary></m:UserConfiguration></m:UpdateUserConfiguration>')
case("GetUserConfiguration ZZCfg after", '<m:GetUserConfiguration><m:UserConfigurationName Name="ZZCfg">' + DF("calendar") + '</m:UserConfigurationName><m:UserConfigurationProperties>Dictionary</m:UserConfigurationProperties></m:GetUserConfiguration>')
case("UpdateUserConfiguration ZZCfg binary missing", '<m:UpdateUserConfiguration><m:UserConfiguration>' + _ZUC + '<t:BinaryData>AAAA</t:BinaryData></m:UserConfiguration></m:UpdateUserConfiguration>')
case("DeleteUserConfiguration ZZCfg", '<m:DeleteUserConfiguration><m:UserConfigurationName Name="ZZCfg">' + DF("calendar") + '</m:UserConfigurationName></m:DeleteUserConfiguration>')
case("GetUserConfiguration ZZCfg gone", '<m:GetUserConfiguration><m:UserConfigurationName Name="ZZCfg">' + DF("calendar") + '</m:UserConfigurationName><m:UserConfigurationProperties>All</m:UserConfigurationProperties></m:GetUserConfiguration>')

for _n, _rec in [("single", ""), ("daily", '<t:Recurrence><t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence><t:NoEndRecurrence><t:StartDate>2031-05-05Z</t:StartDate></t:NoEndRecurrence></t:Recurrence>'),
                 ("regen1", '<t:Recurrence><t:DailyRegeneration><t:Interval>1</t:Interval></t:DailyRegeneration><t:NumberedRecurrence><t:StartDate>2031-05-05Z</t:StartDate><t:NumberOfOccurrences>1</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence>')]:
    case(f"CreateItem task ZZFlag {_n}", '<m:CreateItem><m:SavedItemFolderId>' + DF("tasks") + f'</m:SavedItemFolderId><m:Items><t:Task><t:Subject>ZZFlag {_n}</t:Subject><t:StartDate>2031-05-05T00:00:00Z</t:StartDate><t:DueDate>2031-05-05T00:00:00Z</t:DueDate>{_rec}</t:Task></m:Items></m:CreateItem>', capture=f"ZZF{_n}")
    case(f"UpdateItem task ZZFlag {_n} complete", f'<m:UpdateItem ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange><t:ItemId Id="{{ZZF{_n}}}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="task:Status"/><t:Task><t:Status>Completed</t:Status></t:Task></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
    case(f"FindItem task ZZFlag {_n} flags", '<m:FindItem Traversal="Shallow">' + I("IdOnly", '<t:AdditionalProperties><t:FieldURI FieldURI="item:Flag"/><t:FieldURI FieldURI="task:IsComplete"/><t:FieldURI FieldURI="task:IsRecurring"/><t:FieldURI FieldURI="task:Status"/></t:AdditionalProperties>') + f'<m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="item:Subject"/><t:FieldURIOrConstant><t:Constant Value="ZZFlag {_n}"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction><m:ParentFolderIds>' + DF("tasks") + '</m:ParentFolderIds></m:FindItem>')
for _u in ("item:Subject", "item:UniqueBody", "item:Attachments"):
    case(f"FieldURI sort {_u}", _FI(_SORT(_u)))
for _u in ("item:Subject", "item:UniqueBody", "message:IsRead", "item:ItemId"):
    case(f"FieldURI exists {_u}", _FI(_RESTR(f'<t:Exists><t:FieldURI FieldURI="{_u}"/></t:Exists>')))
case("FieldURI contains non-string", _FI(_RESTR('<t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Importance"/><t:Constant Value="1"/></t:Contains>')))
case("FieldURI FindFolder exists unsupported", f'<m:FindFolder Traversal="Shallow">{F("IdOnly")}<m:Restriction><t:Exists><t:FieldURI FieldURI="item:UniqueBody"/></t:Exists></m:Restriction><m:ParentFolderIds>{DF("msgfolderroot")}</m:ParentFolderIds></m:FindFolder>')
_UPD = lambda key, op, path, body: (f'<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly" SendMeetingInvitationsOrCancellations="SendToNone"><m:ItemChanges><t:ItemChange><t:ItemId Id="{{{key}}}"/><t:Updates><t:{op}>{path}{body}</t:{op}></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')  # noqa: E731
_FU = lambda u: f'<t:FieldURI FieldURI="{u}"/>'  # noqa: E731
case("FieldURI set empty container", _UPD("MSG1", "SetItemField", _FU("item:Subject"), "<t:Message/>"))
case("FieldURI set two properties", _UPD("MSG1", "SetItemField", _FU("item:Subject"), "<t:Message><t:Subject>a</t:Subject><t:Importance>High</t:Importance></t:Message>"))
case("FieldURI set mismatch", _UPD("MSG1", "SetItemField", _FU("item:Subject"), "<t:Message><t:Importance>High</t:Importance></t:Message>"))
case("FieldURI set foreign schema", _UPD("MSG1", "SetItemField", _FU("contacts:Surname"), "<t:Contact><t:Surname>q</t:Surname></t:Contact>"))
case("FieldURI set read-only", _UPD("MSG1", "SetItemField", _FU("item:Size"), "<t:Message><t:Size>1</t:Size></t:Message>"))
case("FieldURI delete read-only", _UPD("MSG1", "DeleteItemField", _FU("item:DateTimeSent"), ""))
case("FieldURI append subject", _UPD("MSG1", "AppendToItemField", _FU("item:Subject"), "<t:Message><t:Subject>x</t:Subject></t:Message>"))
case("FieldURI set IsRead empty", _UPD("MSG1", "SetItemField", _FU("message:IsRead"), "<t:Message/>"))
case("FieldURI set IsRead on contact", _UPD("CON1", "SetItemField", _FU("message:IsRead"), "<t:Contact/>"))
case("FieldURI delete IsRead on contact", _UPD("CON1", "DeleteItemField", _FU("message:IsRead"), ""))
_IX = lambda u, i: f'<t:IndexedFieldURI FieldURI="{u}" FieldIndex="{i}"/>'  # noqa: E731
case("IndexedFieldURI get email1", GI('<t:ItemId Id="{CON1}"/>', I("IdOnly", _props([]).replace("</t:AdditionalProperties>", _IX("contacts:EmailAddress", "EmailAddress1") + "</t:AdditionalProperties>"))))
case("IndexedFieldURI get unknown index", GI('<t:ItemId Id="{CON1}"/>', I("IdOnly", _props([]).replace("</t:AdditionalProperties>", _IX("contacts:EmailAddress", "Bogus") + "</t:AdditionalProperties>"))))
case("IndexedFieldURI bogus path", GI('<t:ItemId Id="{CON1}"/>', I("IdOnly", _props([]).replace("</t:AdditionalProperties>", _IX("contacts:Bogus", "x") + "</t:AdditionalProperties>"))))
case("IndexedFieldURI sort bogus index", _FI(f'<m:SortOrder><t:FieldOrder Order="Ascending">{_IX("contacts:EmailAddress", "Bogus")}</t:FieldOrder></m:SortOrder>'))
case("IndexedFieldURI append", _UPD("CON1", "AppendToItemField", _IX("contacts:EmailAddress", "EmailAddress2"), "<t:Contact/>"))
case("IndexedFieldURI delete bogus index", _UPD("CON1", "DeleteItemField", _IX("contacts:EmailAddress", "Bogus"), ""))
case("FieldURI unknown uri", GI('<t:ItemId Id="{MSG1}"/>', I("IdOnly", _props(["item:NoSuchProperty"]))))

RAW_CASES = [
    ("raw: not xml", dict(raw="this is not xml")),
    ("raw: empty body", dict(raw="")),
    ("raw: no envelope", dict(raw='<?xml version="1.0"?><m:GetFolder xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"/>')),
    ("raw: soap 1.2", dict(raw='<?xml version="1.0"?><env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope"><env:Body><m:GetServerTimeZones xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"/></env:Body></env:Envelope>', headers={"Content-Type": "application/soap+xml; charset=utf-8"})),
    ("raw: no body", dict(raw=f'<?xml version="1.0"?><s:Envelope {NS}><s:Header/></s:Envelope>')),
    ("raw: wrong content-type", dict(body='<m:GetRoomLists/>', headers={"Content-Type": "text/plain"})),
    ("raw: SOAPAction set", dict(body='<m:GetRoomLists/>', headers={"SOAPAction": '"http://schemas.microsoft.com/exchange/services/2006/messages/GetRoomLists"'})),
    ("raw: SOAPAction mismatch", dict(body='<m:GetRoomLists/>', headers={"SOAPAction": '"http://schemas.microsoft.com/exchange/services/2006/messages/GetFolder"'})),
    ("raw: DTD", dict(raw=f'<?xml version="1.0"?><!DOCTYPE x [<!ENTITY a "b">]><s:Envelope {NS}><s:Body><m:GetRoomLists/></s:Body></s:Envelope>')),
]


# Class (c): features exmail lacks. (name prefix, reason). Cases listed here are still run and reported, but in a separate section.
CLASS_C = []


def class_c(name):
    for pre, why in CLASS_C:
        if name.startswith(pre):
            return why
    return None


def cap_default(name):
    return {"SUB": r'<(?:m:)?SubscriptionId>([^<]+)<', "DRAFT": None}.get(name)


import datetime as _dt
_n = _dt.datetime.now(_dt.timezone.utc).replace(microsecond=0, tzinfo=None)
OOF_START = (_n - _dt.timedelta(hours=1)).isoformat() + "Z"
OOF_END = (_n + _dt.timedelta(days=2)).isoformat() + "Z"


def run_case(side, name, body, kw):
    body = body.replace("{OOF_START}", OOF_START).replace("{OOF_END}", OOF_END)
    body = side.sub(body.replace("{SMTP}", side.smtp).replace("{LOCALPART}", side.smtp.split("@")[0]))
    header = side.sub(kw.get("header", ""))
    version = kw.get("version", "Exchange2013_SP1")
    if name == "GetEvents":
        m = re.search(r"", "")
    if kw.get("other"):
        side = side.other
        body = side.sub(body)
    r = side.post(body, header, version)
    cap = kw.get("capture")
    if cap:
        rx = kw.get("capture_re") or (r'<(?:m:)?SubscriptionId>([^<]+)<' if cap == "SUB" else r'<t:ItemId Id="([^"]+)"' if cap not in ("CHILD", "CHILD2", "INDEL") else r'<t:FolderId Id="([^"]+)"')
        m = re.search(rx, r.text)
        if m:
            side.vars[cap] = m.group(1)
        if cap == "SUB":
            m = re.search(r'<(?:m:)?Watermark>([^<]+)<', r.text)
            if m:
                side.vars["SUBWM"] = m.group(1)
    return r


def main():
    global FOLDER_CASE, TNEF_CASE
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(ROOT, "target", "debug", "exmail"))
    ap.add_argument("--only", default=None)
    ap.add_argument("--save", default=None)
    ap.add_argument("-v", action="store_true")
    ap.add_argument("--lab-record", default=None, help="(unused)")
    ap.add_argument("--show", action="store_true", help="print both raw responses of the selected cases")
    ap.add_argument("--raw", action="store_true", help="print the raw (un-normalised) response bodies of the selected cases")
    ap.add_argument("--url", default=None, help="use an already running exmail instead of starting one")
    a = ap.parse_args()
    srv = tmp = None
    lab = loc = None
    out = []
    ndiff = nc = 0
    outc = []
    oof_saved = None
    try:
        lab = lab_side()
        lab.other = lab_other_side()
        if a.url:
            url = a.url
        else:
            srv, tmp = start_local(a.bin)
            url = f"https://127.0.0.1:{PORT}/EWS/Exchange.asmx"
        loc = local_side(url)
        loc.other = local_other_side(url)
        lab.vars["SELF"], loc.vars["SELF"] = lab.smtp, loc.smtp
        lab.vars["OTHER"] = lab.smtp.replace("reatest1", "reatest2")
        loc.vars["OTHER"] = "zzrcpt@zz.example.org"
        for sd in (lab, loc, lab.other, loc.other):
            sweep(sd)
        oof_saved = lab.post(OOF_REQ.format(lab.smtp)).text
        # A run killed before its restore leaves the seeded OOF on the lab: then the state found now is the seeded one and the
        # real one is the copy saved by the earlier run.
        oof_file = os.path.join(SCRATCH, "oof-found.txt")
        os.makedirs(SCRATCH, exist_ok=True)
        if oof_summary(oof_saved) == SEEDED_OOF and os.path.exists(oof_file):
            print("WARN: lab OOF is the seeded one; restoring from the copy saved by an earlier run", file=sys.stderr)
            oof_saved = open(oof_file, encoding="utf-8").read()
        else:
            open(oof_file, "w", encoding="utf-8").write(oof_saved)
        print("lab OOF found:", oof_summary(oof_saved), file=sys.stderr)
        snapshot_noise(lab)
        if NOISE_ITEMS:
            print(f"lab calendar/tasks hold {len(NOISE_ITEMS)} items outside the fixtures: ignored in the comparison", file=sys.stderr)
        fx_create(lab)
        fx_create(loc)
        for sd in (lab, loc):
            seed_oof(sd)
        seed_configs(lab, loc)
        folder_coverage(lab, loc, out)
        todo = [(n, b, k) for n, b, k in CASES if not a.only or a.only.lower() in n.lower()]
        is_mtg = lambda n: "meeting " in n.lower() and ("GetItem" in n or "FindItem" in n) or "delivered" in n  # noqa: E731
        todo.sort(key=lambda c: is_mtg(c[0]))
        meetings_made = False
        for name, body, kw in todo:
            if name == "FindItem calendarview max" and any(n["start"] and n["start"].startswith("2031-03") for n in NOISE_ITEMS):
                print(f"skipped {name}: a lab item outside the fixtures lies in the window and a page of one cannot hide it", file=sys.stderr)
                continue
            # The meeting fixtures (invitations between two accounts) are made right before the first case that reads them, so
            # the calendar and directory cases above them see the plain fixture only.
            if not meetings_made and is_mtg(name):
                for sd in (lab, loc):
                    fx_meetings(sd)
                meetings_made = True
                time.sleep(3)
                for sd_l, sd_x, who in ((lab, loc, "organizer"), (lab.other, loc.other, "attendee")):
                    pl, px = mtg_placement(sd_l), mtg_placement(sd_x)
                    if pl != px:
                        ndiff += 1
                        out.append(f"### meeting message placement ({who})\n" + "\n".join("  -" + x for x in pl if x not in px) + "\n" + "\n".join("  +" + x for x in px if x not in pl))
            try:
                rl = run_case(lab, name, body, kw)
                rx = run_case(loc, name, body, kw)
            except Exception as e:  # noqa: BLE001
                out.append(f"### {name}\n  EXC {e}")
                ndiff += 1
                continue

            # FindItem contacts/tasks: the lab folders hold seed items (non-ZZ) that are dropped above, so their totals are lab data
            TNEF_CASE = is_mtg(name)
            FOLDER_CASE = name.startswith(("FindFolder msgfolderroot", "FindFolder root", "SyncFolderHierarchy")) or name in ("FindItem contacts", "FindItem tasks") or name.startswith("FindItem meeting ")
            la, lb = norm_tree(rl.content, "lab"), norm_tree(rx.content, "local")
            if a.raw:
                print(f"=== RAW {name} (lab {rl.status_code} / local {rx.status_code})\n--- LAB\n{rl.text[:60000]}\n--- LOCAL\n{rx.text[:60000]}")
            if a.show:
                short = lambda p: re.sub(r"^/Envelope/Body/[A-Za-z]+Response(/ResponseMessages/[A-Za-z]+ResponseMessage)?", "", p)
                print(f"=== {name} (lab {rl.status_code} / local {rx.status_code})")
                for tag, lines in (("LAB", la), ("LOCAL", lb)):
                    print(f"--- {tag}")
                    for p_, t_ in lines:
                        print("  " + short(p_) + (" = " + t_[:100] if t_ else ""))
            d = diff_lines(la, lb)
            hl, hx = hdr_summary(rl), hdr_summary(rx)
            hd = [f"  hdr {k}: lab={hl.get(k)!r} local={hx.get(k)!r}" for k in sorted(set(hl) | set(hx)) if hl.get(k) != hx.get(k)]
            if d or hd:
                reason = class_c(name)
                body_ = f"### {name}\n" + "\n".join(hd) + ("\n" if hd else "") + "\n".join("  " + x for x in d[:LINES])
                if reason:
                    nc += 1
                    outc.append(f"### [c: {reason}] " + body_[4:])
                else:
                    ndiff += 1
                    out.append(body_)
            elif a.v:
                out.append(f"### {name}: same")
        for name, kw in RAW_CASES:
            if a.only and a.only.lower() not in name.lower():
                continue
            rr = []
            for side in (lab, loc):
                body = kw.get("body")
                rr.append(side.post(body or "", raw=kw.get("raw"), headers=kw.get("headers")) if "raw" in kw or body is not None else None)
            la, lb = norm_tree(rr[0].content, "lab"), norm_tree(rr[1].content, "local")
            d = diff_lines(la, lb)
            hl, hx = hdr_summary(rr[0]), hdr_summary(rr[1])
            hd = [f"  hdr {k}: lab={hl.get(k)!r} local={hx.get(k)!r}" for k in sorted(set(hl) | set(hx)) if hl.get(k) != hx.get(k)]
            if d or hd:
                ndiff += 1
                out.append(f"### {name}\n" + "\n".join(hd) + ("\n" if hd else "") + "\n".join("  " + x for x in d[:LINES]))
    finally:
        for sd in (lab, loc, getattr(lab, "other", None), getattr(loc, "other", None)):
            if sd is not None:
                try:
                    sweep(sd)
                except Exception as e:  # noqa: BLE001
                    print("sweep failed", sd.name, e, file=sys.stderr)
        if lab is not None and oof_saved:
            restore_oof(lab, oof_saved)
            now = oof_summary(lab.post(OOF_REQ.format(lab.smtp)).text)
            print("lab OOF restored:", "same" if now == oof_summary(oof_saved) else f"DIFFERENT now={now}", file=sys.stderr)
        for sd in (lab, loc, getattr(lab, "other", None), getattr(loc, "other", None)):
            if sd is not None:
                try:
                    print(f"ZZ items left on {sd.name} after the final sweep:", count_zz(sd), file=sys.stderr)
                except Exception as e:  # noqa: BLE001
                    print("leftover count failed", sd.name, e, file=sys.stderr)
        if srv:
            srv.kill()
            srv.wait(10)
        if tmp and a.show:
            os.system(f"grep -a 'EWS fault' {tmp}/exmail.log | tail -20 | cut -c1-300")
        if tmp and not a.v:
            shutil.rmtree(tmp, ignore_errors=True)
    text = ("\n".join(out) + "\n\n" + "\n".join(outc)
            + f"\n\n{ndiff} real differences (class b), {nc} cases differing only through missing features (class c), of {len(CASES) + len(RAW_CASES)} cases\n")
    if a.save:
        open(a.save, "w").write(text)
    print(text)


if __name__ == "__main__":
    main()
