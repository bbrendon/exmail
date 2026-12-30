#!/usr/bin/env python3
"""End-to-end check of a real `exmail` binary with real client stacks (Python standard library only).

Starts exmail on high ports with a throwaway data dir, creates two mailboxes, then:
  SMTP submission (STARTTLS + AUTH) -> local delivery -> IMAP (implicit TLS) and POP3 (STLS) retrieval,
  Autodiscover POX + v2 JSON, EWS GetFolder, ActiveSync OPTIONS.

Usage: tests/e2e/.venv/bin/python tests/e2e/run.py [--haproxy [--haproxy-bin PATH]] [--long-poll] [path/to/exmail]
       (the venv has exchangelib for the EWS client check; create it with
        python3 -m venv tests/e2e/.venv && tests/e2e/.venv/bin/pip install exchangelib)   (default: target/debug/exmail; build it first)

  --haproxy         run the same checks through HAProxy: the haproxy.cfg block of docs/haproxy.md is extracted
                    with only its ports changed (clients use 20000+port, exmail listens on 10000+its documented port),
                    exmail gets the matching [listen]/[proxy] settings, HAProxy runs in the foreground on
                    127.0.0.1 and is stopped afterwards. Adds checks for the client address (PROXY protocol and
                    X-Forwarded-For), health checks, routing and the PROXY-port refusal. Implies --long-poll.
  --long-poll       also hold an ActiveSync Ping and an EWS GetStreamingEvents open for 60+ seconds
                    (longer than HAProxy's default 50 s timeouts) and require them to finish normally.

Exit status 0 when every check passes. Each check prints PASS/FAIL with a reason.
"""

import argparse
import base64
import imaplib
import json
import os
import poplib
import re
import shutil
import signal
import smtplib
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import urllib.error
import urllib.request
from http.client import HTTPSConnection
from email.message import EmailMessage

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
_ap = argparse.ArgumentParser(description="exmail end-to-end check")
_ap.add_argument("bin", nargs="?", default=os.path.join(ROOT, "target", "debug", "exmail"))
_ap.add_argument("--haproxy", action="store_true")
_ap.add_argument("--haproxy-bin", default=shutil.which("haproxy") or "/usr/sbin/haproxy", metavar="PATH")
_ap.add_argument("--long-poll", action="store_true")
ARGS = _ap.parse_args()
BIN = ARGS.bin
HOST = "127.0.0.1"
PORTS = dict(https=18443, smtp=18025, submission=18587, imaps=18993, imap=18143, pop3=18110, pop3s=18995)
# E2E_PORT_OFFSET moves every port (several runs side by side).
PORTS = {k: v + int(os.environ.get("E2E_PORT_OFFSET", "0")) for k, v in PORTS.items()}

# --haproxy: ports as documented in docs/haproxy.md -> (name in exmail's [listen], port that HAProxy listens on)
DOC_BACKENDS = {8080: "http", 2525: "smtp", 5587: "submission", 5465: "submissions", 5143: "imap", 5993: "imaps", 5110: "pop3", 5995: "pop3s"}
FRONT_OFFSET, BACK_OFFSET = 20000, 10000
if ARGS.haproxy:
    PORTS = dict(https=443, smtp=25, submission=587, submissions=465, imaps=993, imap=143, pop3=110, pop3s=995)
    PORTS = {k: v + FRONT_OFFSET for k, v in PORTS.items()}

# Self-signed test certificate: verification is off on purpose.
TLS = ssl.create_default_context()
TLS.check_hostname = False
TLS.verify_mode = ssl.CERT_NONE

results = []


def check(name):
    def wrap(fn):
        def run(*a):
            try:
                fn(*a)
                results.append((name, True, ""))
                print(f"PASS {name}")
            except Exception as e:  # noqa: BLE001 - report every failure and keep going
                results.append((name, False, repr(e)))
                print(f"FAIL {name}: {e!r}")
                traceback.print_exc(limit=2)
        return run
    return wrap


def wait_port(port, timeout=15):
    end = time.time() + timeout
    while time.time() < end:
        try:
            socket.create_connection((HOST, port), timeout=0.5).close()
            return
        except OSError:
            time.sleep(0.1)
    raise RuntimeError(f"port {port} never opened")


def http(method, path, body=None, headers=None, auth=("bob@example.com", "Secret-1"), timeout=10):
    h = dict(headers or {})
    if auth:
        h["Authorization"] = "Basic " + base64.b64encode(f"{auth[0]}:{auth[1]}".encode()).decode()
    req = urllib.request.Request(f"https://{HOST}:{PORTS['https']}{path}", data=body, method=method, headers=h)
    try:
        with urllib.request.urlopen(req, context=TLS, timeout=timeout) as r:
            return r.status, dict(r.headers), r.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read().decode("utf-8", "replace")


@check("smtp submission: STARTTLS + AUTH + send to local user")
def smtp_submit(subject):
    with smtplib.SMTP(HOST, PORTS["submission"], timeout=10) as s:
        code, banner = s.ehlo("client.example.net")
        assert code == 250, banner
        assert b"STARTTLS" in banner, banner
        s.starttls(context=TLS)
        s.ehlo("client.example.net")
        s.login("bob@example.com", "Secret-1")
        m = EmailMessage()
        m["From"] = "bob@example.com"
        m["To"] = "alice@example.com"
        m["Subject"] = subject
        m.set_content("Hello from the e2e test.\n")
        s.send_message(m)


