#!/usr/bin/env python3
"""Third batch of lab/exmail ActiveSync comparisons (see eas_compare.py): mail synchronisation as phones do it, folder
operations, policy-key handling per command, Sync/Ping limits, SendMail/SmartReply/SmartForward and ItemOperations
on seeded messages, per protocol version (12.1, 14.1, 16.1).

Fixtures are created through EWS in a folder of their own per scenario (ZZEas<run> <scenario>, below the Inbox of
reatest1) and deleted again at the end of the scenario; mail sent by the scenarios carries the subject token ZZEas<run>
and is removed from both test mailboxes of the lab at the end.  Only reatest1 (and reatest2 as recipient) is used; the
lab passwords come from $EAS_LAB_CREDENTIALS or analysis/raw/lab-credentials.txt and are never printed.  Devices are
the fixed ones CMPZE121/CMPZE141/CMPZE161 (plus fresh CMP* ones for the provisioning scenarios; --cleanup-lab removes
every CMP* device again, as the user, through ECP).

    tests/e2e/.venv/bin/python tests/live/eas_compare_mail.py --only mail [--match text] [--show-same] [--cleanup-lab]
"""
import os
import re
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import eas_compare as C  # noqa: E402
from eas_compare import E, El, decode, encode, scenario, sync_body  # noqa: E402

TOKEN = "ZZEas" + C.RUN
# Elements whose value is random per server or per transport; dropped from the rendered documents.
DROP = {"ConversationId", "ConversationIndex", "EstimatedDataSize", "DateReceived", "InstanceKey"}
C.MASK.update({"Conflict_", "ClientId"})
FIXED = {"12.1": "CMPZE121", "14.1": "CMPZE141", "16.1": "CMPZE161"}
_state = threading.local()


def fixed(ver):
    return FIXED[ver]


def render(el, keep=()):
    """Compact one-line rendering of an element: ids and keys masked, DROP elements removed."""
    if not isinstance(el, El):
        return ""
    if el.tag in DROP:
        return ""
    kids = [c for c in el.children if isinstance(c, El)]
    t = el.text
    if isinstance(t, bytes):
        t = f"<{len(t)} bytes>"
    if not kids:
        if t in (None, ""):
            return f"<{el.tag}/>"
        if el.tag in C.MASK and el.tag not in keep:
            return f"<{el.tag}>#</{el.tag}>"
        return f"<{el.tag}>{str(t).replace(chr(10), ' ').replace(chr(13), '')}</{el.tag}>"
    return f"<{el.tag}>" + "".join(render(c, keep) for c in kids) + f"</{el.tag}>"


def hdrs(r):
    return sorted(k.lower() for k in r.headers if k.lower() not in C.NOISE)


def show(r, keep=()):
    """status + decoded body of a reply, ids masked."""
    s = f"{r.status_code}"
    if r.content and C.WBXML in r.headers.get("Content-Type", ""):
        try:
            s += " " + render(decode(r.content), keep)
        except Exception as e:  # noqa: BLE001
            s += f" undecodable({e})"
    elif not r.content:
        s += " empty"
    return s


def lines(out):
    return "\n      ".join(out)


# ------------------------------------------------------------------------------------------------ fixtures (EWS)

def ews(ep, body):
    return C._ews(ep, "reatest1@contoso.com", body)


def mk_folder(ep, name):
    x = ews(ep, f'<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderId><m:Folders><t:Folder>'
                f'<t:DisplayName>{name}</t:DisplayName></t:Folder></m:Folders></m:CreateFolder>')
    m = re.search(r'<t:FolderId Id="([^"]+)"', x)
    assert m, x[:400]
    return m.group(1)


def rm_folder(ep, fid):
    try:
        ews(ep, f'<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{fid}"/></m:FolderIds></m:DeleteFolder>')
    except Exception as e:  # noqa: BLE001
        print("folder cleanup failed:", e)


def ext_time(ts):
    return ('<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0xe06" PropertyType="SystemTime"/>'
            f'<t:Value>{ts}</t:Value></t:ExtendedProperty>')


def mk_msg(ep, fid, subject, body="plain body", html=False, read=True, importance="Normal", cats=(), flag=None, received=None):
    cat = "<t:Categories>" + "".join(f"<t:String>{c}</t:String>" for c in cats) + "</t:Categories>" if cats else ""
    fl = f"<t:Flag><t:FlagStatus>{flag}</t:FlagStatus></t:Flag>" if flag else ""
    x = ews(ep, f'''<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:FolderId Id="{fid}"/></m:SavedItemFolderId><m:Items><t:Message>
        <t:Subject>{subject}</t:Subject><t:Body BodyType="{'HTML' if html else 'Text'}">{body}</t:Body>{cat}<t:Importance>{importance}</t:Importance>
        <t:From><t:Mailbox><t:EmailAddress>reatest2@contoso.com</t:EmailAddress></t:Mailbox></t:From>
        <t:ToRecipients><t:Mailbox><t:EmailAddress>reatest1@contoso.com</t:EmailAddress></t:Mailbox></t:ToRecipients>
        <t:IsRead>{'true' if read else 'false'}</t:IsRead>{fl}{ext_time(received) if received else ''}</t:Message></m:Items></m:CreateItem>''')
    assert 'ResponseClass="Success"' in x, x[:500]


def rel(days):
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - days * 86400))


