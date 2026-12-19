#!/usr/bin/env python3
"""End-to-end check of Active Directory password checking with a real `exmail` process.

A tiny LDAP server (Python standard library, LDAPS with a throwaway certificate) stands in for the domain
controller. exmail is started with an [ldap] section pointing at it (CA file, certificate verified), a
mailbox is switched between `ldap` and `local` with the `user auth` CLI, and logins are made over IMAP,
POP3 and SMTP submission and HTTP Basic. Finally the "domain controller" is stopped and every protocol must
answer with its retryable error instead of "wrong password".

Usage: tests/e2e/.venv/bin/python tests/e2e/ad_login.py [path/to/exmail]      (needs the `openssl` command)
The live lab Active Directory is tested by hand, see docs/active-directory.md.
"""

import base64
import imaplib
import os
import poplib
import shutil
import smtplib
import socket
import socketserver
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BIN = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target", "debug", "exmail")
HOST = "127.0.0.1"
P = dict(imaps=19993, imap=19143, pop3s=19995, submissions=19465, http=19080, ldaps=19636)
AD_PW = "Ad-passw0rd!"
LOCAL_PW = "local-Passw0rd"

TLS = ssl.create_default_context()
TLS.check_hostname = False
TLS.verify_mode = ssl.CERT_NONE


# ------------------------------------------------------------------------------ minimal LDAP server

def tlv(tag, content):
    n = len(content)
    head = bytes([n]) if n < 128 else (b"\x81" + bytes([n]) if n < 256 else b"\x82" + n.to_bytes(2, "big"))
    return bytes([tag]) + head + content


def split(buf):
    tag, b1 = buf[0], buf[1]
    if b1 < 128:
        n, off = b1, 2
    else:
        k = b1 & 0x7F
        n, off = int.from_bytes(buf[2:2 + k], "big"), 2 + k
    return tag, buf[off:off + n], buf[off + n:]


def read_message(f):
    head = f.read(2)
    if len(head) < 2:
        return None
    if head[1] < 128:
        n = head[1]
    else:
        n = int.from_bytes(f.read(head[1] & 0x7F), "big")
    return f.read(n)


def result(op, mid, rc, diag=""):
    return tlv(0x30, tlv(0x02, mid) + tlv(op, tlv(0x0A, bytes([rc])) + tlv(0x04, b"") + tlv(0x04, diag.encode())))


class FakeAD:
    """Binds as `<user>@contoso.com` with the right password succeed; empty passwords 'succeed' like AD's
    anonymous bind (the guard in exmail must keep them away from here)."""

    def __init__(self, certfile, keyfile):
        self.users = {"bob@contoso.com": AD_PW}
        self.binds = []
        outer = self

        class H(socketserver.StreamRequestHandler):
            def handle(self):
                while True:
                    try:
                        body = read_message(self.rfile)
                    except (ssl.SSLError, OSError):
                        return
                    if not body:
                        return
                    _, mid, rest = split(body)
                    op, content, _ = split(rest)
                    if op == 0x60:
                        _, _, r = split(content)
                        _, name, r = split(r)
                        _, pw, _ = split(r)
                        name, pw = name.decode(), pw.decode()
                        outer.binds.append(name)
                        if not pw:
                            out = result(0x61, mid, 0)
                        elif outer.users.get(name.lower()) == pw:
                            out = result(0x61, mid, 0)
                        else:
                            out = result(0x61, mid, 49, "80090308: LdapErr: DSID-0C090569, comment: AcceptSecurityContext error, data 52e, v4563")
                        self.wfile.write(out)
                    elif op == 0x42:
                        return
                    else:
                        self.wfile.write(result(0x78, mid, 2, "unsupported"))

        class S(socketserver.ThreadingTCPServer):
            allow_reuse_address = True
            daemon_threads = True

            def get_request(self):
                sock, addr = super().get_request()
                try:
                    return ctx.wrap_socket(sock, server_side=True), addr
                except (ssl.SSLError, OSError):
                    sock.close()
                    raise OSError("tls handshake failed")

        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(certfile, keyfile)
        self.server = S((HOST, P["ldaps"]), H)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