@check("smtp submission: distribution group expansion and Send As on a shared mailbox")
def smtp_group_and_send_as(subject):
    with smtplib.SMTP(HOST, PORTS["submission"], timeout=10) as s:
        s.ehlo("client.example.net")
        s.starttls(context=TLS)
        s.ehlo("client.example.net")
        s.login("bob@example.com", "Secret-1")
        m = EmailMessage()
        m["From"] = "bob@example.com"
        m["To"] = "team@example.com"
        m["Subject"] = "grp " + subject.split()[-1]
        m.set_content("To the group.\n")
        s.send_message(m)
        m = EmailMessage()
        m["From"] = "help@example.com"
        m["To"] = "alice@example.com"
        m["Subject"] = "sendas " + subject.split()[-1]
        m.set_content("From the shared mailbox.\n")
        s.send_message(m)
    deadline = time.time() + 10
    with imaplib.IMAP4_SSL(HOST, PORTS["imaps"], ssl_context=TLS, timeout=10) as m:
        m.login("alice@example.com", "Secret-2")
        for subj, sender in (("grp " + subject.split()[-1], "bob@example.com"), ("sendas " + subject.split()[-1], "help@example.com")):
            while True:
                m.select("INBOX")
                typ, data = m.uid("SEARCH", None, "SUBJECT", f'"{subj}"')
                if data and data[0]:
                    break
                assert time.time() < deadline, f"{subj}: not delivered"
                time.sleep(0.3)
            typ, msg = m.uid("FETCH", data[0].split()[-1], "(BODY.PEEK[HEADER])")
            raw = b"".join(p[1] for p in msg if isinstance(p, tuple))
            assert f"From: {sender}".encode() in raw, raw[:300]


@check("smtp relay port: rejects unknown local recipient, refuses open relay")
def smtp_relay():
    with smtplib.SMTP(HOST, PORTS["smtp"], timeout=10) as s:
        s.ehlo("mx.example.net")
        s.mail("someone@elsewhere.net")
        code, _ = s.rcpt("nobody@example.com")
        assert code >= 500, code
        code, _ = s.rcpt("victim@elsewhere.net")
        assert code >= 500, f"open relay! {code}"


@check("smtp relay port: anti-spam agents answer with Exchange's texts, authenticated mail bypasses them")
def smtp_antispam():
    def attempt(sender, body):
        with smtplib.SMTP(HOST, PORTS["smtp"], timeout=10) as s:
            s.ehlo("mx.example.net")
            s.mail(sender)
            assert s.rcpt("bob@example.com")[0] == 250
            return s.data(f"From: {sender}\r\nTo: bob@example.com\r\nSubject: antispam\r\n\r\n{body}\r\n")
    code, text = attempt("spammer@elsewhere.net", "hello")
    assert code == 554 and b"5.7.105 SenderFilterAgent; Sender denied as sender's email address is on SenderFilterConfig list" in text, (code, text)
    code, text = attempt("friend@elsewhere.net", "buy zorkblatt now")
    assert code == 550 and b"5.7.1 Message rejected as spam by Content Filtering." in text, (code, text)
    code, text = attempt("friend@elsewhere.net", "plain text")
    assert code == 250, (code, text)
    with smtplib.SMTP(HOST, PORTS["submission"], timeout=10) as s:
        s.starttls(context=TLS)
        s.login("alice@example.com", "Secret-2")
        s.sendmail("alice@example.com", ["bob@example.com"],
                   "From: alice@example.com\r\nTo: bob@example.com\r\nSubject: antispam-auth\r\n\r\nzorkblatt\r\n")


@check("imap (993): login, find delivered message, fetch, flag")
def imap_read(subject):
    deadline = time.time() + 10
    with imaplib.IMAP4_SSL(HOST, PORTS["imaps"], ssl_context=TLS, timeout=10) as m:
        m.login("alice@example.com", "Secret-2")
        typ, folders = m.list()
        assert typ == "OK" and any(b"INBOX" in f for f in folders), folders
        while True:
            m.select("INBOX")
            typ, data = m.uid("SEARCH", None, "SUBJECT", f'"{subject}"')
            if data and data[0]:
                break
            if time.time() > deadline:
                raise AssertionError("message not delivered to INBOX")
            time.sleep(0.3)
        uid = data[0].split()[-1]
        typ, msg = m.uid("FETCH", uid, "(BODY.PEEK[] FLAGS)")
        raw = b"".join(p[1] for p in msg if isinstance(p, tuple))
        assert b"Hello from the e2e test." in raw and b"Received:" in raw, raw[:400]
        typ, _ = m.uid("STORE", uid, "+FLAGS", r"(\Seen \Flagged)")
        assert typ == "OK"
        typ, msg = m.uid("FETCH", uid, "(FLAGS)")
        assert b"\\Seen" in msg[0] and b"\\Flagged" in msg[0], msg


@check("imap (143): LOGINDISABLED before STARTTLS")
def imap_plain():
    m = imaplib.IMAP4(HOST, PORTS["imap"], timeout=10)
    try:
        assert "LOGINDISABLED" in m.capabilities, m.capabilities
        m.starttls(ssl_context=TLS)
        m.login("alice@example.com", "Secret-2")
    finally:
        m.logout()


