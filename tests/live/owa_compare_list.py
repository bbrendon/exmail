#!/usr/bin/env python3
"""Differential OWA check of the messages view and the reading pane: identical `service.svc` JSON requests to the lab
Exchange SE (account reatest1) and to a local exmail with equivalent seeded messages, diffed after normalising.

Usage: tests/e2e/.venv/bin/python -I tests/live/owa_compare_list.py [--bin target/debug/exmail] [--only substr] [--save out.txt] [--show]

What it does: starts exmail with a throwaway store (mailbox reatest1@example.com), seeds both mailboxes through EWS with messages
whose subject starts with "ZZOwaList" (plain, HTML with external images, attachment, flagged+categorised, replied, forwarded,
meeting request, junk, sent, draft), signs in to both OWAs with the forms logon (`/owa/auth.owa`, canary cookie), sends the requests of
CASES (FindItem MailListItem per folder and sort order, GetItem with the reading pane shapes, GetFolder/FindFolder with the shape
`Folder`) and diffs the JSON member by member. Ids, change keys, instance keys, dates and the mailbox domain are normalised; only
rows of the seeded messages are compared. Lab credentials come from analysis/raw/lab-credentials.txt and are never printed.
Everything seeded is deleted again at the end (both sides).
"""
import argparse
import difflib
import html
import json
import os
import re
import sys
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
import ews_compare as ec  # noqa: E402
import requests  # noqa: E402

PREFIX = "ZZOwaList"
UA = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/120 Safari/537.36"
LAB_BASE = os.environ.get("LAB_OWA", "https://192.0.2.104")
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="


# ---------------------------------------------------------------- OWA client
class Owa:
    def __init__(self, name, base, user, password):
        self.name, self.base = name, base
        self.s = requests.Session()
        self.s.verify = False
        self.s.headers["User-Agent"] = UA
        r = self.s.post(base + "/owa/auth.owa", data={"destination": base + "/owa/", "flags": "4", "forcedownlevel": "0",
                                                       "username": user, "password": password, "isUtf8": "1"}, allow_redirects=False)
        r = self.s.get(base + "/owa/")
        self.canary = self.s.cookies.get("X-OWA-CANARY")
        if not self.canary:
            raise SystemExit(f"{name}: OWA logon failed ({r.status_code})")

    def call(self, action, body):
        req = {"__type": f"{action}JsonRequest:#Exchange",
               "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013",
                          "TimeZoneContext": {"__type": "TimeZoneContext:#Exchange", "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": "UTC"}}},
               "Body": dict({"__type": f"{action}Request:#Exchange"}, **body)}
        r = self.s.post(f"{self.base}/owa/service.svc?action={action}&EP=1", data=json.dumps(req).encode(),
                        headers={"X-OWA-CANARY": self.canary, "Action": action, "Content-Type": "application/json; charset=utf-8",
                                 "X-OWA-ActionName": action + "Rec", "X-OWA-ActionId": "1", "X-Requested-With": "XMLHttpRequest"}, timeout=90)
        try:
            return r.status_code, r.json()
        except ValueError:
            return r.status_code, {"_text": r.text[:300]}


def lab_credentials(account="reatest1"):
    raw = os.environ.get("EX_RAW_DIR", "/srv/exchange/analysis/raw")
    for line in open(os.path.join(raw, "lab-credentials.txt"), encoding="utf-8"):
        line = line.rstrip("\r\n")
        if "\t" in line and line.split("\t", 1)[0].split("@")[0].lower() == account:
            return line.split("\t", 1)
    raise SystemExit(f"{account} not in lab-credentials.txt")


