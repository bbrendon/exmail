#!/usr/bin/env python3
"""What the lab Exchange makes of a reply and a forward: EWS (ReplyToItem, ReplyAllToItem, ForwardItem) and ActiveSync
(SmartReply, SmartForward) on the same originals; the MIME the recipient gets is written to files.

Lab: reatest2 answers messages put into its Inbox, everything goes to reatest1. Items are named "ZZrp..." and removed.
With --local the same runs against target/debug/exmail, to compare the two directories.
Usage: tests/e2e/.venv/bin/python tests/live/reply_forward_probe.py [out-dir] [only: ews-r-rich-html,...] [--local]
"""
import argparse
import base64
import os
import re
import subprocess
import sys
import time
from html import escape

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import eas_client as C  # noqa: E402
import ews_compare as E  # noqa: E402
from agent_header_probe import find  # noqa: E402
from eas_wbxml import E as X  # noqa: E402
from rule_forward_probe import HEAD, cases, mime_of  # noqa: E402

NEW = {"html": "<html><head><style>b{color:blue}</style></head><body><div>My <b>answer</b> &#233;</div></body></html>", "text": "My answer\r\nsecond line"}
CREDENTIALS = os.path.join(os.environ.get("EX_RAW_DIR", "/srv/exchange/analysis/raw"), "lab-credentials.txt")


def originals():
    for k, subj, body in cases():
        if k in ("rich", "bare", "alt", "nested", "plainatt", "sender"):
            yield k, subj, body