# ------------------------------------------------------------------------------ helpers

failures = []


def check(name, fn):
    try:
        fn()
        print(f"PASS {name}")
    except Exception as e:  # noqa: BLE001 - report everything, keep going
        failures.append(name)
        print(f"FAIL {name}: {e!r}")


def wait_port(port, timeout=15):
    end = time.time() + timeout
    while time.time() < end:
        try:
            socket.create_connection((HOST, port), timeout=0.5).close()
            return
        except OSError:
            time.sleep(0.1)
    raise RuntimeError(f"port {port} did not open")


def imap_login(user, pw):
    with imaplib.IMAP4_SSL(HOST, P["imaps"], ssl_context=TLS, timeout=10) as m:
        return m.login(user, pw)


def imap_err(user, pw):
    try:
        imap_login(user, pw)
    except imaplib.IMAP4.error as e:
        return str(e)
    raise AssertionError("login unexpectedly succeeded")


def pop_login(user, pw):
    m = poplib.POP3_SSL(HOST, P["pop3s"], context=TLS, timeout=10)
    try:
        m.user(user)
        return m.pass_(pw)
    finally:
        try:
            m.quit()
        except Exception:  # noqa: BLE001
            pass


def pop_err(user, pw):
    try:
        pop_login(user, pw)
    except poplib.error_proto as e:
        return str(e)
    raise AssertionError("pop login unexpectedly succeeded")


def smtp_code(user, pw):
    with smtplib.SMTP_SSL(HOST, P["submissions"], context=TLS, timeout=10) as s:
        s.ehlo()
        try:
            s.login(user, pw)
            return 235
        except smtplib.SMTPAuthenticationError as e:
            return e.smtp_code


def http_status(user, pw):
    req = urllib.request.Request(f"http://{HOST}:{P['http']}/EWS/Exchange.asmx")
    req.add_header("Authorization", "Basic " + base64.b64encode(f"{user}:{pw}".encode()).decode())
    try:
        return urllib.request.urlopen(req, timeout=10).status
    except urllib.error.HTTPError as e:
        return e.code