@check("pop3 (110 + STLS): list and retrieve")
def pop_read(subject):
    p = poplib.POP3(HOST, PORTS["pop3"], timeout=10)
    try:
        assert p.getwelcome().startswith(b"+OK"), p.getwelcome()
        p.stls(context=TLS)
        p.user("alice@example.com")
        p.pass_("Secret-2")
        count, _ = p.stat()
        assert count >= 1, count
        found = any(subject.encode() in b"\n".join(p.top(i, 0)[1]) for i in range(1, count + 1))
        assert found, "subject not found via TOP"
    finally:
        p.quit()


@check("autodiscover: POX Outlook + MobileSync, v2 JSON")
def autodiscover():
    ol = (b'<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006">'
          b'<Request><EMailAddress>bob@example.com</EMailAddress><AcceptableResponseSchema>http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a</AcceptableResponseSchema></Request></Autodiscover>')
    st, _, body = http("POST", "/autodiscover/autodiscover.xml", ol, {"Content-Type": "text/xml"})
    assert st == 200 and "<EwsUrl>https://mail.example.com/EWS/Exchange.asmx</EwsUrl>" in body, (st, body[:500])
    st, _, _ = http("POST", "/autodiscover/autodiscover.xml", ol, {"Content-Type": "text/xml"}, auth=None)
    assert st == 401, st
    st, _, body = http("GET", "/autodiscover/autodiscover.json?Email=bob@example.com&Protocol=ActiveSync", auth=None)
    assert st == 200 and "Microsoft-Server-ActiveSync" in body, (st, body)


@check("ews: GetFolder inbox, ServerVersionInfo")
def ews():
    env = (b'<?xml version="1.0" encoding="utf-8"?>'
           b'<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" '
           b'xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" '
           b'xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages">'
           b'<soap:Header><t:RequestServerVersion Version="Exchange2016"/></soap:Header>'
           b'<soap:Body><m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape>'
           b'<m:FolderIds><t:DistinguishedFolderId Id="inbox"/></m:FolderIds></m:GetFolder></soap:Body></soap:Envelope>')
    st, _, body = http("POST", "/EWS/Exchange.asmx", env, {"Content-Type": "text/xml; charset=utf-8"})
    assert st == 200, (st, body[:500])
    assert "ServerVersionInfo" in body and 'MajorBuildNumber="2562"' in body, body[:500]
    assert "NoError" in body and "Inbox" in body, body[:800]


@check("ews: NTLM with curl (Type 1/2/3 over TLS), UPN and DOMAIN\\user, wrong password refused")
def ews_ntlm():
    env = (b'<?xml version="1.0" encoding="utf-8"?>'
           b'<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" '
           b'xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" '
           b'xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages">'
           b'<soap:Header><t:RequestServerVersion Version="Exchange2016"/></soap:Header>'
           b'<soap:Body><m:GetFolder><m:FolderShape><t:BaseShape>Default</t:BaseShape></m:FolderShape>'
           b'<m:FolderIds><t:DistinguishedFolderId Id="inbox"/></m:FolderIds></m:GetFolder></soap:Body></soap:Envelope>')
    url = f"https://{HOST}:{PORTS['https']}/EWS/Exchange.asmx"

    # A file, not stdin: curl re-sends the body on every leg of the handshake and must be able to rewind it.
    body_file = tempfile.NamedTemporaryFile(suffix=".xml", delete=False)
    body_file.write(env)
    body_file.close()

    def curl(mode, user, password):
        r = subprocess.run(["curl", "-sk", "-o", "-", "-w", "\n%{http_code}", mode, "-u", f"{user}:{password}", "-H", "Content-Type: text/xml; charset=utf-8",
                            "--data-binary", "@" + body_file.name, url], capture_output=True, timeout=30)
        out = r.stdout.decode("utf-8", "replace")
        return out.rsplit("\n", 1)[0], out.rsplit("\n", 1)[-1].strip()

    for mode in ("--ntlm",):  # --negotiate needs a GSS-API NTLM plugin the CI host does not have
        for user in ("bob@example.com", "EXAMPLE\\bob"):
            body, code = curl(mode, user, "Secret-1")
            assert code == "200" and "NoError" in body, (mode, user, code, body[:300])
        _, code = curl(mode, "bob@example.com", "wrong-password")
        assert code == "401", (mode, code)
    os.unlink(body_file.name)


@check("ews via exchangelib: version detection, inbox listing, send to local user")
def ews_exchangelib(subject):
    try:
        import exchangelib as xl
        from exchangelib.protocol import BaseProtocol, NoVerifyHTTPAdapter
    except ImportError:
        raise AssertionError("exchangelib not installed: run with tests/e2e/.venv/bin/python")
    BaseProtocol.HTTP_ADAPTER_CLS = NoVerifyHTTPAdapter  # self-signed test certificate
    creds = xl.Credentials("bob@example.com", "Secret-1")
    cfg = xl.Configuration(service_endpoint=f"https://{HOST}:{PORTS['https']}/EWS/Exchange.asmx",
                           credentials=creds, auth_type=xl.BASIC)
    acct = xl.Account("bob@example.com", config=cfg, autodiscover=False, access_type=xl.DELEGATE)
    assert acct.version.build.major_version == 15, acct.version
    _ = acct.inbox.total_count
    names = {f.name for f in acct.root.walk()}
    assert "Inbox" in names and "Sent Items" in names, names
    m = xl.Message(account=acct, folder=acct.sent, subject=subject + " (ews)", body="via exchangelib",
                   to_recipients=["alice@example.com"])
    m.send_and_save()
    assert any(i.subject == subject + " (ews)" for i in acct.sent.all().only("subject")), "no copy in Sent Items"