def seed(ep, name, n=8):
    """A folder with n messages: m1 oldest ... mN newest; m2 flagged+categories, m3 unread html, m4 long html, m5 high importance."""
    fid = mk_folder(ep, f"{TOKEN} {name}")
    ages = [100, 40, 20, 10, 5, 2, 0.5, 0.1]
    for i in range(1, n + 1):
        kw = {}
        if i == 2:
            kw.update(flag="Flagged", cats=("Red category", "Blue category"))
        if i == 3:
            kw.update(html=True, read=False, body="&lt;html&gt;&lt;body&gt;&lt;p&gt;hello &lt;b&gt;bold&lt;/b&gt; world&lt;/p&gt;&lt;/body&gt;&lt;/html&gt;")
        if i == 4:
            kw.update(html=True, body="&lt;html&gt;&lt;body&gt;" + "&lt;p&gt;paragraph number %d with some filler text&lt;/p&gt;" * 1 % i * 1 + "&lt;p&gt;x&lt;/p&gt;" * 400 + "&lt;/body&gt;&lt;/html&gt;")
        if i == 5:
            kw.update(importance="High")
        if i == 6:
            kw.update(body="word " * 3000)
        mk_msg(ep, fid, f"{TOKEN} {name} m{i}", received=rel(ages[i - 1]), **kw)
    return fid


class Fx:
    """Seeded folder for one scenario: created lazily, removed when the scenario is over."""

    def __init__(self, ep, name, n=8):
        self.ep, self.name, self.n = ep, name, n

    def __enter__(self):
        self.fid = seed(self.ep, self.name, self.n)
        return self

    def __exit__(self, *a):
        rm_folder(self.ep, self.fid)

    def cid(self, device, ver):
        """EAS CollectionId of the folder on this device (hierarchy synced from 0)."""
        r = self.ep.request("FolderSync", C.fs("0"), device=device, ver=ver)
        for a in decode(r.content).find("Changes").find_all("Add"):
            if a.get("DisplayName") == f"{TOKEN} {self.name}":
                return a.get("ServerId")
        raise AssertionError("fixture folder not in the hierarchy")


def sk(ep, device, ver, cid, *opts, key="0"):
    """Sync from key 0 (the initial empty answer) and returns (sync key after it)."""
    r = ep.request("Sync", sync_body(key, cid, *opts), device=device, ver=ver)
    return decode(r.content).find("Collections").find("Collection").get("SyncKey")


def adds_of(r):
    d = decode(r.content)
    c = d.find("Collections").find("Collection") if d.find("Collections") is not None else None
    cm = c.find("Commands") if c is not None else None
    return [x for x in (cm.children if cm is not None else []) if isinstance(x, El)]


def subj(el):
    ad = el.find("ApplicationData")
    return (ad.get("Subject") if ad is not None else None) or "?"


def short(s):
    return s.replace(TOKEN + " ", "")


def drain(ep, device, ver, cid, key, *opts, window=None, limit=20, fresh=False):
    """Syncs until no MoreAvailable; returns (rows, final key). rows: (page, tag, subject, rendered)."""
    rows = []
    page = 0
    if fresh:
        key = sk(ep, device, ver, cid)
    while page < limit:
        page += 1
        extra = [E("WindowSize", str(window))] if window is not None else []
        extra += list(opts)
        r = ep.request("Sync", sync_body(key, cid, E("GetChanges", "1"), *extra), device=device, ver=ver)
        if not r.content:
            rows.append((page, "empty", "", ""))
            break
        d = decode(r.content)
        if d.find("Collections") is None:
            rows.append((page, "error", "", show(r)))
            break
        c = d.find("Collections").find("Collection")
        key = c.get("SyncKey") or key
        for x in adds_of(r):
            rows.append((page, x.tag, short(subj(x)), render(x)))
        if c.find("MoreAvailable") is None:
            rows.append((page, "end", "", f"status={c.get('Status')}"))
            break
    return rows, key


def fmt_rows(rows, full=False):
    return [f"p{p} {t} {s}" + (f" {d}" if full else "") for p, t, s, d in rows]


VERS = ("12.1", "14.1", "16.1")


def mail(name, fn):
    scenario("mail", name, shared=True, serial=True)(fn)


# ------------------------------------------------------------------------------------------------ Sync of mail

def sc_initial(ep, device):
    out = []
    with Fx(ep, "initial") as fx:
        for ver in VERS:
            dev = fixed(ver)
            cid = fx.cid(dev, ver)
            r0 = ep.request("Sync", sync_body("0", cid), device=dev, ver=ver)
            out.append(f"{ver} key0: " + show(r0))
            key = decode(r0.content).find("Collections").find("Collection").get("SyncKey")
            for win in (None, 3, 1):
                rows, _ = drain(ep, dev, ver, cid, key, window=win, fresh=True)
                out.append(f"{ver} window {win}: " + " | ".join(fmt_rows(rows)))
            rows, _ = drain(ep, dev, ver, cid, key, E("Options", E("FilterType", "0"), E("MIMETruncation", "0")), window=100, fresh=True)
            out.append(f"{ver} with options (full row of m1 and m2):")
            for p, t, s, d in rows:
                if s in ("initial m1", "initial m2", "initial m3", "initial m5"):
                    out.append(f"      {s}: {d}")
    return lines(out)


mail("mail initial sync windows", sc_initial)


