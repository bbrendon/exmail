#!/usr/bin/env python3
"""What the lab Exchange makes of messages an inbox rule forwards: the MIME of the forward, forward as attachment and redirect.

Lab only (reatest1, reatest2). reatest2 submits messages to itself on port 587 (its MIME is relayed as it is); its rules
forward to reatest1. Everything is named "ZZrf..." and removed at the end.
Usage: tests/e2e/.venv/bin/python tests/live/rule_forward_probe.py [out-dir] [only: fw-rich,red-rich,...]
"""
import base64
import os
import re
import smtplib
import ssl
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E  # noqa: E402
from agent_header_probe import find, rule  # noqa: E402

HOST = os.environ.get("LAB_HOST", "192.0.2.104")
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
PDF = base64.b64encode(b"%PDF-1.4 test").decode()
HEAD = "From: Someone <{to}>\nTo: Alpha <{to}>, =?utf-8?Q?Ren=C3=A9_Ext?= <rene@remote.test>\nCc: Carol C <carol@remote.test>\nSubject: {s}\nDate: Tue, 15 Dec 2026 10:05:06 +0000\nMessage-ID: <zzrf-{k}-{t}@remote.test>\nMIME-Version: 1.0\n"
HTML = ('<html><head><style>p{color:red}</style></head><body bgcolor="#ffffee" lang="EN"><p><b>Bold</b> café</p><table border="1"><tr><td>Qty</td><td>5</td></tr></table>'
        '<a href="https://example.com/x">link</a><img src="cid:logo@x"><script>alert(1)</script></body></html>')


def cases():
    img = f"--r\nContent-Type: image/png; name=logo.png\nContent-ID: <logo@x>\nContent-Disposition: inline; filename=logo.png\nContent-Transfer-Encoding: base64\n\n{PNG}\n"
    pdf = f"--m\nContent-Type: application/pdf; name=a.pdf\nContent-Disposition: attachment; filename=a.pdf\nContent-Transfer-Encoding: base64\n\n{PDF}\n"
    h = f"Content-Type: text/html; charset=utf-8\nContent-Transfer-Encoding: 8bit\n\n{HTML}\n"
    yield "rich", "RE: =?utf-8?Q?ZZrf_{w}_Caf=C3=A9?=", f"Importance: high\nReferences: <p1@remote.test>\nIn-Reply-To: <p1@remote.test>\nX-Custom: keep\nKeywords: red\nContent-Type: multipart/mixed; boundary=m\n\n--m\nContent-Type: multipart/related; boundary=r\n\n--r\n{h}{img}--r--\n{pdf}--m--\n"
    yield "loop", "ZZrf {w} loop", "X-MS-Exchange-Inbox-Rules-Loop: first@remote.test\nContent-Type: text/plain\n\nx\n"
    yield "private", "ZZrf {w} private", "Sensitivity: private\nContent-Type: text/plain\n\nx\n"
    yield "bare", "ZZrf {w} bare", "Content-Type: text/plain; charset=iso-8859-1\nContent-Transfer-Encoding: quoted-printable\n\ncaf=E9 line one\nline two\n\n  indented\n"
    yield "plainatt", "Fwd: ZZrf {w} plainatt", f"Content-Type: multipart/mixed; boundary=m\n\n--m\nContent-Type: text/plain; charset=utf-8\n\nbody\n{pdf}--m--\n"
    yield "alt", "Re: RE: ZZrf {w} alt", "Content-Type: multipart/alternative; boundary=a\n\n--a\nContent-Type: text/plain; charset=utf-8\n\nplain version\n--a\nContent-Type: text/html; charset=utf-8\n\n<div>html <i>version</i></div>\n--a--\n"
    yield "sender", "ZZrf {w} sender", "Content-Type: text/html; charset=windows-1252\nContent-Transfer-Encoding: quoted-printable\n\n<html><body>caf=E9 =80</body></html>\n"
    yield "nested", "ZZrf {w} nested", "Content-Type: multipart/mixed; boundary=m\n\n--m\nContent-Type: text/html; charset=utf-8\n\n<p>see attached</p>\n--m\nContent-Type: message/rfc822\n\nFrom: in@remote.test\nSubject: inner\nMIME-Version: 1.0\nContent-Type: text/html\n\n<b>inner</b>\n--m--\n"
    yield "meeting", "ZZrf {w} meeting", ("Content-Type: multipart/alternative; boundary=a\n\n--a\nContent-Type: text/html; charset=utf-8\n\n<p>agenda <b>x</b></p>\n--a\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\n\n"
           "BEGIN:VCALENDAR\nPRODID:-//t//t\nVERSION:2.0\nMETHOD:REQUEST\nBEGIN:VEVENT\nUID:zzrf-{t}@remote.test\nDTSTAMP:20261215T100000Z\nDTSTART:20270105T150000Z\nDTEND:20270105T160000Z\nSUMMARY:ZZrf {w} meeting\nLOCATION:Room 1\nORGANIZER;CN=Someone:mailto:{to}\nATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{to}\nSEQUENCE:0\nEND:VEVENT\nEND:VCALENDAR\n--a--\n")