@check("ews via exchangelib: shared mailbox (FullAccess, access_type DELEGATE), room lists, no access for others")
def ews_shared_and_rooms(subject):
    import exchangelib as xl
    from exchangelib.errors import ErrorAccessDenied, ErrorNonExistentMailbox
    from exchangelib.protocol import BaseProtocol, NoVerifyHTTPAdapter
    BaseProtocol.HTTP_ADAPTER_CLS = NoVerifyHTTPAdapter
    endpoint = f"https://{HOST}:{PORTS['https']}/EWS/Exchange.asmx"
    cfg = xl.Configuration(service_endpoint=endpoint, credentials=xl.Credentials("bob@example.com", "Secret-1"), auth_type=xl.BASIC)
    # bob has FullAccess on help@: his credentials, the shared mailbox's folders.
    shared = xl.Account("help@example.com", config=cfg, autodiscover=False, access_type=xl.DELEGATE)
    assert "Inbox" in {f.name for f in shared.root.walk()}
    n = shared.inbox.total_count
    m = xl.Message(account=shared, folder=shared.drafts, subject=subject + " (shared)", body="in the shared mailbox")
    m.save()
    assert any(i.subject == subject + " (shared)" for i in shared.drafts.all().only("subject")), "item not saved into the shared mailbox"
    assert shared.inbox.total_count == n
    # The caller's own mailbox is untouched.
    own = xl.Account("bob@example.com", config=cfg, autodiscover=False, access_type=xl.DELEGATE)
    assert not any(i.subject == subject + " (shared)" for i in own.drafts.all().only("subject"))
    # alice has no right on help@.
    acfg = xl.Configuration(service_endpoint=endpoint, credentials=xl.Credentials("alice@example.com", "Secret-2"), auth_type=xl.BASIC)
    other = xl.Account("help@example.com", config=acfg, autodiscover=False, access_type=xl.DELEGATE)
    try:
        other.inbox.total_count
        raise AssertionError("alice reached help@example.com")
    except ErrorAccessDenied:
        pass
    # Room lists.
    from exchangelib.services import GetRoomLists, GetRooms
    lists = list(GetRoomLists(protocol=own.protocol).call())
    assert [r.email_address for r in lists] == ["rooms@example.com"], lists
    rooms = list(GetRooms(protocol=own.protocol).call(room_list=lists[0]))
    assert [r.email_address for r in rooms] == ["room1@example.com"], rooms


@check("ews via exchangelib: meeting with a user and a room (invitations, acceptance, room booking, cancellation)")
def ews_meeting(subject):
    import exchangelib as xl
    from datetime import timedelta
    from exchangelib.items import MeetingRequest, MeetingResponse, MeetingCancellation, SEND_TO_ALL_AND_SAVE_COPY
    from exchangelib.properties import Attendee, Mailbox
    from exchangelib.protocol import BaseProtocol, NoVerifyHTTPAdapter
    BaseProtocol.HTTP_ADAPTER_CLS = NoVerifyHTTPAdapter
    endpoint = f"https://{HOST}:{PORTS['https']}/EWS/Exchange.asmx"

    def acct(addr, pw):
        cfg = xl.Configuration(service_endpoint=endpoint, credentials=xl.Credentials(addr, pw), auth_type=xl.BASIC)
        return xl.Account(addr, config=cfg, autodiscover=False, access_type=xl.DELEGATE)

    bob, alice = acct("bob@example.com", "Secret-1"), acct("alice@example.com", "Secret-2")
    tz = xl.EWSTimeZone("UTC")
    start = xl.EWSDateTime.now(tz).replace(minute=0, second=0, microsecond=0) + timedelta(days=3)
    title = subject + " (meeting)"
    item = xl.CalendarItem(account=bob, folder=bob.calendar, subject=title, start=start, end=start + timedelta(hours=1),
                           required_attendees=[Attendee(mailbox=Mailbox(email_address="alice@example.com"), response_type="Unknown")],
                           resources=[Attendee(mailbox=Mailbox(email_address="room1@example.com"), response_type="Unknown")])
    item.save(send_meeting_invitations=SEND_TO_ALL_AND_SAVE_COPY)
    # The room answers by itself: an acceptance in bob's Inbox.
    answers = [m for m in bob.inbox.all().order_by("-datetime_received")[:20] if isinstance(m, MeetingResponse) and title in (m.subject or "")]
    assert answers and answers[0].subject == "Accepted: " + title, [m.subject for m in bob.inbox.all()[:10]]
    # The user has the request in the Inbox and a tentative item in the calendar.
    reqs = [m for m in alice.inbox.all()[:20] if isinstance(m, MeetingRequest) and m.subject == title]
    assert reqs, [type(m).__name__ for m in alice.inbox.all()[:10]]
    mine = list(alice.calendar.filter(subject=title))
    assert len(mine) == 1 and mine[0].legacy_free_busy_status == "Tentative", mine
    reqs[0].accept(body="see you there")
    # bob's meeting now tracks both answers.
    got = bob.calendar.get(subject=title)
    states = {a.mailbox.email_address: a.response_type for a in (got.required_attendees or []) + (got.resources or [])}
    assert states == {"alice@example.com": "Accept", "room1@example.com": "Accept"}, states
    # Cancelling reaches the user (the room drops its booking).
    got.delete(send_meeting_cancellations=SEND_TO_ALL_AND_SAVE_COPY)
    cancels = [m for m in alice.inbox.all()[:20] if isinstance(m, MeetingCancellation) and title in (m.subject or "")]
    assert cancels, [type(m).__name__ for m in alice.inbox.all()[:10]]