def sc_filters(ep, device):
    out = []
    with Fx(ep, "filter") as fx:
        for ver in ("14.1", "16.1"):
            dev = fixed(ver)
            cid = fx.cid(dev, ver)
            key = sk(ep, dev, ver, cid)
            for ft in ("0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "x", "-1"):
                rows, _ = drain(ep, dev, ver, cid, key, E("Options", E("FilterType", ft)), window=100, fresh=True)
                out.append(f"{ver} filter {ft}: " + " ".join(s.replace("filter ", "") for p, t, s, d in rows if t == "Add") + " | " + " ".join(d for p, t, s, d in rows if t in ("end", "empty")))
            key = sk(ep, dev, ver, cid)
            r = ep.request("Sync", sync_body(key, cid, E("GetChanges", "1"), E("Options", E("FilterType", "4"), E("Class", "Email"))), device=dev, ver=ver)
            out.append(f"{ver} filter+class: " + short(show(r))[:150])
            # GetItemEstimate per filter
            for ft in ("0", "3", "5"):
                ge = E("GetItemEstimate:GetItemEstimate", E("Collections", E("Collection", E("AirSync:SyncKey", key), E("CollectionId", cid), E("AirSync:Options", E("AirSync:FilterType", ft)))))
                if ver == "14.1" or ver == "16.1":
                    ge = E("GetItemEstimate:GetItemEstimate", E("Collections", E("Collection", E("AirSync:SyncKey", key), E("CollectionId", cid), E("AirSync:Options", E("AirSync:FilterType", ft)))))
                out.append(f"{ver} estimate {ft}: " + show(ep.request("GetItemEstimate", ge, device=dev, ver=ver), keep=("Estimate",)))
    return lines(out)


mail("mail filter types", sc_filters)


def sc_bodies(ep, device):
    out = []
    with Fx(ep, "body") as fx:
        for ver in VERS:
            dev = fixed(ver)
            cid = fx.cid(dev, ver)
            key = sk(ep, dev, ver, cid)
            cases = []
            if ver == "12.1":
                cases += [("none", []), ("trunc 0", [E("Truncation", "0")]), ("trunc 1", [E("Truncation", "1")]), ("trunc 4", [E("Truncation", "4")]),
                          ("trunc 7", [E("Truncation", "7")]), ("mime 0", [E("MIMESupport", "0")]), ("mime 1", [E("MIMESupport", "1")]),
                          ("mime 2", [E("MIMESupport", "2")]), ("mime 2 trunc", [E("MIMESupport", "2"), E("MIMETruncation", "1")]),
                          ("mime trunc 8", [E("MIMESupport", "2"), E("MIMETruncation", "8")])]
            else:
                BP = lambda t, *k: E("AirSyncBase:BodyPreference", E("Type", t), *k)  # noqa: E731
                cases += [("none", []), ("text", [BP("1")]), ("text trunc 0", [BP("1", E("TruncationSize", "0"))]), ("text trunc 10", [BP("1", E("TruncationSize", "10"))]),
                          ("html", [BP("2")]), ("html trunc 50", [BP("2", E("TruncationSize", "50"))]), ("html allornone", [BP("2", E("TruncationSize", "50"), E("AllOrNone", "1"))]),
                          ("rtf", [BP("3")]), ("mime", [BP("4")]), ("mime trunc 200", [BP("4", E("TruncationSize", "200"))]), ("mime allornone", [BP("4", E("TruncationSize", "200"), E("AllOrNone", "1"))]),
                          ("preview 20", [BP("1", E("Preview", "20"))]), ("preview 0", [BP("1", E("Preview", "0"))]), ("preview 256", [BP("1", E("Preview", "256"))]),
                          ("type 5", [BP("5")]), ("type 0", [BP("0")]),
                          ("text+html", [BP("1", E("TruncationSize", "20")), BP("2", E("TruncationSize", "30"))]),
                          ("html+text", [BP("2", E("TruncationSize", "30")), BP("1", E("TruncationSize", "20"))]),
                          ("mime+mimesupport", [E("MIMESupport", "2"), BP("4")]), ("mimesupport 1", [E("MIMESupport", "1"), BP("2")]),
                          ("mimesupport 0", [E("MIMESupport", "0"), BP("1")])]
                if ver == "16.1":
                    cases += [("bodypart html", [E("AirSyncBase:BodyPartPreference", E("Type", "2"), E("TruncationSize", "40"))]),
                              ("bodypart text allornone", [E("AirSyncBase:BodyPartPreference", E("Type", "1"), E("TruncationSize", "40"), E("AllOrNone", "1"))]),
                              ("bodypart + body", [BP("1", E("TruncationSize", "5")), E("AirSyncBase:BodyPartPreference", E("Type", "2"), E("TruncationSize", "40"))]),
                              ("bodypart preview", [E("AirSyncBase:BodyPartPreference", E("Type", "1"), E("Preview", "30"))])]
            for label, opts in cases:
                rows, _ = drain(ep, dev, ver, cid, key, E("Options", *opts), window=100, fresh=True)
                pick = {s: d for p, t, s, d in rows if t == "Add"}
                keep = ("body m1", "body m3", "body m4", "body m6")
                out.append(f"{ver} {label}:")
                for k in keep:
                    d = pick.get(k, "-")
                    d = re.sub(r"<(From|To|Subject|DisplayTo|ThreadTopic|Importance|Read|MessageClass|ContentClass|InternetCMessageId|Flag|Categories|NativeBodyType)>.*?</\1>", "", d) if d != "-" else d
                    out.append(f"      {k[5:]}: {d[:420]}")
    return lines(out)


mail("mail body preferences", sc_bodies)


def sc_client_changes(ep, device):
    """Read/flag/category changes from the device, deletes (DeletesAsMoves 0/1), conflicts, replays."""
    out = []
    for ver in VERS:
        with Fx(ep, "chg" + ver.replace(".", ""), 5) as fx:
            dev = fixed(ver)
            cid = fx.cid(dev, ver)
            key = sk(ep, dev, ver, cid)
            r = ep.request("Sync", sync_body(key, cid, E("GetChanges", "1"), E("WindowSize", "100")), device=dev, ver=ver)
            c = decode(r.content).find("Collections").find("Collection")
            key = c.get("SyncKey")
            ids = {short(subj(x)).split()[-1]: x.get("ServerId") for x in adds_of(r)}
            out.append(f"{ver} initial: {sorted(ids)}")

            def push(label, cmds, key, extra=()):
                rr = ep.request("Sync", sync_body(key, cid, *extra, E("Commands", *cmds)), device=dev, ver=ver)
                out.append(f"{ver} {label}: " + show(rr))
                try:
                    return decode(rr.content).find("Collections").find("Collection").get("SyncKey") or key
                except Exception:  # noqa: BLE001
                    return key
            key = push("read m1", [E("Change", E("ServerId", ids["m1"]), E("ApplicationData", E("Email:Read", "0")))], key)
            key = push("flag m3", [E("Change", E("ServerId", ids["m3"]), E("ApplicationData", E("Email:Flag", E("Email:Status", "2"), E("Email:FlagType", "Flag for follow up"))))], key)
            key = push("clear flag m2", [E("Change", E("ServerId", ids["m2"]), E("ApplicationData", E("Email:Flag")))], key)
            key = push("complete flag m3", [E("Change", E("ServerId", ids["m3"]), E("ApplicationData", E("Email:Flag", E("Email:Status", "1"))))], key)
            if ver != "12.1":
                key = push("categories m4", [E("Change", E("ServerId", ids["m4"]), E("ApplicationData", E("Email:Categories", E("Email:Category", "Green"))))], key)
            key = push("change unknown id", [E("Change", E("ServerId", cid + ":99999"), E("ApplicationData", E("Email:Read", "1")))], key)
            key = push("change bad id", [E("Change", E("ServerId", "abc"), E("ApplicationData", E("Email:Read", "1")))], key)
            key = push("change subject", [E("Change", E("ServerId", ids["m5"]), E("ApplicationData", E("Email:Subject", "x")))], key)
            key = push("add email", [E("Add", E("ClientId", "c1"), E("ApplicationData", E("Email:Subject", "x")))], key)
            key = push("delete+change same", [E("Delete", E("ServerId", ids["m5"])), E("Change", E("ServerId", ids["m5"]), E("ApplicationData", E("Email:Read", "1")))], key)
            # server then reflects the client changes (second sync)
            rows, key = drain(ep, dev, ver, cid, key, window=100)
            out.append(f"{ver} server view after changes: " + " | ".join(fmt_rows(rows)))
            # a fresh sync from 0 shows the state
            key2 = sk(ep, dev, ver, cid)
            rows, _ = drain(ep, dev, ver, cid, key2, window=100)
            for p, t, s, d in rows:
                if t == "Add" and s.endswith(("m1", "m2", "m3", "m4")):
                    d = re.sub(r"<(From|To|Subject|DisplayTo|ThreadTopic|MessageClass|ContentClass|InternetCMessageId|Body|NativeBodyType|Importance|DateReceived)>.*?</\1>", "", d)
                    d = re.sub(r"<Body>.*?</Body>", "", d)
                    out.append(f"{ver} after {s}: {d[:300]}")
            # conflicts: server changes m1 (EWS read=unread->read), client changes m1 at the same time
            # soft/hard delete from the device, with DeletesAsMoves on and off
            key = push("delete m1 (DeletesAsMoves default)", [E("Delete", E("ServerId", ids["m1"]))], key)
            key = push("delete m2 (DeletesAsMoves 0)", [E("Delete", E("ServerId", ids["m2"]))], key, extra=[E("DeletesAsMoves", "0")])
            key = push("delete m2 again", [E("Delete", E("ServerId", ids["m2"]))], key, extra=[E("DeletesAsMoves", "0")])
            key = push("delete m3 (DeletesAsMoves 1)", [E("Delete", E("ServerId", ids["m3"]))], key, extra=[E("DeletesAsMoves", "1")])
            key = push("delete unknown", [E("Delete", E("ServerId", cid + ":99999"))], key)
            key = push("fetch m4", [E("Fetch", E("ServerId", ids["m4"]))], key)
            rows, key = drain(ep, dev, ver, cid, key, window=100)
            out.append(f"{ver} after deletes: " + " | ".join(fmt_rows(rows)))
            # replay of the previous sync key and of a stale one
            out.append(f"{ver} stale key: " + show(ep.request("Sync", sync_body("1", cid), device=dev, ver=ver)))
    return lines(out)


mail("mail client changes and deletes", sc_client_changes)


def sc_conflict(ep, device):
    out = []
    for ver in ("14.1", "16.1"):
        for conflict in (None, "0", "1"):
            with Fx(ep, f"cf{conflict}" + ver.replace(".", ""), 2) as fx:
                dev = fixed(ver)
                cid = fx.cid(dev, ver)
                key = sk(ep, dev, ver, cid)
                r = ep.request("Sync", sync_body(key, cid, E("GetChanges", "1")), device=dev, ver=ver)
                key = decode(r.content).find("Collections").find("Collection").get("SyncKey")
                ids = {short(subj(x)).split()[-1]: x.get("ServerId") for x in adds_of(r)}
                # server side: m1 flagged through EWS (m1 changes on the server)
                x = ews(ep, f'''<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:FolderId Id="{fx.fid}"/></m:ParentFolderIds></m:FindItem>''')
                iid = re.findall(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]+)"', x)[0]
                ews(ep, f'''<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{iid[0]}" ChangeKey="{iid[1]}"/><t:Updates>
                    <t:SetItemField><t:FieldURI FieldURI="message:IsRead"/><t:Message><t:IsRead>false</t:IsRead></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>''')
                # client changes both messages (m1 and m2: the one the server changed is in conflict)
                extra = [E("Options", E("Conflict", conflict))] if conflict is not None else []
                cmds = [E("Change", E("ServerId", sid), E("ApplicationData", E("Email:Read", "1"))) for sid in ids.values()]
                r = ep.request("Sync", sync_body(key, cid, E("GetChanges", "1"), *extra, E("Commands", *cmds)), device=dev, ver=ver)
                out.append(f"{ver} conflict={conflict}: " + show(r))
    return lines(out)