def change_key(b, item):
    r = b.post(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{item}"/></m:ItemIds></m:GetItem>')
    return re.search(r'ChangeKey="([^"]+)', r.text).group(1)


def ews(b, a, kind, item, new):
    tag = {"r": "ReplyToItem", "ra": "ReplyAllToItem", "f": "ForwardItem"}[kind]
    to = f"<t:ToRecipients><t:Mailbox><t:EmailAddress>{a.smtp}</t:EmailAddress></t:Mailbox></t:ToRecipients>" if kind == "f" else ""
    body = f'<t:NewBodyContent BodyType="{"HTML" if new == "html" else "Text"}">{escape(NEW[new])}</t:NewBodyContent>'
    r = b.post(f'<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:{tag}>{to}<t:ReferenceItemId Id="{item}" ChangeKey="{change_key(b, item)}"/>{body}</t:{tag}></m:Items></m:CreateItem>')
    return re.findall(r"(?:ResponseCode|MessageText)>([^<]*)", r.text) or r.text[:300]


def main():
    argv = [x for x in sys.argv if x != "--local"]
    local = len(argv) != len(sys.argv)
    out = argv[1] if len(argv) > 1 else "reply-forward-lab"
    only = set(argv[2].split(",")) if len(argv) > 2 else None
    os.makedirs(out, exist_ok=True)
    password_file, srv = CREDENTIALS, None
    if local:
        binp = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../target/debug/exmail")
        srv, tmp = E.start_local(binp)
        subprocess.run([binp, "-c", E.LOCAL_CFG, "user", "add", "bob2@example.com", "--name", "REA Test reatest2"], input="Secret-3\n", text=True, check=True, capture_output=True)
        url = f"https://127.0.0.1:{E.PORT}/EWS/Exchange.asmx"
        a, b = E.local_side(url), E.local_other_side(url)
        password_file = os.path.join(tmp, "passwords.txt")
        with open(password_file, "w") as f:
            f.write("bob2@example.com\tSecret-3\n")
    else:
        a, b = E.lab_side(), E.lab_other_side()
    E.sweep(a), E.sweep(b)
    t = str(int(time.time()))
    jobs = [(p, v, k, n) for k in ("rich", "bare", "alt", "nested", "plainatt", "sender") for p in ("ews", "eas") for v in (("r", "ra", "f") if p == "ews" else ("r", "f"))
            for n in ("html", "text") if (k in ("rich", "bare") or (n == "html" and v != "ra")) and not (v == "ra" and n == "text")]
    jobs = [j for j in jobs if not only or "-".join(j) in only]
    try:
        # One original per job: the answer is found by its subject.
        for p, v, k, n in jobs:
            w = f"{p}{v}{n}"
            subj, body = next((s, x) for kk, s, x in originals() if kk == k)
            f = lambda s: s.replace("{w}", w).replace("{t}", t).replace("ZZrf", "ZZrp")
            # From reatest1, to reatest2 and two more people.
            head = HEAD.replace("From: Someone <{to}>", f"From: Someone <{a.smtp}>").replace("{to}", b.smtp).replace("{s}", subj).replace("{k}", w + k)
            if k == "sender":
                head = head.replace("\nTo: ", "\nSender: Paula Assist <paula@remote.test>\nTo: ", 1)
            raw = (f(head) + f(body.replace("{to}", b.smtp))).replace("\n", "\r\n").encode()
            open(f"{out}/{p}-{v}-{k}-{n}.in.eml", "wb").write(raw)
            r = b.post('<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="inbox"/></m:SavedItemFolderId><m:Items><t:Message>'
                       f'<t:MimeContent CharacterSet="UTF-8">{base64.b64encode(raw).decode()}</t:MimeContent><t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x0E07" PropertyType="Integer"/>'
                       '<t:Value>1</t:Value></t:ExtendedProperty></t:Message></m:Items></m:CreateItem>')
            if "NoError" not in r.text:
                print("seed failed", w, k, r.text[-600:])
        mark = lambda k, w: f"ZZrp {w} " + {"rich": "Caf"}.get(k, k)
        c = eas_ids = None
        if any(j[0] == "eas" for j in jobs):
            args = argparse.Namespace(base=f"https://127.0.0.1:{E.PORT}" if local else "https://" + os.environ.get("LAB_HOST", "192.0.2.104"), user=b.smtp, password_file=password_file, host=None, ver="14.1", device="CMPRF141")
            c, folders = C.session(args)
            inbox, key, eas_ids = folders["Inbox"], "0", {}
            for _ in range(60):
                opt = () if key == "0" else (X("GetChanges"), X("WindowSize", "100"))
                r = c.cmd("Sync", X("AirSync:Sync", X("Collections", X("AirSync:Collection", X("SyncKey", key), X("CollectionId", inbox), *opt))))
                col = C.doc(r).find("Collections").find("Collection")
                fresh, key = key == "0", col.get("SyncKey")
                cmds = col.find("Commands")
                for ad in cmds.find_all("Add") if cmds is not None else []:
                    eas_ids[ad.find("ApplicationData").get("Subject") or ""] = ad.get("ServerId")
                if not fresh and col.find("MoreAvailable") is None:
                    break
        want = {}
        for p, v, k, n in jobs:
            w, name = f"{p}{v}{n}", f"{p}-{v}-{k}-{n}"
            text = mark(k, w)
            if p == "ews":
                hit = find(b, "inbox", text)
                print(name, ews(b, a, v, hit[0][0], n) if hit else "no original")
            else:
                sid = next((s for q, s in eas_ids.items() if text in q), None)
                ctype = "text/html" if n == "html" else "text/plain"
                mime = f"From: {b.smtp}\r\nTo: {a.smtp}\r\nSubject: {'RE' if v == 'r' else 'FW'}: {text} phone\r\nMIME-Version: 1.0\r\nContent-Type: {ctype}; charset=utf-8\r\n\r\n{NEW[n]}\r\n"
                r = c.mail("SmartReply" if v == "r" else "SmartForward", f"{t[-6:]}{len(want)}", mime.encode(), source=(inbox, sid))
                print(name, r.status_code, C.render(C.doc(r)) if r.content else "ok", "" if sid else "no original")
            want[name] = text
            time.sleep(0 if local else 13)  # the lab's submission rate
        got = set()
        for _ in range(30):
            for name, text in want.items():
                if name not in got and (hit := find(a, "inbox", text)):
                    open(f"{out}/{name}.out.eml", "wb").write(mime_of(a, hit[0][0]))
                    got.add(name)
            if len(got) == len(want):
                break
            time.sleep(3)
        print("arrived", len(got), "missing", sorted(set(want) - got))
    finally:
        E.sweep(a), E.sweep(b)
        for x in (a, b):
            for f in ("inbox", "sentitems", "drafts", "deleteditems"):
                for i, _ in find(x, f, "ZZrp"):
                    x.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
        print("left:", [s for x in (a, b) for f in ("inbox", "sentitems", "drafts", "deleteditems") for _, s in find(x, f, "ZZrp")])
        if srv:
            srv.terminate()


if __name__ == "__main__":
    main()