@check("activesync: OPTIONS advertises versions")
def eas_options():
    st, h, _ = http("OPTIONS", "/Microsoft-Server-ActiveSync")
    assert st == 200, st
    versions = {k.lower(): v for k, v in h.items()}.get("ms-asprotocolversions", "")
    assert "14.1" in versions and "16.1" in versions, h


@check("live-calibrated wire texts: banners, 411, unknown command, LIST order")
def live_calibration():
    with smtplib.SMTP(HOST, PORTS["smtp"], timeout=10) as s:
        code, banner = s.ehlo("mx.example.net")
        assert b"X-ANONYMOUSTLS" in banner, banner
        code, text = s.docmd("BOGUS")
        assert (code, text) == (500, b"5.3.3 Unrecognized command 'BOGUS'"), (code, text)
    with smtplib.SMTP(HOST, PORTS["submission"], timeout=10) as s:
        s.ehlo("client.example.net")
        code, text = s.docmd("MAIL FROM:<bob@example.com>")
        assert code == 530 and text.startswith(b"5.7.57 SMTP; Client was not authenticated"), (code, text)
    imap = socket.create_connection((HOST, PORTS["imap"]), timeout=10)
    assert imap.recv(200).startswith(b"* OK The Microsoft Exchange IMAP4 service is ready."), "imap banner"
    imap.close()
    pop = socket.create_connection((HOST, PORTS["pop3"]), timeout=10)
    assert pop.recv(200).startswith(b"+OK The Microsoft Exchange POP3 service is ready."), "pop banner"
    pop.close()
    # HTTP.sys answers a POST without Content-Length with 411 before any routing or authentication.
    raw = ssl.create_default_context()
    raw.check_hostname = False
    raw.verify_mode = ssl.CERT_NONE
    with raw.wrap_socket(socket.create_connection((HOST, PORTS["https"]), timeout=10)) as c:
        c.sendall(b"POST /Microsoft-Server-ActiveSync?Cmd=FolderSync HTTP/1.1\r\nHost: x\r\n\r\n")
        resp = b""
        while b"</HTML>" not in resp:
            chunk = c.recv(4096)
            if not chunk:
                break
            resp += chunk
    assert resp.startswith(b"HTTP/1.1 411 Length Required") and b"Microsoft-HTTPAPI/2.0" in resp, resp[:200]
    st, h, body = http("GET", "/autodiscover/autodiscover.json?Email=bob@example.com&Protocol=Nope", auth=None)
    assert st == 200 and body.endswith('/api"}'), (st, body)
    with imaplib.IMAP4_SSL(HOST, PORTS["imaps"], ssl_context=TLS, timeout=10) as m:
        m.login("bob@example.com", "Secret-1")
        typ, folders = m.list()
        names = [f.decode().rsplit(' "/" ', 1)[1].strip('"') for f in folders]
        assert names == sorted(names, key=str.lower) and "Archive" not in names, names


# ---------------------------------------------------------------------------------------- long polls

EAS_Q = "?Cmd={cmd}&User=bob@example.com&DeviceId=E2EDEVICE0001&DeviceType=E2E"
EAS_H = {"MS-ASProtocolVersion": "14.1", "Content-Type": "application/vnd.ms-sync.wbxml"}


@check("long poll: ActiveSync Ping held open > 60 s through the front end")
def long_ping():
    st, _, body = http("POST", "/Microsoft-Server-ActiveSync" + EAS_Q.format(cmd="FolderSync"),
                       bytes.fromhex("03016a00" "0007" "56" "52" "03" "30" "00" "01" "01"), EAS_H)
    assert st == 200, (st, body[:200])
    raw = body.encode("latin-1")
    m = re.search(rb"\x48\x03([^\x00]+)\x00\x01", raw)
    assert m, raw[:200]
    folder = m.group(1)
    ping = b"\x03\x01\x6a\x00" b"\x00\x0d" b"\x45" b"\x48\x03" b"60\x00\x01" b"\x49\x4a" b"\x4b\x03" + folder + b"\x00\x01" b"\x4c\x03Email\x00\x01" b"\x01\x01\x01"
    t0 = time.time()
    st, _, body = http("POST", "/Microsoft-Server-ActiveSync" + EAS_Q.format(cmd="Ping"), ping, EAS_H, timeout=120)
    took = time.time() - t0
    assert st == 200, (st, took)
    assert took >= 58, f"Ping returned after only {took:.1f} s"
    assert b"\x47\x03\x31\x00" in body.encode("latin-1"), body.encode("latin-1")  # Status 1: heartbeat expired, no changes
    print(f"     Ping answered after {took:.1f} s")