mail("mail conflict handling", sc_conflict)


def sc_server_changes(ep, device):
    """Changes made on the server (EWS) show up in the next Sync as Add/Change/Delete (both versions)."""
    out = []
    for ver in ("14.1", "16.1"):
        with Fx(ep, "srv" + ver.replace(".", ""), 3) as fx:
            dev = fixed(ver)
            cid = fx.cid(dev, ver)
            key = sk(ep, dev, ver, cid)
            rows, key = drain(ep, dev, ver, cid, key, window=100)
            out.append(f"{ver} base: " + " | ".join(fmt_rows(rows)))
            x = ews(ep, f'<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ParentFolderIds><t:FolderId Id="{fx.fid}"/></m:ParentFolderIds></m:FindItem>')
            ids = re.findall(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]+)"', x)
            ews(ep, f'''<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{ids[0][0]}" ChangeKey="{ids[0][1]}"/><t:Updates>
                <t:SetItemField><t:FieldURI FieldURI="message:IsRead"/><t:Message><t:IsRead>false</t:IsRead></t:Message></t:SetItemField>
                <t:SetItemField><t:FieldURI FieldURI="item:Importance"/><t:Message><t:Importance>High</t:Importance></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>''')
            ews(ep, f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{ids[1][0]}"/></m:ItemIds></m:DeleteItem>')
            ews(ep, f'<m:DeleteItem DeleteType="MoveToDeletedItems"><m:ItemIds><t:ItemId Id="{ids[2][0]}"/></m:ItemIds></m:DeleteItem>')
            mk_msg(ep, fx.fid, f"{TOKEN} srv{ver.replace('.', '')} new", received=rel(0))
            time.sleep(1)
            rows, key = drain(ep, dev, ver, cid, key, window=100)
            out.append(f"{ver} server changes (full):")
            for p, t, s, d in rows:
                out.append(f"      p{p} {t} {s} {re.sub(r'<(From|To|Subject|DisplayTo|ThreadTopic|InternetCMessageId|Body>.*?</Body)>', '', d)[:300]}")
    return lines(out)


mail("mail server changes", sc_server_changes)


def sc_sync_limits(ep, device):
    out = []
    with Fx(ep, "lim", 2) as fx:
        for ver in VERS:
            dev = fixed(ver)
            cid = fx.cid(dev, ver)
            for label, kw in [("wait 0", dict(wait=0)), ("wait 1", dict(wait=1)), ("wait 59", dict(wait=59)), ("wait 60", dict(wait=60)), ("wait 61", dict(wait=61)),
                              ("wait -1", dict(wait=-1)), ("hbi 0", dict(hbi=0)), ("hbi 9", dict(hbi=9)), ("hbi 10", dict(hbi=10)), ("hbi 59", dict(hbi=59)),
                              ("hbi 3540", dict(hbi=3540)), ("hbi 3541", dict(hbi=3541)), ("hbi 99999999999", dict(hbi="99999999999")), ("win 0", dict(win=0)),
                              ("win 1", dict(win=1)), ("win 512", dict(win=512)), ("win 513", dict(win=513)), ("win 100000", dict(win=100000)),
                              ("win -1", dict(win=-1))]:
                # a wait on a collection with nothing new would block: use key 0 (answers at once)
                t0 = time.time()
                r = ep.request("Sync", sync_body("0", cid, **kw), device=dev, ver=ver)
                out.append(f"{ver} {label}: " + show(r) + f" {'slow' if time.time() - t0 > 8 else ''}")
            # collection level WindowSize and Options
            for label, extra in [("coll window 0", [E("WindowSize", "0")]), ("coll window 513", [E("WindowSize", "513")]), ("coll window 5", [E("WindowSize", "5")]),
                                 ("getchanges 0", [E("GetChanges", "0")]), ("getchanges abc", [E("GetChanges", "abc")]), ("getchanges omitted", []),
                                 ("deletesasmoves abc", [E("DeletesAsMoves", "abc")]), ("conflict 2", [E("Conflict", "2")]),
                                 ("class mismatch", [E("Class", "Calendar")]), ("supported", [E("Supported", E("Email:Read"))])]:
                r = ep.request("Sync", sync_body("0", cid, *extra), device=dev, ver=ver)
                out.append(f"{ver} {label}: " + show(r))
    return lines(out)


mail("mail sync limits", sc_sync_limits)


def sc_partial(ep, device):
    """Empty/short Sync re-issue (Partial, Collections omitted) with and without a previous full request."""
    out = []
    with Fx(ep, "part", 2) as fx:
        for ver in ("14.1", "16.1"):
            dev = fixed(ver)
            cid = fx.cid(dev, ver)
            key = sk(ep, dev, ver, cid)
            out.append(f"{ver} no body: " + show(ep.request("Sync", None, device=dev, ver=ver, ctype=None)))
            out.append(f"{ver} empty sync: " + show(ep.request("Sync", E("AirSync:Sync"), device=dev, ver=ver)))
            out.append(f"{ver} partial only: " + show(ep.request("Sync", E("AirSync:Sync", E("Partial")), device=dev, ver=ver)))
            full = sync_body(key, cid, E("GetChanges", "1"), E("Options", E("FilterType", "0")), E("WindowSize", "100"))
            r = ep.request("Sync", full, device=dev, ver=ver)
            out.append(f"{ver} full: " + show(r))
            d = decode(r.content) if r.content else None
            if d is None or d.find("Collections") is None:
                out.append(f"{ver} no collections after full request, stop")
                continue
            key = d.find("Collections").find("Collection").get("SyncKey")
            # next request only collections ids and keys, Partial
            part = E("AirSync:Sync", E("Collections", E("AirSync:Collection", E("SyncKey", key), E("CollectionId", cid))), E("Partial"))
            out.append(f"{ver} partial with collection: " + show(ep.request("Sync", part, device=dev, ver=ver)))
            out.append(f"{ver} partial after (key reuse): " + show(ep.request("Sync", part, device=dev, ver=ver)))
    return lines(out)


mail("mail partial and empty sync", sc_partial)


# ------------------------------------------------------------------------------------------------ folder operations

def hier(ep, dev, ver, key, names):
    r = ep.request("FolderSync", C.fs(key), device=dev, ver=ver)
    d = decode(r.content)
    if d.find("Status") is None or d.find("Status").text != "1":
        return key, show(r)
    new = d.find("SyncKey").text
    ch = d.find("Changes")
    parts = []
    for c in (ch.children if ch is not None else []):
        if not isinstance(c, El) or c.tag == "Count":
            continue
        sid = c.get("ServerId")
        if c.tag in ("Add", "Update"):
            names[sid] = c.get("DisplayName")
        if c.tag == "Add" and c.get("DisplayName") not in C.DEFAULT_FOLDERS and not (c.get("DisplayName") or "").startswith(TOKEN):
            continue
        if c.tag in ("Add", "Update") and c.get("DisplayName") in C.DEFAULT_FOLDERS:
            continue
        parts.append(f"{c.tag}({names.get(sid, '?')} parent={names.get(c.get('ParentId'), c.get('ParentId'))} type={c.get('Type')})")
    return new, " ".join(parts) or "(none)"


def sc_folders(ep, device, versions=VERS):
    out = []
    for ver in versions:
        dev = "CMPZF" + ver.replace(".", "")
        names = {}
        r = ep.request("FolderSync", C.fs("0"), device=dev, ver=ver)
        d = decode(r.content)
        inbox = None
        for a in d.find("Changes").find_all("Add"):
            names[a.get("ServerId")] = a.get("DisplayName")
            if a.get("Type") == "2":
                inbox = a.get("ServerId")
        key = d.find("SyncKey").text
        ids = {}
        n = f"{TOKEN}f{ver.replace('.', '')}"

        def call(label, cmd, body):
            rr = ep.request(cmd, body, device=dev, ver=ver)
            out.append(f"{ver} {label}: " + show(rr))
            try:
                dd = decode(rr.content)
                return dd.find("SyncKey").text, dd.find("ServerId").text
            except Exception:  # noqa: BLE001
                return None, None
        FC = lambda k, parent, name, typ: E("FolderHierarchy:FolderCreate", E("SyncKey", k), E("ParentId", parent), E("DisplayName", name), E("Type", typ))  # noqa: E731
        k, sid = call("create under 0", "FolderCreate", FC(key, "0", n + "a", "12"))
        ids["a"] = sid
        key = k or key
        key, h = hier(ep, dev, ver, key, names)
        out.append(f"{ver} incremental after create: {h}")
        k, sid = call("create child", "FolderCreate", FC(key, ids["a"], n + "b", "12"))
        ids["b"] = sid
        key = k or key
        k, sid = call("create duplicate", "FolderCreate", FC(key, "0", n + "a", "12"))
        key = k or key
        call("create parent unknown", "FolderCreate", FC(key, "999999", n + "z", "12"))
        call("create parent abc", "FolderCreate", FC(key, "abc", n + "z", "12"))
        k, sid = call("create under inbox", "FolderCreate", FC(key, inbox, n + "c", "12"))
        ids["c"] = sid
        key = k or key
        call("create bad type 5 (inbox type)", "FolderCreate", FC(key, "0", n + "t5", "2"))
        for typ in ("1", "13", "14", "15", "17", "8", "9", "10", "99"):
            k, sid = call(f"create type {typ}", "FolderCreate", FC(key, "0", n + "t" + typ, typ))
            key = k or key
            if sid:
                ids["t" + typ] = sid
        call("create empty name", "FolderCreate", FC(key, "0", "", "12"))
        call("create reserved name Inbox", "FolderCreate", FC(key, "0", "Inbox", "12"))
        call("create name with slash", "FolderCreate", FC(key, "0", n + "x/y", "12"))
        call("create name too long", "FolderCreate", FC(key, "0", "n" * 300, "12"))
        call("create stale key", "FolderCreate", FC("1", "0", n + "q", "12"))
        call("create no type", "FolderCreate", E("FolderHierarchy:FolderCreate", E("SyncKey", key), E("ParentId", "0"), E("DisplayName", n + "nt")))
        call("create key 0", "FolderCreate", FC("0", "0", n + "k0", "12"))
        key, h = hier(ep, dev, ver, key, names)
        out.append(f"{ver} incremental after creates: {h}")
        FU = lambda k, sid, parent, name: E("FolderHierarchy:FolderUpdate", E("SyncKey", k), E("ServerId", sid), E("ParentId", parent), E("DisplayName", name))  # noqa: E731
        k, _ = call("rename a", "FolderUpdate", FU(key, ids["a"], "0", n + "A2"))
        key = k or key
        k, _ = call("move b under inbox", "FolderUpdate", FU(key, ids["b"], inbox, n + "b"))
        key = k or key
        key, h = hier(ep, dev, ver, key, names)
        out.append(f"{ver} incremental after rename+move: {h}")
        call("update default folder", "FolderUpdate", FU(key, inbox, "0", "ZZEasRenamedInbox"))
        call("update unknown", "FolderUpdate", FU(key, "999999", "0", "x"))
        k, _ = call("move a under its child (loop)", "FolderUpdate", FU(key, ids["a"], ids["b"], n + "A2"))
        key = k or key
        call("update to duplicate name", "FolderUpdate", FU(key, ids["b"], "0", n + "A2"))
        call("update to existing default name", "FolderUpdate", FU(key, ids["b"], "0", "Calendar"))
        call("update no parent", "FolderUpdate", E("FolderHierarchy:FolderUpdate", E("SyncKey", key), E("ServerId", ids["b"]), E("DisplayName", "q")))
        FD = lambda k, sid: E("FolderHierarchy:FolderDelete", E("SyncKey", k), E("ServerId", sid))  # noqa: E731
        call("delete default folder", "FolderDelete", FD(key, inbox))
        call("delete unknown", "FolderDelete", FD(key, "999999"))
        call("delete a (with child b moved away)", "FolderDelete", FD(key, ids["a"]))
        for nm in list(ids):
            if nm not in ("a",):
                k, _ = call(f"delete {nm}", "FolderDelete", FD(key, ids[nm]))
                key = k or key
        key, h = hier(ep, dev, ver, key, names)
        out.append(f"{ver} incremental after deletes: {h}")
        out.append(f"{ver} hierarchy replay: " + show(ep.request("FolderSync", C.fs("1"), device=dev, ver=ver)))
        # tidy whatever is left (this prefix only)
        r = ep.request("FolderSync", C.fs("0"), device=dev, ver=ver)
        d = decode(r.content)
        key = d.find("SyncKey").text
        leftovers = [a.get("ServerId") for a in d.find("Changes").find_all("Add") if (a.get("DisplayName") or "").startswith(TOKEN + "f")]
        for sid in leftovers:
            rr = ep.request("FolderDelete", FD(key, sid), device=dev, ver=ver)
            try:
                key = decode(rr.content).find("SyncKey").text
            except Exception:  # noqa: BLE001
                pass
        out.append(f"{ver} leftover folders removed: {len(leftovers)}")
    return lines(out)


for _v in VERS:
    # one scenario per version (own device each) so that the lab's error delay (about 20 s per refused request) overlaps
    scenario("mailf", f"folder create/update/delete {_v}", shared=True, serial=True)(lambda ep, device, _v=_v: sc_folders(ep, device, (_v,)))


# ------------------------------------------------------------------------------------------------ policy per command

def sc_policy(ep, device, versions=("12.1", "14.1", "16.1")):
    out = []
    cmds = {
        "FolderSync": C.fs("0"), "Sync": sync_body("0", "5"), "GetItemEstimate": E("GetItemEstimate:GetItemEstimate", E("Collections", E("Collection", E("AirSync:SyncKey", "0"), E("CollectionId", "5")))),
        "Ping": E("Ping:Ping", E("HeartbeatInterval", "60"), E("Folders", E("Folder", E("Id", "5"), E("Class", "Email")))),
        "Search": E("Search:Search", E("Store", E("Name", "GAL"), E("Query", "reatest"), E("Options", E("Range", "0-1")))),
        "ItemOperations": E("ItemOperations:ItemOperations"), "SendMail": E("ComposeMail:SendMail", E("ClientId", "1")),
        "MoveItems": E("Move:MoveItems"), "MeetingResponse": E("MeetingResponse:MeetingResponse"),
        "Settings": E("Settings:Settings", E("Oof", E("Get", E("BodyType", "Text")))),
        "ResolveRecipients": E("ResolveRecipients:ResolveRecipients", E("To", "reatest2")), "ValidateCert": E("ValidateCert:ValidateCert"),
        "FolderCreate": E("FolderHierarchy:FolderCreate"), "FolderUpdate": E("FolderHierarchy:FolderUpdate"), "FolderDelete": E("FolderHierarchy:FolderDelete"),
    }
    for ver in versions:
        dev = f"{device}{ver.replace('.', '')}"
        for key in ("0", "1", "123456789", "abc", "-1", "4294967295", ""):
            for name, body in cmds.items():
                if name in ("Ping",) and key in ("-1", ""):
                    continue
                hd = {"X-MS-PolicyKey": key}
                try:
                    r = ep.request(name, body, device=dev, ver=ver, headers=hd, timeout=40)
                    out.append(f"{ver} {name} key={key!r}: " + show(r) + f" {hdrs(r) if r.status_code != 200 else ''}")
                except Exception as e:  # noqa: BLE001
                    out.append(f"{ver} {name} key={key!r}: ERROR {type(e).__name__}")
    return lines(out)


for _v in VERS:
    scenario("policy2", f"policy key on every command, unprovisioned device {_v}")(lambda ep, device, _v=_v: sc_policy(ep, device, (_v,)))


def sc_policy_after(ep, device, versions=("12.1", "14.1", "16.1")):
    """After a complete Provision: the right key, the previous key, the key as query parameter (base64 form is below)."""
    out = []
    for ver in versions:
        dev = f"{device}{ver.replace('.', '')}"
        pr = C.provision_phase1(ep, dev, ver) if hasattr(C, "provision_phase1") else None
        out.append(f"{ver} phase1: {show(pr)[:300]}")
        pk = decode(pr.content).find("Policies").find("Policy").find("PolicyKey").text
        ack = C.provision_ack(ep, dev, pk, ver)
        out.append(f"{ver} ack: {show(ack)}")
        final = decode(ack.content).find("Policies").find("Policy").find("PolicyKey").text
        probes = {
            "FolderSync": C.fs("0"), "Sync": sync_body("0", "5"),
            "Search": E("Search:Search", E("Store", E("Name", "GAL"), E("Query", "reatest"), E("Options", E("Range", "0-1")))),
            "Settings": E("Settings:Settings", E("Oof", E("Get", E("BodyType", "Text")))),
            "GetItemEstimate": E("GetItemEstimate:GetItemEstimate", E("Collections", E("Collection", E("AirSync:SyncKey", "0"), E("CollectionId", "5")))),
            "Ping": E("Ping:Ping", E("HeartbeatInterval", "60"), E("Folders", E("Folder", E("Id", "5"), E("Class", "Email")))),
        }
        for label, key in [("final", final), ("temporary", pk), ("final+1", str(int(final) + 1)), ("0", "0")]:
            for name, body in probes.items():
                r = ep.request(name, body, device=dev, ver=ver, headers={"X-MS-PolicyKey": key}, timeout=40)
                out.append(f"{ver} key {label} {name}: " + show(r) + f" {hdrs(r) if r.status_code != 200 else ''}")
        # provision again after being provisioned, with a wrong ack
        r = ep.request("Provision", E("Provision:Provision", E("Policies", E("Policy", E("PolicyType", "MS-EAS-Provisioning-WBXML"), E("PolicyKey", "999"), E("Status", "1")))), device=dev, ver=ver)
        out.append(f"{ver} ack with wrong key: " + show(r))
        r = ep.request("Provision", E("Provision:Provision", E("Policies", E("Policy", E("PolicyType", "MS-EAS-Provisioning-WBXML")))), device=dev, ver=ver)
        out.append(f"{ver} second download: " + show(r)[:400])
    return lines(out)


for _v in VERS:
    scenario("policy2", f"policy after provisioning {_v}")(lambda ep, device, _v=_v: sc_policy_after(ep, device, (_v,)))


# ------------------------------------------------------------------------------------------------ HTTP layer extras

def b64_query(cmd, device, dtype, ver=141, user=None, policy=None, locale=0x0409, extra=b""):
    import base64
    import struct
    b = bytes([ver, cmd]) + struct.pack("<H", locale) + bytes([len(device)]) + device.encode()
    b += (bytes([4]) + struct.pack("<I", policy)) if policy is not None else bytes([0])
    b += bytes([len(dtype)]) + dtype.encode()
    if user:
        b += bytes([8, len(user)]) + user.encode()
    b += extra
    return base64.b64encode(b).decode()


def sc_http_extra(ep, device):
    out = []
    pw = ep.password
    fs0 = C.fs("0")
    for ver in ("12.1", "14.0", "14.1", "16.0", "16.1"):
        r = ep.request(None, None, ver=None, method="OPTIONS", query="", headers={"MS-ASProtocolVersion": ver}, raw=None)
        out.append(f"OPTIONS {ver}: {r.status_code} {hdrs(r)} " + " ".join(f"{k}={r.headers.get(k)}" for k in ("MS-ASProtocolVersions", "MS-ASProtocolCommands", "MS-Server-ActiveSync", "Public", "Allow", "MS-ASSeamlessUpgradeVersions") if k in r.headers))
    out.append("OPTIONS no version: " + str(ep.request(None, None, ver=None, method="OPTIONS", query="").status_code))
    # base64 query line (as iOS sends it): FolderSync (9), Sync (0), with and without the user parameter
    for label, q in [("foldersync", b64_query(9, device + "B", "iPhone", user=ep.user)), ("foldersync no user", b64_query(9, device + "B", "iPhone")),
                     ("bad command 99", b64_query(99, device + "B", "iPhone", user=ep.user)), ("version 99", b64_query(9, device + "B", "iPhone", ver=99, user=ep.user)),
                     ("empty device", b64_query(9, "", "iPhone", user=ep.user)), ("policy key", b64_query(9, device + "B", "iPhone", policy=1234, user=ep.user)),
                     ("truncated", b64_query(9, device + "B", "iPhone", user=ep.user)[:12]), ("garbage", "AAAAAAAAAAAAAAAA")]:
        r = ep.request(None, fs0, ver=None, query=q)
        out.append(f"base64 {label}: " + (show(r) if r.status_code != 200 else show(r)[:120]) + f" {hdrs(r) if r.status_code != 200 else ''}")
    r = ep.request(None, fs0, ver="14.1", query=b64_query(9, device + "B", "iPhone", user=ep.user))
    out.append(f"base64 with MS-ASProtocolVersion header: {r.status_code} {hdrs(r)}")
    r = ep.request(None, E("FolderHierarchy:FolderSync"), ver=None, query=b64_query(0, device + "B", "iPhone", user=ep.user))
    out.append(f"base64 sync, bad body: {show(r)}")
    # bodies around the request limit (maxRequestLength 10240 KB): 9 MB, 11 MB (and 13 MB)
    for mb in (9, 11, 13):
        big = encode(E("AirSync:Sync", E("Collections", E("Collection", E("SyncKey", "0"), E("CollectionId", "5"))), E("Wait", "1"))) + b"\x00" * (mb * 1024 * 1024)
        try:
            r = ep.request("Sync", None, raw=big, device=device + "X", timeout=120)
            out.append(f"{mb} MB body: {r.status_code} {hdrs(r)}")
        except Exception as e:  # noqa: BLE001
            out.append(f"{mb} MB body: {type(e).__name__}")
    # unsupported versions on every command family (version header)
    for ver in ("13.0", "11.0", "99.9", ""):
        r = ep.request("FolderSync", fs0, ver=ver or None, device=device + "V")
        out.append(f"version {ver!r}: {r.status_code} {hdrs(r)}")
    return lines(out)


scenario("mailh", "http extras: OPTIONS per version, base64 query, request size, versions")(sc_http_extra)


def sweep_folders(ep):
    """Deletes inbox sub-folders whose name starts with ZZEas (this tool's fixtures, also left by an aborted run)."""
    x = ews(ep, '<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindFolder>')
    for fid, name in re.findall(r'<t:FolderId Id="([^"]+)"[^>]*/><t:DisplayName>([^<]*)</t:DisplayName>', x):
        if name.startswith("ZZEas"):
            rm_folder(ep, fid)


def sweep_mail(ep):
    for tok in ("ZZEas",):
        C._lab_cleanup(ep, tok)


def main():
    eps = []
    orig = C.Endpoint.__init__

    def init(self, *a, **k):
        orig(self, *a, **k)
        eps.append(self)
    C.Endpoint.__init__ = init
    try:
        return C.main()
    finally:
        for ep in eps:
            try:
                sweep_folders(ep)
                if ep.label == "lab":
                    sweep_mail(ep)
            except Exception as e:  # noqa: BLE001
                print("cleanup failed:", e)


if __name__ == "__main__":
    sys.exit(main())