# ---------------------------------------------------------------- seeding: real delivery on both sides
# External mail arrives by SMTP (port 25 of the lab / of the local exmail), internal mail is sent with EWS CreateItem from
# reatest2, replies and forwards with ReferenceItemId, so the items are made the way Exchange makes them (no import artefacts).
def message(subject, frm, to, date, body_html=None, body_text="Hello,\r\n\r\nthis is the   body of the message.\r\n\r\nBye\r\n", attachment=False, extra="", calendar=None):
    mid = f"<{PREFIX.lower()}-{uuid.uuid4().hex[:12]}@zzsender.example.org>"
    h = f'From: {frm}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: {date}\r\nMessage-ID: {mid}\r\nMIME-Version: 1.0\r\n{extra}'
    if calendar:
        b = "BNDR"
        m = (h + f'Content-Type: multipart/alternative; boundary="{b}"\r\n\r\n--{b}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body_text}\r\n'
             f'--{b}\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\n\r\n{calendar}\r\n--{b}--\r\n')
    elif attachment:
        b = "BNDR"
        inner = (f'Content-Type: text/html; charset=utf-8\r\n\r\n{body_html}\r\n' if body_html else f'Content-Type: text/plain; charset=utf-8\r\n\r\n{body_text}\r\n')
        m = (h + f'Content-Type: multipart/mixed; boundary="{b}"\r\n\r\n--{b}\r\n{inner}--{b}\r\nContent-Type: application/pdf; name="report.pdf"\r\n'
             f'Content-Disposition: attachment; filename="report.pdf"\r\nContent-Transfer-Encoding: base64\r\n\r\n{PNG}\r\n--{b}--\r\n')
    elif body_html:
        m = h + f'Content-Type: text/html; charset=utf-8\r\n\r\n{body_html}\r\n'
    else:
        m = h + f'Content-Type: text/plain; charset=utf-8\r\n\r\n{body_text}\r\n'
    return m.encode()


ICS = ("BEGIN:VCALENDAR\r\nPRODID:-//zz//EN\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:zzowalist-{u}@zzsender.example.org\r\n"
       "DTSTAMP:20261201T100000Z\r\nDTSTART:20261215T100000Z\r\nDTEND:20261215T110000Z\r\nSUMMARY:{s}\r\nORGANIZER;CN=Zed Sender:mailto:zed@zzsender.example.org\r\n"
       "ATTENDEE;ROLE=REQ-PARTICIPANT;RSVP=TRUE:mailto:{me}\r\nSEQUENCE:0\r\nEND:VEVENT\r\nEND:VCALENDAR")

HTML = ('<html><body><p>Hello <b>there</b>, see <a href="http://example.org/x">this link</a>.</p>'
        '<img src="http://images.example.org/pic.png"><p>End</p></body></html>')
ZED = '"Zed Sender" <zed@zzsender.example.org>'


def find_ids(side, folder, subject=None):
    """[(subject, id, changekey)] of the seeded messages of a folder (the newest first)."""
    r = side.post(f'<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape>'
                  f'<m:IndexedPageItemView MaxEntriesReturned="200" Offset="0" BasePoint="Beginning"/>'
                  f'<m:Restriction><t:Contains ContainmentMode="Prefixed" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/><t:Constant Value="{subject or PREFIX}"/></t:Contains></m:Restriction>'
                  f'<m:ParentFolderIds><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderIds></m:FindItem>')
    return [(html.unescape(m.group(3)), m.group(1), m.group(2)) for m in re.finditer(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]*)"/>.*?<t:Subject>([^<]*)</t:Subject>', r.text, re.S)]


def wait_for(side, folder, subject, timeout=180):
    end = time.time() + timeout
    while time.time() < end:
        got = [x for x in find_ids(side, folder, subject) if x[0] == subject]
        if got:
            return got[0][1], got[0][2]
        time.sleep(1)
    return None


def smtp_deliver(host, port, rcpt, raw, mail_from="zed@zzsender.example.org"):
    """The lab's content filter and tarpit refuse bursts of near-identical mail: retry with a pause."""
    import smtplib
    for attempt in range(4):
        try:
            with smtplib.SMTP(host, port, timeout=120) as s:
                s.sendmail(mail_from, [rcpt], raw)
            return
        except (smtplib.SMTPDataError, smtplib.SMTPServerDisconnected, OSError):
            if attempt == 3:
                raise
            time.sleep(30)