@check("long poll: EWS GetStreamingEvents streams for its full minute through the front end")
def long_stream():
    ns = ('xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" '
          'xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"')
    env = lambda body: (f'<?xml version="1.0" encoding="utf-8"?><soap:Envelope {ns}><soap:Header><t:RequestServerVersion Version="Exchange2016"/></soap:Header>'
                        f'<soap:Body>{body}</soap:Body></soap:Envelope>').encode()
    st, _, body = http("POST", "/EWS/Exchange.asmx", env(
        '<m:Subscribe><m:StreamingSubscriptionRequest><t:FolderIds><t:DistinguishedFolderId Id="inbox"/></t:FolderIds>'
        '<t:EventTypes><t:EventType>NewMailEvent</t:EventType></t:EventTypes></m:StreamingSubscriptionRequest></m:Subscribe>'),
        {"Content-Type": "text/xml; charset=utf-8"})
    sub = re.search(r"<(?:\w+:)?SubscriptionId>([^<]+)<", body)
    assert st == 200 and sub, (st, body[:400])
    req = urllib.request.Request(f"https://{HOST}:{PORTS['https']}/EWS/Exchange.asmx", method="POST", data=env(
        f'<m:GetStreamingEvents><m:SubscriptionIds><t:SubscriptionId>{sub.group(1)}</t:SubscriptionId></m:SubscriptionIds>'
        '<m:ConnectionTimeout>1</m:ConnectionTimeout></m:GetStreamingEvents>'),
        headers={"Content-Type": "text/xml; charset=utf-8", "Authorization": "Basic " + base64.b64encode(b"bob@example.com:Secret-1").decode()})
    t0 = time.time()
    got = b""
    with urllib.request.urlopen(req, context=TLS, timeout=120) as r:
        assert r.status == 200, r.status
        while True:
            chunk = r.read1(65536)
            if not chunk:
                break
            got += chunk
    took = time.time() - t0
    assert took >= 58, f"stream ended after only {took:.1f} s: {got[-300:]!r}"
    assert b"Closed" in got, got[-300:]
    print(f"     stream closed by the server after {took:.1f} s")


# ------------------------------------------------------------------------------- behind HAProxy only

def served_cert(port):
    """DER of the leaf certificate a TLS listener presents."""
    with socket.create_connection((HOST, port), timeout=10) as sock:
        with TLS.wrap_socket(sock, server_hostname="mail.example.com") as t:
            return t.getpeercert(binary_form=True)


@check("tls reload: SIGHUP swaps the certificate for new connections, keeps open ones, refuses a broken file")
def tls_reload(srv, cert, key, tmp, log_path):
    port = PORTS["imaps"]
    before = served_cert(port)
    m = imaplib.IMAP4_SSL(HOST, port, ssl_context=TLS, timeout=10)  # stays open across the reload
    m.login("bob@example.com", "Secret-1")
    new_c, new_k = os.path.join(tmp, "new.crt"), os.path.join(tmp, "new.key")
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "2",
                    "-subj", "/CN=mail.example.com", "-addext", "subjectAltName=DNS:mail.example.com,DNS:autodiscover.example.com",
                    "-keyout", new_k, "-out", new_c], check=True, capture_output=True)

    def wait_for(pred, what):
        end = time.time() + 10
        while time.time() < end:
            if pred():
                return
            time.sleep(0.1)
        raise AssertionError(what)

    # A broken renewal first (certificate of the new pair, key of the old): refused, the old certificate stays.
    shutil.copy(new_c, cert)
    srv.send_signal(signal.SIGHUP)
    wait_for(lambda: "NOT reloaded" in open(log_path).read(), "no error logged for the mismatched certificate and key")
    assert served_cert(port) == before, "a certificate that does not match its key was taken"
    shutil.copy(new_k, key)
    srv.send_signal(signal.SIGHUP)
    wait_for(lambda: served_cert(port) != before, "the new certificate was never served after SIGHUP")
    after = served_cert(port)
    assert after == ssl.PEM_cert_to_DER_cert(open(new_c).read()), "the served certificate is not the new file"
    if not ARGS.haproxy:
        assert served_cert_https() == after, "HTTPS did not follow"
    assert m.noop()[0] == "OK", "the open IMAP session died with the reload"
    m.logout()
    assert "TLS certificate reloaded" in open(log_path).read()


def served_cert_https():
    return served_cert(PORTS["https"])


def bound_conn(port, source):
    return HTTPSConnection(HOST, port, context=TLS, timeout=10, source_address=(source, 0))