def mime_of(side, item):
    r = side.post(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:IncludeMimeContent>true</t:IncludeMimeContent></m:ItemShape><m:ItemIds><t:ItemId Id="{item}"/></m:ItemIds></m:GetItem>')
    m = re.search(r"<t:MimeContent[^>]*>([^<]*)<", r.text)
    return base64.b64decode(m.group(1)) if m else b""


def main():
    only = set(sys.argv[2].split(",")) if len(sys.argv) > 2 else None
    out = sys.argv[1] if len(sys.argv) > 1 else "rule-forward-lab"
    os.makedirs(out, exist_ok=True)
    a, b = E.lab_side(), E.lab_other_side()
    tls = ssl._create_unverified_context()  # the lab's self-signed certificate
    E.sweep(a), E.sweep(b)
    try:
        box = f"<t:Address><t:EmailAddress>{a.smtp}</t:EmailAddress></t:Address>"
        for w, tag in (("fw", "ForwardToRecipients"), ("att", "ForwardAsAttachmentToRecipients"), ("red", "RedirectToRecipients")):
            rule(b, f"ZZrf {w}", f"ZZrf {w} ", f"<t:{tag}>{box}</t:{tag}>")
        t, want = int(time.time()), {}
        for w in ("fw", "att", "red"):
            for k, subj, body in cases():
                if only and f"{w}-{k}" not in only:
                    continue
                if w != "fw" and k not in ("rich", "meeting"):
                    continue
                f = lambda s: s.replace("{w}", w).replace("{t}", str(t)).replace("{to}", b.smtp)
                raw = (f(HEAD.replace("{s}", subj).replace("{k}", w + k)) + f(body)).replace("\n", "\r\n").encode()
                with smtplib.SMTP(HOST, 587, timeout=60) as s:
                    s.ehlo("probe.test")
                    s.starttls(context=tls)
                    s.ehlo("probe.test")
                    s.login(b.s.auth.username, b.s.auth.password)
                    s.sendmail(b.smtp, [b.smtp], raw, ["BODY=8BITMIME"])
                open(f"{out}/{w}-{k}.in.eml", "wb").write(raw)
                time.sleep(15)  # the lab's default submission rate is 5 messages a minute
                want[(w, k)] = f"ZZrf {w} " + {"rich": "Caf"}.get(k, k)
        got = set()
        for _ in range(30):
            for key, text in want.items():
                if key not in got and (hit := find(a, "inbox", text)):
                    open(f"{out}/{key[0]}-{key[1]}.out.eml", "wb").write(mime_of(a, hit[0][0]))
                    got.add(key)
            if len(got) == len(want):
                break
            time.sleep(3)
        print("arrived", sorted(got), "missing", sorted(set(want) - got))
    finally:
        E.sweep(a), E.sweep(b)
        for x in (a, b):
            for f in ("inbox", "sentitems", "deleteditems", "calendar", "junkemail"):
                for i, _ in find(x, f, "ZZrf"):
                    x.post(f'<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
        print("left:", [s for x in (a, b) for f in ("inbox", "calendar", "deleteditems", "junkemail") for _, s in find(x, f, "ZZrf")], re.findall(r"DisplayName>(ZZ[^<]*)", b.post("<m:GetInboxRules/>").text))


if __name__ == "__main__":
    main()