def update(side, iid, ck, fields):
    u = side.post(f'<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{iid}" ChangeKey="{ck}"/>'
                  f'<t:Updates>{"".join(fields)}</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
    return 'ResponseClass="Success"' in u.text, u


def seed(side, other, me, you, host, port, log):
    """Seeds reatest1's mailbox (`side`; `other` is reatest2's session). Returns {key: item id}."""
    ids = {}
    specs = [
        ("flag", "inbox", "flagged categorised", dict(frm=ZED, to=me + ", cc1@zzsender.example.org", extra="Cc: cc2@zzsender.example.org\r\nImportance: high\r\n")),
        ("meeting", "inbox", "meeting request", dict(frm=ZED, to=me, calendar=ICS.format(u=uuid.uuid4().hex[:8], s=PREFIX + " meeting request", me=me))),
    ]
    for key, folder, title, kw in specs:
        subject = f"{PREFIX} {title}"
        try:
            smtp_deliver(host, port, me, message(subject, date=time.strftime("%a, %d %b %Y %H:%M:%S +0000", time.gmtime()), **kw))
        except Exception as e:  # noqa: BLE001
            log(f"{side.name}/{key}: SMTP delivery failed: {e}")
            continue
        got = wait_for(side, "inbox", subject)
        if not got:
            log(f"{side.name}/{key}: not delivered")
            continue
        ids[key] = got[0]
        time.sleep(8)
    # messages from the other mailbox (internal sender), a reply and a forward to them
    att = ('<t:Attachments><t:FileAttachment><t:Name>report.pdf</t:Name><t:ContentType>application/pdf</t:ContentType><t:Content>' + PNG + '</t:Content></t:FileAttachment></t:Attachments>')
    html_body = html.escape(HTML)
    for key, title in (("plain", "plain"), ("html", "html images"), ("att", "attachment"), ("junk", "junk html"), ("junk2", "junk plain"),
                       ("internal", "internal sender"), ("replied", "replied"), ("forwarded", "forwarded")):
        subject = f"{PREFIX} {title}"
        body = f'<t:Body BodyType="HTML">{html_body}</t:Body>' if key in ("html", "junk") else f'<t:Body BodyType="Text">Hello,\r\n\r\nthis is the   body of {key}.\r\n\r\nBye</t:Body>'
        r = other.post(f'<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>{subject}</t:Subject>{body}{att if key == "att" else ""}'
                       f'<t:ToRecipients><t:Mailbox><t:EmailAddress>{me}</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>')
        if 'ResponseClass="Success"' not in r.text:
            log(f"{side.name}/{key}: send from other failed: {re.sub('<[^>]+>', ' ', r.text)[:200]}")
            continue
        got = wait_for(side, "inbox", subject)
        if got:
            ids[key] = got[0]
        time.sleep(1.2)
    # reply and forward with a reference item: Exchange sets PidTagLastVerbExecuted on the original
    for key, kind, verb_xml in (("replied", "ReplyToItem", "ReplyToItem"), ("forwarded", "ForwardItem", "ForwardItem")):
        if key not in ids:
            continue
        iid = ids[key]
        ck = [x for x in find_ids(side, "inbox", f"{PREFIX} {key}") if x[0] == f"{PREFIX} {key}"][0][2]
        extra = f'<t:ToRecipients><t:Mailbox><t:EmailAddress>{you}</t:EmailAddress></t:Mailbox></t:ToRecipients>' if kind == "ForwardItem" else ""
        r = side.post(f'<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:SavedItemFolderId><t:DistinguishedFolderId Id="sentitems"/></m:SavedItemFolderId><m:Items>'
                      f'<t:{kind}><t:ReferenceItemId Id="{iid}" ChangeKey="{ck}"/>{extra}<t:NewBodyContent BodyType="Text">my answer</t:NewBodyContent></t:{kind}></m:Items></m:CreateItem>')
        if 'ResponseClass="Success"' not in r.text:
            log(f"{side.name}/{key}: {kind} failed: {re.sub('<[^>]+>', ' ', r.text)[:200]}")
        time.sleep(1.2)
    # state changes
    flag = ['<t:SetItemField><t:FieldURI FieldURI="item:Flag"/><t:Message><t:Flag><t:FlagStatus>Flagged</t:FlagStatus></t:Flag></t:Message></t:SetItemField>',
            '<t:SetItemField><t:FieldURI FieldURI="item:Categories"/><t:Message><t:Categories><t:String>Red category</t:String><t:String>ZZCat</t:String></t:Categories></t:Message></t:SetItemField>']
    read = ['<t:SetItemField><t:FieldURI FieldURI="message:IsRead"/><t:Message><t:IsRead>true</t:IsRead></t:Message></t:SetItemField>']
    for key, fields in (("flag", flag + read), ("noname", read), ("replied", read), ("forwarded", read), ("junk2", read), ("internal", read)):
        if key in ids:
            cur = [x for x in find_ids(side, "inbox", f"{PREFIX} ") if x[1] == ids[key]]
            ck = cur[0][2] if cur else ""
            ok, u = update(side, ids[key], ck, fields)
            if not ok:
                log(f"{side.name}/{key}: update failed: {re.sub('<[^>]+>', ' ', u.text)[:200]}")
    # junk: moved into Junk Email
    for key in ("junk", "junk2"):
        if key in ids:
            r = side.post(f'<m:MoveItem><m:ToFolderId><t:DistinguishedFolderId Id="junkemail"/></m:ToFolderId><m:ItemIds><t:ItemId Id="{ids[key]}"/></m:ItemIds></m:MoveItem>')
            m = re.search(r'<t:ItemId Id="([^"]+)"', r.text)
            if m:
                ids[key] = m.group(1)
            else:
                log(f"{side.name}/{key}: move failed: {r.text[:200]}")
    # External HTML mail with a remote image, imported from MIME into the inbox and into Junk Email: the lab's content filter refuses
    # such mail over SMTP. (A MIME import is a draft to the lab store: IsDraft, ResponseObjects differ for these two by construction.)
    import base64
    for key, folder, title in (("htmlext", "inbox", "html external"), ("junkext", "junkemail", "junk external"), ("noname", "inbox", "no display name")):
        kw = dict(frm="nameless@zzsender.example.org", extra="Importance: low\r\n") if key == "noname" else dict(frm=ZED, body_html=HTML)
        raw = message(f"{PREFIX} {title}", to=me, date="Mon, 07 Dec 2026 09:00:00 +0000", **kw)
        r = side.post(f'<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="{folder}"/></m:SavedItemFolderId>'
                      f'<m:Items><t:Message><t:MimeContent CharacterSet="UTF-8">{base64.b64encode(raw).decode()}</t:MimeContent></t:Message></m:Items></m:CreateItem>')
        m = re.search(r'<t:ItemId Id="([^"]+)"', r.text)
        if m:
            ids[key] = m.group(1)
        else:
            log(f"{side.name}/{key}: MIME import failed: {re.sub('<[^>]+>', ' ', r.text)[:200]}")
    # a draft written with the item XML
    r = side.post(f'<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items><t:Message>'
                  f'<t:Subject>{PREFIX} draft</t:Subject><t:Body BodyType="HTML">&lt;html&gt;&lt;body&gt;&lt;p&gt;Draft text&lt;/p&gt;&lt;/body&gt;&lt;/html&gt;</t:Body>'
                  f'<t:ToRecipients><t:Mailbox><t:EmailAddress>zed@zzsender.example.org</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>')
    m = re.search(r'<t:ItemId Id="([^"]+)"', r.text)
    if m:
        ids["draft"] = m.group(1)
    else:
        log(f"{side.name}/draft failed: {r.text[:300]}")
    # a sent message (copy in Sent Items): two recipients, one of them with a display name
    for title, to in (("sent", f"{you}"), ("sent2", "zed@zzsender.example.org")):
        pass
    r = side.post(f'<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:SavedItemFolderId><t:DistinguishedFolderId Id="sentitems"/></m:SavedItemFolderId><m:Items><t:Message>'
                  f'<t:Subject>{PREFIX} sent</t:Subject><t:Body BodyType="Text">sent body</t:Body><t:ToRecipients><t:Mailbox><t:EmailAddress>{you}</t:EmailAddress></t:Mailbox></t:ToRecipients>'
                  f'</t:Message></m:Items></m:CreateItem>')
    if 'ResponseClass="Success"' not in r.text:
        log(f"{side.name}/sent failed: {re.sub('<[^>]+>', ' ', r.text)[:200]}")
    return ids


def sweep(side):
    """Deletes the messages this tool seeded (subject prefix PREFIX only: other tools may use the lab concurrently)."""
    for fid in ("inbox", "drafts", "sentitems", "deleteditems", "junkemail", "calendar", "outbox"):
        found = [x for pre in (PREFIX, "RE: " + PREFIX, "FW: " + PREFIX) for x in find_ids(side, fid, pre)]
        for subject, iid, ck in found:
            d = side.post(f'<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')
            if 'ResponseClass="Success"' not in d.text:
                print(f"WARN {side.name}: delete of seeded item in {fid} failed: {d.text[:200]}", file=sys.stderr)


def start_local(binp):
    """exmail with reatest1/reatest2@example.com (same display names as the lab accounts); returns (process, ports)."""
    import socket
    import subprocess
    import tempfile
    os.makedirs(ec.SCRATCH, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="owalist-", dir=ec.SCRATCH)
    socks = [socket.socket() for _ in range(7)]
    for k in socks:
        k.bind(("127.0.0.1", 0))
    ps = [k.getsockname()[1] for k in socks]
    for k in socks:
        k.close()
    cfg = os.path.join(tmp, "exmail.toml")
    ports = dict(https=ps[0], smtp=ps[1], submission=ps[2], imaps=ps[3], imap=ps[4], pop3=ps[5], pop3s=ps[6])
    listen = "\n".join(f'{k} = "127.0.0.1:{v}"' for k, v in ports.items())
    with open(cfg, "w") as f:
        f.write(f'hostname = "mail.example.com"\ndomains = ["example.com"]\ndata_dir = "{tmp}/data"\n[listen]\n{listen}\n')
    for addr, name in (("reatest1@example.com", "REA Test reatest1"), ("reatest2@example.com", "REA Test reatest2")):
        subprocess.run([binp, "-c", cfg, "user", "add", addr, "--name", name], input="Secret-1\n", text=True, check=True, capture_output=True)
    log = open(os.path.join(tmp, "exmail.log"), "w")
    srv = subprocess.Popen([binp, "-c", cfg], stdout=log, stderr=subprocess.STDOUT, env=dict(os.environ, RUST_LOG="info"))
    for _ in range(100):
        if srv.poll() is not None:
            raise SystemExit("exmail exited: " + open(os.path.join(tmp, "exmail.log")).read()[-500:])
        try:
            socket.create_connection(("127.0.0.1", ports["https"]), 0.2).close()
            break
        except OSError:
            time.sleep(0.2)
    return srv, ports


# ---------------------------------------------------------------- normalisation
ID_KEYS = {"Id", "ChangeKey", "RootItemId", "RootItemChangeKey"}
OPAQUE_KEYS = {"InstanceKey", "ConversationIndex", "ConversationIndexTracking", "ConversationFamilyId"}
DATE_RE = re.compile(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)?")


def norm_str(s, key):
    s = DATE_RE.sub("<date>", s)
    s = re.sub(r"\b(reatest[12])@(contoso\.com|example\.com)\b", r"\1@<dom>", s, flags=re.I)
    s = re.sub(r"@(contoso\.com|example\.com)\b", "@<dom>", s, flags=re.I)
    s = re.sub(r"CSS_[A-Za-z0-9]+|rps_[0-9a-f]+", "<css>", s)
    return s


def flat(v, path, out, owner_names):
    if isinstance(v, dict):
        for k, x in sorted(v.items()):
            if k in ID_KEYS and isinstance(x, str):
                out.append((f"{path}/{k}", "<id>"))
            elif k in OPAQUE_KEYS and isinstance(x, str):
                out.append((f"{path}/{k}", "<opaque>" if x else "''"))
            elif k == "__type":
                out.append((f"{path}/__type", x))
            else:
                flat(x, f"{path}/{k}", out, owner_names)
    elif isinstance(v, list):
        keyed = bool(v) and all(isinstance(x, dict) and str(x.get("Subject", "")).startswith(PREFIX) for x in v)
        if keyed:   # rows are compared by subject; their order is one line of its own
            out.append((f"{path}/<order>", json.dumps([x["Subject"] for x in v])))
        for i, x in enumerate(v):
            flat(x, f"{path}[{x['Subject']}]" if keyed else f"{path}[{i}]", out, owner_names)
    else:
        if isinstance(v, str):
            for n in owner_names:
                v = v.replace(n, "<owner>")
            v = norm_str(v, path)
        out.append((path, json.dumps(v, ensure_ascii=False)))


def rows_of(resp):
    """Items/folders of an answer as a list of dicts, seeded rows only for item lists."""
    return resp


def only_seeded(o):
    """Drops rows of FindItem answers that are not seeded messages (the lab mailbox holds other mail)."""
    if isinstance(o, dict):
        for k, x in list(o.items()):
            if k == "Items" and isinstance(x, list) and x and all(isinstance(i, dict) and "Subject" in i for i in x):
                o[k] = [i for i in x if str(i.get("Subject", "")).startswith(PREFIX)]
            elif k in ("TotalItemsInView", "IndexedPagingOffset", "IncludesLastItemInRange", "TotalCount", "UnreadCount"):
                o[k] = "<n>"
            # The size of a message is the lab store's footprint (properties and headers included), not comparable: only the
            # sort-by-size order is. Same for the folder size and the document id counter.
            elif k == "Size" and isinstance(x, int):
                o[k] = "<n>"
            elif k == "ExtendedFieldURI" and isinstance(x, dict) and str(x.get("PropertyTag", "")).lower() in ("0xe08", "0x6815") and "Value" in o:
                o["Value"] = "<n>"
                only_seeded(x)
            else:
                only_seeded(x)
    elif isinstance(o, list):
        for x in o:
            only_seeded(x)
    return o


# ---------------------------------------------------------------- cases
ITEM_SHAPE = {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}
READ_SHAPE = dict(ITEM_SHAPE, BodyType="HTML", FilterHtmlContent=True, BlockExternalImagesIfSenderUntrusted=True, AddBlankTargetToLinks=True, ClientSupportsIrm=True,
                  InlineImageUrlTemplate="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAEALAAAAAABAAEAAAIBTAA7",
                  FilterInlineSafetyTips=True, MaximumBodySize=2097152, MaximumRecipientsToReturn=20, CssScopeClassName="rps_x")


def sort_spec(field, order="Descending", extended=None):
    path = {"__type": "PropertyUri:#Exchange", "FieldURI": field}
    if extended:   # OWA sorts by flag on PidTagFlagStatus (the enum has no sortable flag member)
        path = {"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": extended, "PropertyType": "Integer"}
    return [{"__type": "SortResults:#Exchange", "Order": order, "Path": path}]


SORTS = [("DateTimeReceived desc", sort_spec("DateTimeReceived")), ("DateTimeReceived asc", sort_spec("DateTimeReceived", "Ascending")),
         ("From", sort_spec("From", "Ascending")), ("Subject", sort_spec("Subject", "Ascending")), ("Size", sort_spec("Size", "Descending")),
         ("Importance", sort_spec("Importance", "Descending")), ("Flag", sort_spec("", "Descending", "0x1090")),
         ("DisplayTo", sort_spec("DisplayTo", "Ascending")), ("HasAttachments", sort_spec("HasAttachments", "Descending"))]


def find_item(folder, sort, shape="MailListItem"):
    return ("FindItem", {"ItemShape": ITEM_SHAPE, "ShapeName": shape, "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": folder}],
                         "Traversal": "Shallow", "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 100},
                         "ViewFilter": "All", "IsWarmUpSearch": False, "SortOrder": sort})