@check("haproxy: SMTP over PROXY protocol v2 shows the real client in X-Originating-IP; IMAP/POP/HTTP log it")
def proxy_client_address(subject, log_path):
    # Connect from 127.0.0.2: exmail sees HAProxy (127.0.0.1) as the TCP peer.
    with smtplib.SMTP(HOST, PORTS["submission"], timeout=10, source_address=("127.0.0.2", 0)) as s:
        s.ehlo("client.example.net")
        s.starttls(context=TLS)
        s.ehlo("client.example.net")
        s.login("bob@example.com", "Secret-1")
        m = EmailMessage()
        m["From"] = "bob@example.com"
        m["To"] = "alice@example.com"
        m["Subject"] = subject + " proxied"
        m.set_content("proxied\n")
        s.send_message(m)
    deadline = time.time() + 10
    with imaplib.IMAP4_SSL(HOST, PORTS["imaps"], ssl_context=TLS, timeout=10) as m:
        m.login("alice@example.com", "Secret-2")
        while True:
            m.select("INBOX")
            typ, data = m.uid("SEARCH", None, "SUBJECT", f'"{subject} proxied"')
            if data and data[0]:
                break
            assert time.time() < deadline, "message not delivered"
            time.sleep(0.3)
        typ, msg = m.uid("FETCH", data[0].split()[-1], "(BODY.PEEK[HEADER])")
        head = b"".join(p[1] for p in msg if isinstance(p, tuple)).decode()
        assert "X-Originating-IP: [127.0.0.2]" in head, head
        # The submission's own hop is the lower Received line; mailbox delivery adds one above it.
        assert any("client.example.net (127.0.0.2)" in r.split("\r\n")[0] for r in head.replace("\r\n ", " ").split("Received:")[1:]), head
    # Failed logins: IMAP and POP over PROXY protocol, HTTP over X-Forwarded-For.
    sock = ssl.create_default_context()
    sock.check_hostname, sock.verify_mode = False, ssl.CERT_NONE
    raw = socket.create_connection((HOST, PORTS["imaps"]), timeout=10, source_address=("127.0.0.2", 0))
    with sock.wrap_socket(raw) as c:
        c.recv(200)
        c.sendall(b'a1 LOGIN "ghost-imap@example.com" "wrong"\r\n')
        assert b"NO" in c.recv(200)
    raw = socket.create_connection((HOST, PORTS["pop3s"]), timeout=10, source_address=("127.0.0.2", 0))
    with sock.wrap_socket(raw) as c:
        c.recv(200)
        c.sendall(b"USER ghost-pop@example.com\r\n")
        c.recv(200)
        c.sendall(b"PASS wrong\r\n")
        assert b"-ERR" in c.recv(200)
    c = bound_conn(PORTS["https"], "127.0.0.2")
    c.request("GET", "/EWS/Exchange.asmx", headers={"Authorization": "Basic " + base64.b64encode(b"ghost-http@example.com:wrong").decode()})
    assert c.getresponse().status == 401
    time.sleep(0.5)
    text = re.sub(r"\x1b\[[0-9;]*m", "", open(log_path).read())  # tracing colours
    for who, kind in [("ghost-imap", "peer=127.0.0.2:"), ("ghost-pop", "peer=127.0.0.2:"), ("ghost-http", "client=127.0.0.2")]:
        line = next((l for l in text.splitlines() if who in l and "authentication failed" in l), None)
        assert line and kind in line, (who, line)
    assert re.search(r"INFO exmail::access: request client=127\.0\.0\.2 https=true ", text), "access log line with the forwarded client address and scheme"


@check("haproxy: unauthenticated health checks through the proxy (200 + server name)")
def proxy_health():
    for path in ["/healthcheck", "/owa/healthcheck.htm", "/EWS/healthcheck.htm", "/Microsoft-Server-ActiveSync/healthcheck.htm",
                 "/mapi/healthcheck.htm", "/Autodiscover/healthcheck.htm", "/oab/healthcheck.htm"]:
        st, h, body = http("GET", path, auth=None)
        assert (st, body) == (200, "200 OK<br/>mail.example.com"), (path, st, body)


@check("haproxy: host/path routing picks the autodiscover, long-poll and default backends")
def proxy_routing(haproxy_log):
    http("GET", "/autodiscover/autodiscover.json?Email=bob@example.com&Protocol=ActiveSync", auth=None, headers={"Host": "autodiscover.example.com"})
    http("GET", "/EWS/Exchange.asmx", auth=None)
    http("GET", "/healthcheck", auth=None, headers={"Host": "mail.example.com"})
    time.sleep(0.5)
    text = open(haproxy_log).read()
    assert re.search(r"exmail_autodiscover/exmail .*autodiscover\.json", text), text[-1500:]
    assert re.search(r"exmail_long/exmail .*/EWS/Exchange\.asmx", text), text[-1500:]
    assert re.search(r"exmail_web/exmail .*/healthcheck", text), text[-1500:]


@check("haproxy: exmail's PROXY ports refuse connections without a header")
def proxy_ports_need_header(back):
    s = socket.create_connection((HOST, back["smtp"]), timeout=5)
    try:
        s.sendall(b"EHLO direct.example.net\r\n")
        reply = s.recv(100)
    except ConnectionResetError:
        reply = b""
    assert reply == b"", f"answered without a PROXY header: {reply!r}"
    s.close()


def start_haproxy(haproxy, tmp, back):
    """Extracts the haproxy.cfg block from docs/haproxy.md, moves its ports and starts HAProxy in the foreground."""
    doc = open(os.path.join(ROOT, "docs", "haproxy.md")).read()
    cfg = re.search(r"```haproxy\n(.*?)\n```", doc, re.S).group(1)
    pem, crt, key = (os.path.join(tmp, n) for n in ("mail.pem", "mail.crt", "mail.key"))
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=mail.example.com",
                    "-addext", "subjectAltName=DNS:mail.example.com,DNS:autodiscover.example.com", "-keyout", key, "-out", crt],
                   check=True, capture_output=True)
    with open(pem, "w") as f:
        f.write(open(crt).read() + open(key).read())
    lines = []
    for line in cfg.splitlines():
        if "bind [::]" in line:
            continue
        line = re.sub(r"bind :(\d+)", lambda m: f"bind 127.0.0.1:{int(m.group(1)) + FRONT_OFFSET}", line)
        line = re.sub(r"server exmail 127\.0\.0\.1:(\d+)", lambda m: f"server exmail 127.0.0.1:{int(m.group(1)) + BACK_OFFSET}", line)
        line = line.replace("/etc/haproxy/certs/mail.example.com.pem", pem)
        lines.append(line)
    path = os.path.join(tmp, "haproxy.cfg")
    open(path, "w").write("\n".join(lines) + "\n")
    subprocess.run([haproxy, "-c", "-f", path], check=True, capture_output=True)
    log = open(os.path.join(tmp, "haproxy.log"), "w")
    proc = subprocess.Popen([haproxy, "-f", path], stdout=log, stderr=subprocess.STDOUT)
    return proc, log, crt, key


