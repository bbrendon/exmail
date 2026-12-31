#!/usr/bin/env python3
"""The notification events of what changes a mailbox, on the lab and on a local exmail.

Usage: tests/e2e/.venv/bin/python tests/live/ews_move_events.py target/debug/exmail
Test account reatest1, with reatest2 as the other mailbox. Everything it makes is named "ZZ..." and deleted again.
All cases run under the same pull subscriptions and one wait, then a streaming connection. ModifiedEvents of folders
(counts) are left out.
"""
import base64, os, re, subprocess, sys, threading, time, uuid
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E

TYPES = "NewMailEvent CreatedEvent DeletedEvent ModifiedEvent MovedEvent CopiedEvent".split()
NO_MOVED = [x for x in TYPES if x != "MovedEvent"]


def fid(i):
    return f'<t:FolderId Id="{i}"/>'


def dist(d):
    return f'<t:DistinguishedFolderId Id="{d}"/>'


def cleanup(s):
    """Removes every "ZZ" item and folder of the runs."""
    P = lambda b: s.post(b).text
    for d in ["inbox", "sentitems", "drafts", "deleteditems", "calendar", "recoverableitemsdeletions"]:
        t = P('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>'
              f'<t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape><m:ParentFolderIds>{dist(d)}</m:ParentFolderIds></m:FindItem>')
        for i, subject in re.findall(r'<t:ItemId Id="([^"]+)"[^>]*/><t:Subject>([^<]*)', t):
            if "ZZM" in subject:
                P(f'<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
    for root in ["msgfolderroot", "deleteditems"]:
        t = P('<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape>'
              f'<m:ParentFolderIds>{dist(root)}</m:ParentFolderIds></m:FindFolder>')
        for i, name in re.findall(r'<t:FolderId Id="([^"]+)"[^>]*/>.*?<t:DisplayName>([^<]*)', t, re.S):
            if name.startswith("ZZM"):
                P(f'<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds>{fid(i)}</m:FolderIds></m:DeleteFolder>')


def stream(s, sub, lines):
    """Reads one streaming connection until the server closes it; a line per message and per event."""
    s = E.Side(s.name, s.url, s.s.auth, s.smtp)  # its own connection
    body = E.envelope(f'<m:GetStreamingEvents><m:SubscriptionIds><t:SubscriptionId>{sub}</t:SubscriptionId></m:SubscriptionIds>'
                      '<m:ConnectionTimeout>1</m:ConnectionTimeout></m:GetStreamingEvents>', "", "Exchange2013_SP1")
    r = s.s.post(s.url, data=body.encode(), headers={"Content-Type": "text/xml; charset=utf-8"}, stream=True, timeout=120)
    buf = ""
    try:
        for chunk in r.iter_content(chunk_size=None):
            buf += chunk.decode("utf-8", "replace")
            while m := re.search(r"</(\w+:)?Envelope>", buf):
                doc, buf = buf[:m.end()], buf[m.end():]
                parts = re.findall(r"<m:(ResponseCode|ConnectionStatus)>([^<]*)", doc)
                lines.append(" ".join(v for _, v in parts)
                             + "".join(f" <{t}>" for t in re.findall(r"<m:(ErrorSubscriptionIds)>", doc)))
                for tag in ["PreviousWatermark", "MoreEvents", "Watermark"]:
                    if tag in doc:
                        lines.append("has " + tag)
                for kind, body in re.findall(r"<t:(\w+Event)>(.*?)</t:\1>", doc, re.S):
                    if kind == "ModifiedEvent" and "<t:FolderId" in body:
                        continue
                    # Named at the end, when every id is known.
                    lines.append((kind, re.findall(r'<t:(\w+Id) Id="([^"]*)"', body)))
    finally:
        r.close()


def run(s, other, out):
    names = {}  # id -> readable name

    def P(b):
        return s.post(b).text

    def folder(name, parent, display=None, post=P, extra=""):
        t = post(f'<m:CreateFolder><m:ParentFolderId>{parent}</m:ParentFolderId><m:Folders><t:Folder>'
                 f'<t:DisplayName>{display or "ZZM " + name}</t:DisplayName>{extra}</t:Folder></m:Folders></m:CreateFolder>')
        i = re.search(r'<t:FolderId Id="([^"]+)"', t)[1]
        names[i] = name
        return i

    def first(t):
        m = re.search(r'<t:ItemId Id="([^"]+)"', t)
        return m[1] if m else None

    def msg(f, n):
        i = first(P(f'<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId>{fid(f)}</m:SavedItemFolderId>'
                    f'<m:Items><t:Message><t:Subject>ZZMove {n}</t:Subject></t:Message></m:Items></m:CreateItem>'))
        names[i] = n
        return i

    def op(kind, i, to, n):
        j = first(P(f'<m:{kind}Item><m:ToFolderId>{fid(to)}</m:ToFolderId><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:{kind}Item>'))
        if j:
            names[j] = n
        return j

    def fop(kind, i, to, n):
        t = P(f'<m:{kind}Folder><m:ToFolderId>{fid(to)}</m:ToFolderId><m:FolderIds>{fid(i)}</m:FolderIds></m:{kind}Folder>')
        j = re.search(r'<t:FolderId Id="([^"]+)"', t)
        if j and j[1] != i:
            names[j[1]] = n

    def dele(i, k):
        P(f'<m:DeleteItem DeleteType="{k}"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')

    def dfol(i, k):
        P(f'<m:DeleteFolder DeleteType="{k}"><m:FolderIds>{fid(i)}</m:FolderIds></m:DeleteFolder>')

    def mark(i):
        P('<m:UpdateItem MessageDisposition="SaveOnly" ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange>'
          f'<t:ItemId Id="{i}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:Message>'
          '<t:Subject>ZZMove changed</t:Subject></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')

    def rename(f, name):
        P(f'<m:UpdateFolder><m:FolderChanges><t:FolderChange>{fid(f)}<t:Updates><t:SetFolderField><t:FieldURI FieldURI="folder:DisplayName"/>'
          f'<t:Folder><t:DisplayName>{name}</t:DisplayName></t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges></m:UpdateFolder>')

    def empty(f, kind):
        P(f'<m:EmptyFolder DeleteType="{kind}" DeleteSubFolders="true"><m:FolderIds>{fid(f)}</m:FolderIds></m:EmptyFolder>')

    def upload(i, to, n):
        t = P(f'<m:ExportItems><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:ExportItems>')
        data = re.search(r"<\w:Data>([^<]*)", t)[1]
        t = P(f'<m:UploadItems><m:Items><t:Item CreateAction="CreateNew"><t:ParentFolderId Id="{to}"/><t:Data>{data}</t:Data></t:Item></m:Items></m:UploadItems>')
        j = re.search(r'<m:ItemId Id="([^"]+)"', t) or re.search(r'<t:ItemId Id="([^"]+)"', t)
        if j:
            names[j[1]] = n

    def send(post, to, n):
        post('<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message>'
             f'<t:Subject>ZZMove {n}</t:Subject><t:ToRecipients><t:Mailbox><t:EmailAddress>{to}</t:EmailAddress></t:Mailbox></t:ToRecipients>'
             '</t:Message></m:Items></m:CreateItem>')

    def meet(n):
        other.post('<m:CreateItem SendMeetingInvitations="SendToAllAndSaveCopy"><m:Items><t:CalendarItem>'
                   f'<t:Subject>ZZMove {n}</t:Subject><t:Start>2029-03-05T10:00:00Z</t:Start><t:End>2029-03-05T11:00:00Z</t:End>'
                   f'<t:RequiredAttendees><t:Attendee><t:Mailbox><t:EmailAddress>{s.smtp}</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees>'
                   '</t:CalendarItem></m:Items></m:CreateItem>')

    def learn(folders):
        """Names what was not named by a response: items by their subjects."""
        for f in folders:
            t = P('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>'
                  f'<t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape><m:ParentFolderIds>{f}</m:ParentFolderIds></m:FindItem>')
            for i, subject in re.findall(r'<t:ItemId Id="([^"]+)"[^>]*/><t:Subject>([^<]*)', t):
                m = re.search(r"ZZMove (.*)", subject)
                if m:
                    names.setdefault(i, m[1] + "'")
            t = P('<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape>'
                  f'<m:ParentFolderIds>{f}</m:ParentFolderIds></m:FindFolder>')
            for i, name in re.findall(r'<t:FolderId Id="([^"]+)"[^>]*/>.*?<t:DisplayName>([^<]*)', t, re.S):
                names.setdefault(i, name.removeprefix("ZZM ") + "'")

    def sub(folders, types=TYPES):
        where = f'<t:FolderIds>{"".join(f if f.startswith("<") else fid(f) for f in folders)}</t:FolderIds>' if folders else ""
        every = "" if folders else ' SubscribeToAllFolders="true"'
        kinds = "".join(f"<t:EventType>{x}</t:EventType>" for x in types)
        t = P(f'<m:Subscribe><m:PullSubscriptionRequest{every}>{where}<t:EventTypes>{kinds}</t:EventTypes>'
              '<t:Timeout>5</t:Timeout></m:PullSubscriptionRequest></m:Subscribe>')
        return re.search(r"<\w:SubscriptionId>([^<]*)</\w:SubscriptionId><\w:Watermark>([^<]*)", t).groups()

    def events(x):
        i, w = x
        res = []
        for _ in range(20):
            t = P(f'<m:GetEvents><m:SubscriptionId>{i}</m:SubscriptionId><m:Watermark>{w}</m:Watermark></m:GetEvents>')
            for k, body in re.findall(r"<t:(\w+Event)>(.*?)</t:\1>", t, re.S):
                w = re.search(r"<t:Watermark>([^<]*)", body)[1]
                if k == "StatusEvent" or (k == "ModifiedEvent" and "<t:FolderId" in body):
                    continue
                q = re.findall(r'<t:(\w+Id) Id="([^"]*)"(?: ChangeKey="([^"]*)")?', body)
                res.append(k + " " + " ".join(
                    f"{g}={names.get(v, '?')}/{int.from_bytes(base64.b64decode(c)[:4], 'little') if c else None}" for g, v, c in q))
            if "MoreEvents>true" not in t:
                break
        P(f'<m:Unsubscribe><m:SubscriptionId>{i}</m:SubscriptionId></m:Unsubscribe>')
        return res

    top = folder("top", dist("inbox"), "ZZMove" + uuid.uuid4().hex[:6])
    try:
        for d in ["inbox", "deleteditems", "calendar", "sentitems", "drafts"]:
            t = P(f'<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds>{dist(d)}</m:FolderIds></m:GetFolder>')
            names[re.search(r'<t:FolderId Id="([^"]+)"', t)[1]] = d
        # A folder of the other mailbox the account may write to.
        theirs = folder("theirs", dist("inbox"), "ZZMove theirs " + uuid.uuid4().hex[:4], lambda b: other.post(b).text,
                        f'<t:PermissionSet><t:Permissions><t:Permission><t:UserId><t:PrimarySmtpAddress>{s.smtp}</t:PrimarySmtpAddress></t:UserId>'
                        '<t:PermissionLevel>Editor</t:PermissionLevel></t:Permission></t:Permissions></t:PermissionSet>')

        # Every case has its own folders A and B; in A a message "m", or a folder "G" with a message, or a tree. All
        # run under the same subscriptions, and the names tell their events apart.
        def move_back(a, b, m, n):
            op("Move", op("Move", m, b, n + "m@B"), a, n + "m@A2")

        cases = {
            "move A>B": lambda a, b, m, n: op("Move", m, b, n + "m@B"),
            "move A>B>A": move_back,
            "create, move": lambda a, b, m, n: op("Move", msg(a, n + "new"), b, n + "new@B"),
            "create, hard delete": lambda a, b, m, n: dele(msg(a, n + "new"), "HardDelete"),
            "move, change": lambda a, b, m, n: mark(op("Move", m, b, n + "m@B")),
            "change, move": lambda a, b, m, n: (mark(m), op("Move", m, b, n + "m@B")),
            "move, hard delete": lambda a, b, m, n: dele(op("Move", m, b, n + "m@B"), "HardDelete"),
            "copy A>B": lambda a, b, m, n: op("Copy", m, b, n + "copy@B"),
            "copy A>A": lambda a, b, m, n: op("Copy", m, a, n + "copy@A"),
            "hard delete": lambda a, b, m, n: dele(m, "HardDelete"),
            "soft delete": lambda a, b, m, n: dele(m, "SoftDelete"),
            "to deleted items": lambda a, b, m, n: dele(m, "MoveToDeletedItems"),
            "save only": lambda a, b, m, n: msg(a, n + "new"),
            "upload": lambda a, b, m, n: upload(m, b, n + "up@B"),
            "copy to other mailbox": lambda a, b, m, n: op("Copy", m, theirs, n + "copy@theirs"),
            "move to other mailbox": lambda a, b, m, n: op("Move", m, theirs, n + "m@theirs"),
            "delivery": lambda a, b, m, n: send(P, s.smtp, n + "mail"),
            "meeting request": lambda a, b, m, n: meet(n + "meet"),
            "folder: move A>B": lambda a, b, g, n: fop("Move", g, b, n + "G@B"),
            "folder: copy A>B": lambda a, b, g, n: fop("Copy", g, b, n + "G copy"),
            "folder: rename": lambda a, b, g, n: rename(g, "ZZM " + n + "G2"),
            "folder: hard delete": lambda a, b, g, n: dfol(g, "HardDelete"),
            "folder: soft delete": lambda a, b, g, n: dfol(g, "SoftDelete"),
            "folder: to deleted items": lambda a, b, g, n: dfol(g, "MoveToDeletedItems"),
            "empty: hard": lambda a, b, t, n: empty(a, "HardDelete"),
            "empty: soft": lambda a, b, t, n: empty(a, "SoftDelete"),
            "empty: to deleted items": lambda a, b, t, n: empty(a, "MoveToDeletedItems"),
        }
        made, subfolders = {}, []
        for i, c in enumerate(cases):
            n = f"{i}."
            a, b = folder(n + "A", fid(top)), folder(n + "B", fid(top))
            if c.startswith("folder") or c.startswith("empty"):
                m = folder(n + "G", fid(a))
                msg(m, n + "in G")
                subfolders.append(m)
                if c.startswith("empty"):
                    h = folder(n + "H", fid(m))
                    msg(h, n + "in H")
                    msg(a, n + "m")
            else:
                m = msg(a, n + "m")
            made[c] = (a, b, m, n)
        streamed = folder("s.A", fid(top))
        time.sleep(5.6)  # the lab reads its event table every 5 seconds
        As, Bs = [v[0] for v in made.values()], [v[1] for v in made.values()]
        subs = {"A": sub(As), "B": sub(Bs), "G": sub(subfolders), "top": sub([top]), "all": sub([]),
                "inbox": sub([dist("inbox")]), "calendar": sub([dist("calendar")]),
                "A no moved": sub(As, NO_MOVED), "B no moved": sub(Bs, NO_MOVED)}
        kinds = "".join(f"<t:EventType>{x}</t:EventType>" for x in TYPES)
        t = P(f'<m:Subscribe><m:StreamingSubscriptionRequest><t:FolderIds>{fid(streamed)}</t:FolderIds>'
              f'<t:EventTypes>{kinds}</t:EventTypes></m:StreamingSubscriptionRequest></m:Subscribe>')
        streaming = re.search(r"<\w:SubscriptionId>([^<]*)", t)[1]
        msg(streamed, "s.before")
        for c, act in cases.items():
            act(*made[c])
        time.sleep(14)  # delivery and the calendar assistant
        learn([fid(top), dist("deleteditems"), dist("inbox"), dist("calendar")])
        for k, v in subs.items():
            got = events(v)
            for c in cases:
                n = made[c][3]
                out[f"{c} | {k}"] = [e.replace("=" + n, "=") for e in got if re.search("=" + re.escape(n), e)]
            out[f"rest | {k}"] = [e for e in got if not re.search(r"=\d+\.|=s\.", e)]
        # Streaming: what happened before the connection, what happens during it, and a second connection.
        one, two = [], []
        first_ = threading.Thread(target=stream, args=(s, streaming, one))
        first_.start()
        time.sleep(8)
        msg(streamed, "s.during")
        time.sleep(8)
        learn([fid(streamed)])
        second = threading.Thread(target=stream, args=(s, streaming, two))
        second.start()
        time.sleep(6)
        P(f'<m:Unsubscribe><m:SubscriptionId>{streaming}</m:SubscriptionId></m:Unsubscribe>')
        first_.join(60)
        second.join(60)
        for k, got in [("first", one), ("second", two)]:
            out[f"streaming | {k} connection"] = [x if isinstance(x, str) else x[0] + " " + " ".join(f"{g}={names.get(v, '?')}" for g, v in x[1]) for x in got]
    finally:
        cleanup(s)
        cleanup(other)


if __name__ == "__main__":
    from concurrent.futures import ThreadPoolExecutor
    srv, tmp = E.start_local(sys.argv[1])
    subprocess.run([E.LOCAL_BIN, "-c", E.LOCAL_CFG, "user", "add", "bob2@example.com", "--name", "REA Test reatest2"],
                   input="Secret-3\n", text=True, check=True, capture_output=True)
    lab, local = {}, {}
    try:
        with ThreadPoolExecutor(2) as p:
            url = f"https://127.0.0.1:{E.PORT}/EWS/Exchange.asmx"
            sides = [(E.lab_side(), E.lab_other_side(), lab), (E.local_side(url), E.local_other_side(url), local)]
            for f in [p.submit(run, *x) for x in sides]:
                try:
                    f.result()
                except Exception as e:
                    print("ERR", repr(e)[:300])
    finally:
        srv.terminate()
        srv.wait()
    for k in list(lab) + [k for k in local if k not in lab]:
        same = lab.get(k) == local.get(k)
        print("same" if same else "DIFF", k)
        for line in lab.get(k) or []:
            print("    lab  ", line)
        if not same:
            for line in local.get(k) or []:
                print("    local", line)
    print(sum(lab.get(k) == local.get(k) for k in lab), "of", len(lab), "the same")