def get_item(key, shape):
    return ("GetItem", {"ItemShape": READ_SHAPE, "ShapeName": shape, "ItemIds": [("ID", key)]})


READ_KEYS = ["plain", "html", "att", "flag", "internal", "replied", "forwarded", "meeting", "draft", "junk", "junk2", "htmlext", "junkext", "noname"]
READ_SHAPES = ["ItemNormalizedBody", "MessageDetails", "ItemPart"]


def post_norm(lines):
    """Values that depend on the store's contents or footprint, not on the rendering (applied to the lab's saved answers too)."""
    out, volatile = [], set()
    for p, v in lines:
        if p.endswith("/PropertyTag") and v.strip('"').lower() in ("0xe08", "0x6815"):
            volatile.add(p[: -len("/ExtendedFieldURI/PropertyTag")])
        if p.endswith(("/Size", "/TotalCount", "/UnreadCount")) or (p.endswith("/Value") and p[: -len("/Value")] in volatile):
            v = '"<n>"'
        out.append((p, v))
    return out


def build_cases():
    cs = []
    for folder in ("inbox", "junkemail", "sentitems", "drafts"):
        for label, sort in SORTS if folder == "inbox" else SORTS[:1] + SORTS[2:4]:
            cs.append((f"FindItem MailListItem {folder} sort {label}", find_item(folder, sort)))
    cs.append(("FindItem MailListItem inbox unread filter", ("FindItem", dict(find_item("inbox", SORTS[0][1])[1], ViewFilter="Unread"))))
    cs.append(("FindItem MailListItem inbox flagged filter", ("FindItem", dict(find_item("inbox", SORTS[0][1])[1], ViewFilter="Flagged"))))
    for key in READ_KEYS:
        for sh in READ_SHAPES:
            cs.append((f"GetItem {sh} {key}", get_item(key, sh)))
    fs = {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly"}
    cs.append(("GetFolder Folder inbox,junkemail,sentitems,drafts", ("GetFolder", {"FolderShape": fs, "ShapeName": "Folder", "FolderIds": [
        {"__type": "DistinguishedFolderId:#Exchange", "Id": f} for f in ("inbox", "junkemail", "sentitems", "drafts")]})))
    cs.append(("FindFolder Folder msgfolderroot shallow", ("FindFolder", {"FolderShape": fs, "ShapeName": "Folder", "Traversal": "Shallow",
               "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}]})))
    return cs


def resolve(body, ids):
    body = json.loads(json.dumps(body))
    if "ItemIds" in body:
        body["ItemIds"] = [{"__type": "ItemId:#Exchange", "Id": ids[k]} for _, k in body["ItemIds"] if k in ids]
    return body


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(ROOT, "target", "debug", "exmail"))
    ap.add_argument("--only", default=None)
    ap.add_argument("--save", default=None)
    ap.add_argument("--show", action="store_true", help="print both normalised answers of the selected cases")
    ap.add_argument("--lab-save", default=None, help="write the lab's normalised answers to this JSON file (it holds mailbox content: keep it out of the repository)")
    ap.add_argument("--lab-load", default=None, help="compare against answers saved earlier with --lab-save; the lab is not touched")
    a = ap.parse_args()
    import warnings
    warnings.filterwarnings("ignore")
    cache = json.load(open(a.lab_load)) if a.lab_load else {}
    lab = lab2 = None
    if not a.lab_load:
        upn, pw = lab_credentials()
        lab = ec.lab_side()
        from requests_ntlm import HttpNtlmAuth
        u2, p2 = lab_credentials("reatest2")
        lab2 = ec.Side("lab2", ec.LAB_EWS, HttpNtlmAuth(u2, p2), u2)
    srv = None
    lab_ids = {}
    loc_ids = {}
    problems = []
    out = []
    total = 0
    try:
        srv, ports = start_local(a.bin)
        loc = ec.Side("local", f"https://127.0.0.1:{ports['https']}/EWS/Exchange.asmx", ("reatest1@example.com", "Secret-1"), "reatest1@example.com")
        loc2 = ec.Side("local2", loc.url, ("reatest2@example.com", "Secret-1"), "reatest2@example.com")
        if lab:
            for sd in (lab, lab2):
                sweep(sd)
            lab_ids = seed(lab, lab2, lab.smtp, lab2.smtp, "192.0.2.104", 25, problems.append)
            lowa = Owa("lab", LAB_BASE, upn, pw)
        loc_ids = seed(loc, loc2, loc.smtp, loc2.smtp, "127.0.0.1", ports["smtp"], problems.append)
        xowa = Owa("local", f"https://127.0.0.1:{ports['https']}", loc.smtp, "Secret-1")
        for name, (action, body) in build_cases():
            if a.only and a.only.lower() not in name.lower():
                continue
            if action == "GetItem" and not (body["ItemIds"][0][1] in loc_ids and (a.lab_load or body["ItemIds"][0][1] in lab_ids)):
                continue
            res = []
            for side in ("lab", "local"):
                if side == "lab" and a.lab_load:
                    if name not in cache:
                        break
                    res.append(tuple(cache[name]))
                    continue
                owa, ids = (lowa, lab_ids) if side == "lab" else (xowa, loc_ids)
                st, js = owa.call(action, resolve(body, ids))
                js = only_seeded(js)
                lines = []
                flat(js, "", lines, [])
                lines = [(p, v) for p, v in lines if "/Header/ServerVersionInfo" not in p]
                res.append((st, lines))
            if len(res) < 2:
                continue
            if lab and a.lab_save:
                cache[name] = res[0]
            la = [f"{p} = {v}" for p, v in post_norm(res[0][1])]
            lb = [f"{p} = {v}" for p, v in post_norm(res[1][1])]
            if a.show:
                print(f"=== {name} (lab {res[0][0]} / local {res[1][0]})")
                for tag, ls in (("LAB", la), ("LOCAL", lb)):
                    print("--- " + tag)
                    for l in ls:
                        print("  " + l[:200])
            d = [l for l in difflib.unified_diff(la, lb, "lab", "local", lineterm="", n=0) if not l.startswith(("---", "+++", "@@"))]
            if res[0][0] != res[1][0]:
                d.insert(0, f"HTTP status lab={res[0][0]} local={res[1][0]}")
            if d:
                total += len(d)
                out.append(f"### {name}  ({len(d)} differing lines)\n" + "\n".join("  " + x for x in d[:80]))
            else:
                out.append(f"### {name}  identical")
    finally:
        for side in (lab, lab2):
            if side is None:
                continue
            try:
                sweep(side)
            except Exception as e:  # noqa: BLE001
                print(f"WARN cleanup {side.name}: {e}", file=sys.stderr)
        if srv:
            srv.terminate()
            srv.wait()
    if a.lab_save:
        json.dump(cache, open(a.lab_save, "w"))
    text = "\n".join(out) + f"\n\nTotal differing lines: {total}\n" + ("\nSeed problems:\n" + "\n".join(problems) + "\n" if problems else "")
    if a.save:
        open(a.save, "w", encoding="utf-8").write(text)
    print(text)


if __name__ == "__main__":
    main()