def main():
    tmp = tempfile.mkdtemp(prefix="exmail-ad-")
    srv = None
    ad = None
    try:
        cert, key = os.path.join(tmp, "dc.pem"), os.path.join(tmp, "dc.key")
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", key, "-out", cert, "-days", "2",
             "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost", "-addext", "basicConstraints=critical,CA:FALSE"],
            check=True, capture_output=True)
        data = os.path.join(tmp, "data")
        os.mkdir(data)
        conf = os.path.join(tmp, "exmail.toml")
        with open(conf, "w") as f:
            f.write(f'''hostname = "mail.contoso.com"
domains = ["contoso.com"]
data_dir = "{data}"
[listen]
https = "127.0.0.1:19443"
http = "127.0.0.1:{P['http']}"
imap = "127.0.0.1:{P['imap']}"
imaps = "127.0.0.1:{P['imaps']}"
pop3s = "127.0.0.1:{P['pop3s']}"
submissions = "127.0.0.1:{P['submissions']}"
[ldap]
urls = ["ldaps://localhost:{P['ldaps']}"]
ca_file = "{cert}"
login_template = "{{address}}"
connect_timeout_secs = 2
timeout_secs = 3
cache_ttl_secs = 0
''')

        def cli(*args, stdin=None):
            return subprocess.run([BIN, "-c", conf, *args], input=stdin, capture_output=True, text=True, timeout=60)

        ad = FakeAD(cert, key)
        r = cli("user", "add", "bob@contoso.com", "--name", "Bob", "--no-password")
        assert r.returncode == 0, r.stderr
        r = cli("user", "auth", "bob@contoso.com", "ldap")
        assert r.returncode == 0 and "Active Directory" in r.stdout, r.stdout + r.stderr
        r = cli("user", "auth", "bob@contoso.com", "local")
        assert r.returncode != 0 and "no local password" in r.stderr, "switching to local without a password must be refused"
        assert "ldap" in cli("user", "list").stdout

        srv = subprocess.Popen([BIN, "-c", conf], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        for p in ("imaps", "pop3s", "submissions", "http"):
            wait_port(P[p])

        check("test-login accepts the AD password", lambda: _t(cli("user", "test-login", "bob@contoso.com", stdin=AD_PW + "\n"), True, "ldap"))
        check("test-login refuses a wrong password", lambda: _t(cli("user", "test-login", "bob@contoso.com", stdin="nope\n"), False, "invalid credentials"))

        check("IMAP login with the AD password", lambda: imap_login("bob@contoso.com", AD_PW))
        check("POP3 login, DOMAIN\\user form", lambda: pop_login("CONTOSO\\bob", AD_PW))
        check("IMAP wrong password refused", lambda: _has(imap_err("bob@contoso.com", "wrong"), "failed", not_="UNAVAILABLE"))
        before = len(ad.binds)

        def empty():
            imap_err("bob@contoso.com", "")
            pop_err("bob@contoso.com", "")
            assert len(ad.binds) == before, "an empty password must never be sent to the directory"
        check("empty password never reaches AD", empty)
        check("POP3 login with the AD password", lambda: pop_login("bob@contoso.com", AD_PW))
        check("SMTP AUTH with the AD password", lambda: _eq(smtp_code("bob@contoso.com", AD_PW), 235))
        check("HTTP Basic with the AD password is accepted", lambda: _ne(http_status("bob@contoso.com", AD_PW), 401))
        check("HTTP Basic wrong password gives 401", lambda: _eq(http_status("bob@contoso.com", "wrong"), 401))

        # Switch to local and back: no restart needed.
        r = cli("user", "passwd", "bob@contoso.com", stdin=LOCAL_PW + "\n")
        assert r.returncode == 0, r.stderr
        assert cli("user", "auth", "bob@contoso.com", "local").returncode == 0
        check("local mode: local password works", lambda: imap_login("bob@contoso.com", LOCAL_PW))
        check("local mode: AD password no longer works", lambda: imap_err("bob@contoso.com", AD_PW))
        assert "local" in cli("user", "list").stdout
        assert cli("user", "auth", "bob@contoso.com", "ldap", "--login", "bob@contoso.com").returncode == 0
        check("ldap mode again: AD password works", lambda: imap_login("bob@contoso.com", AD_PW))
        check("ldap mode again: local password refused", lambda: imap_err("bob@contoso.com", LOCAL_PW))
        assert "login=bob@contoso.com" in cli("user", "list").stdout

        # Domain controller gone: retryable errors everywhere, not "wrong password".
        ad.stop()
        check("IMAP: NO [UNAVAILABLE]", lambda: _has(imap_err("bob@contoso.com", AD_PW), "UNAVAILABLE"))
        check("POP3: -ERR [SYS/TEMP]", lambda: _has(pop_err("bob@contoso.com", AD_PW), "[SYS/TEMP]"))
        check("SMTP: 454", lambda: _eq(smtp_code("bob@contoso.com", AD_PW), 454))
        check("HTTP: 503", lambda: _eq(http_status("bob@contoso.com", AD_PW), 503))
        check("test-login reports UNAVAILABLE", lambda: _t(cli("user", "test-login", "bob@contoso.com", stdin=AD_PW + "\n"), False, "UNAVAILABLE"))
        # A local mailbox is unaffected by the outage.
        assert cli("user", "auth", "bob@contoso.com", "local").returncode == 0
        check("local mailbox works while AD is down", lambda: imap_login("bob@contoso.com", LOCAL_PW))
    finally:
        if srv:
            srv.terminate()
            srv.wait(10)
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"{'FAILED: ' + ', '.join(failures) if failures else 'all AD login checks passed'}")
    return 1 if failures else 0


def _t(r, ok, text):
    out = r.stdout + r.stderr
    assert (r.returncode == 0) == ok and text in out, out


def _has(s, text, not_=None):
    assert text in s and (not_ is None or not_ not in s), s


def _eq(a, b):
    assert a == b, f"{a!r} != {b!r}"


def _ne(a, b):
    assert a != b, f"{a!r} == {b!r}"


if __name__ == "__main__":
    sys.exit(main())