def main():
    if not os.path.exists(BIN):
        sys.exit(f"{BIN} not found; run `cargo build` first")
    tmp = tempfile.mkdtemp(prefix="exmail-e2e-")
    cfg = os.path.join(tmp, "exmail.toml")
    extra = ""
    haproxy_proc = haproxy_log = None
    if ARGS.haproxy:
        back = {name: port + BACK_OFFSET for port, name in DOC_BACKENDS.items()}
        listen = "\n".join(f'{k} = "{HOST}:{v}"' for k, v in back.items())
        haproxy_proc, haproxy_log, crt, key = start_haproxy(ARGS.haproxy_bin, tmp, back)
        names = [n for n in back if n != "http"]
        extra = f'[tls]\ncert = "{crt}"\nkey = "{key}"\n[proxy]\ntrusted = ["127.0.0.1"]\nproxy_protocol = {json.dumps(names)}\n'
        front_ports = [PORTS[k] for k in PORTS]
    else:
        listen = "\n".join(f'{k} = "{HOST}:{v}"' for k, v in PORTS.items())
        front_ports = list(PORTS.values())
    # Exchange's anti-spam agents on port 25 (docs/antispam.md); Sender ID would need DNS.
    extra += ('[antispam]\nenabled = true\n[antispam.sender_id]\nenabled = false\n'
              '[antispam.sender_filter]\nblocked_senders = ["spammer@elsewhere.net"]\n'
              '[[antispam.content_filter.phrases]]\nphrase = "zorkblatt"\ninfluence = "BadWord"\n')
    with open(cfg, "w") as f:
        f.write(f'hostname = "mail.example.com"\ndomains = ["example.com"]\ndata_dir = "{tmp}/data"\n[listen]\n{listen}\n{extra}')
    for addr, name, pw in [("bob@example.com", "Bob", "Secret-1"), ("alice@example.com", "Alice", "Secret-2")]:
        subprocess.run([BIN, "-c", cfg, "user", "add", addr, "--name", name], input=pw + "\n",
                       text=True, check=True, capture_output=True)
    # The Exchange Management Shell commands of exmail (`exmail New-Mailbox -Shared ...`).
    for args in (["New-Mailbox", "-Shared", "-Name", "Help", "-Alias", "help", "-PrimarySmtpAddress", "help@example.com"],
                 ["Add-ADPermission", "-Identity", "help", "-User", "bob", "-ExtendedRights", "Send-As"],
                 ["New-DistributionGroup", "-Name", "team", "-PrimarySmtpAddress", "team@example.com"],
                 ["Add-DistributionGroupMember", "-Identity", "team", "-Member", "alice@example.com"],
                 ["Add-MailboxPermission", "-Identity", "help", "-User", "bob", "-AccessRights", "FullAccess"],
                 ["New-Mailbox", "-Room", "-Name", "Board Room", "-Alias", "room1", "-PrimarySmtpAddress", "room1@example.com", "-ResourceCapacity", "8"],
                 # A new room only auto-updates, as in Exchange; turn on the Resource Booking Attendant.
                 ["Set-CalendarProcessing", "-Identity", "room1", "-AutomateProcessing", "AutoAccept"],
                 ["New-DistributionGroup", "-Name", "rooms", "-RoomList", "-DisplayName", "HQ Rooms", "-PrimarySmtpAddress", "rooms@example.com"],
                 ["Add-DistributionGroupMember", "-Identity", "rooms", "-Member", "room1"]):
        subprocess.run([BIN, "-c", cfg] + args, text=True, check=True, capture_output=True)
    log_path = os.path.join(tmp, "exmail.log")
    log = open(log_path, "w")
    env = dict(os.environ, RUST_LOG="info,exmail=debug")
    srv = subprocess.Popen([BIN, "-c", cfg], stdout=log, stderr=subprocess.STDOUT, env=env)
    try:
        for p in front_ports:
            wait_port(p)
        subject = f"e2e {int(time.time())}"
        smtp_submit(subject)
        smtp_group_and_send_as(subject)
        smtp_relay()
        smtp_antispam()
        imap_read(subject)
        imap_plain()
        pop_read(subject)
        autodiscover()
        ews()
        ews_ntlm()
        ews_exchangelib(subject)
        ews_shared_and_rooms(subject)
        ews_meeting(subject)
        eas_options()
        live_calibration()
        if ARGS.haproxy:
            tls_files = (crt, key)
        else:
            tls_files = (os.path.join(tmp, "data", "selfsigned.crt"), os.path.join(tmp, "data", "selfsigned.key"))
        tls_reload(srv, tls_files[0], tls_files[1], tmp, log_path)
        if ARGS.haproxy:
            proxy_client_address(subject, log_path)
            proxy_health()
            proxy_routing(os.path.join(tmp, "haproxy.log"))
            proxy_ports_need_header(back)
        if ARGS.haproxy or ARGS.long_poll:
            threads = [threading.Thread(target=long_ping), threading.Thread(target=long_stream)]
            for t in threads:
                t.start()
            for t in threads:
                t.join()
    finally:
        srv.terminate()
        srv.wait(timeout=10)
        log.close()
        if haproxy_proc:
            haproxy_proc.terminate()
            try:
                haproxy_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                haproxy_proc.kill()
            haproxy_log.close()
    failed = [r for r in results if not r[1]]
    print(f"\n{len(results) - len(failed)}/{len(results)} passed; server log: {tmp}/exmail.log")
    if not failed:
        shutil.rmtree(tmp, ignore_errors=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
