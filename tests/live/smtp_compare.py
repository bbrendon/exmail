#!/usr/bin/env python3
"""Replays the same SMTP sessions against two servers (normally the lab Exchange and exmail) and diffs the
normalised transcripts.  Companion of imap_pop_compare.py.  No mail is ever queued: every scenario stops before
the end of DATA/BDAT, so nothing is delivered on either server.  Test accounts only; never prints a password.

Usage (repository root):
  python3 tests/live/smtp_compare.py \
      --a lab=192.0.2.104:25:587 --a-domain contoso.com --a-user reatest1@contoso.com --a-cred-file analysis/raw/lab-credentials.txt \
      --b exmail=127.0.0.1:18025:18587 --b-domain example.com --b-user bob@example.com --b-pass-env EXMAIL_PASS \
      [--only NAME ...] [--list] [--show] [--out DIR]

Scenarios that authenticate with a wrong password are opt-in (name them with --only): the lab locks out quickly.
"""
import argparse
import base64
import difflib
import os
import re
import socket
import ssl
import sys
import time

TLS = ssl.create_default_context()
TLS.check_hostname = False
TLS.verify_mode = ssl.CERT_NONE


class Endpoint:
    def __init__(self, spec, domain, user, cred_file, pass_env):
        label, _, rest = spec.partition("=")
        parts = rest.split(":")
        self.label = label
        self.host = parts[0]
        self.port25 = int(parts[1]) if len(parts) > 1 else 25
        self.port587 = int(parts[2]) if len(parts) > 2 else 587
        self.domain = domain
        self.user = user
        self.password = None
        if pass_env:
            self.password = os.environ.get(pass_env)
        elif cred_file:
            with open(cred_file, encoding="utf-8") as f:
                for line in f:
                    u, _, p = line.rstrip("\r\n").partition("\t")
                    if u.lower() == user.lower():
                        self.password = p
        if self.password is None:
            sys.exit(f"{label}: no password for {user}")


class Smtp:
    def __init__(self, ep, port, timeout=15):
        self.ep = ep
        self.sock = socket.create_connection((ep.host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        self.buf = b""
        self.log = []
        self.closed = False

    def reply(self):
        """One complete (possibly multi line) reply."""
        out = []
        while True:
            while b"\n" not in self.buf:
                try:
                    chunk = self.sock.recv(65536)
                except socket.timeout:
                    out.append("<timeout>")
                    self.log.extend("S: " + l for l in out)
                    return out
                except (ssl.SSLError, ConnectionError):
                    chunk = b""
                if not chunk:
                    self.closed = True
                    out.append("<closed>")
                    self.log.extend("S: " + l for l in out)
                    return out
                self.buf += chunk
            l, _, self.buf = self.buf.partition(b"\n")
            l = l.rstrip(b"\r").decode("latin-1")
            out.append(l)
            if len(l) < 4 or l[3] != "-":
                self.log.extend("S: " + l for l in out)
                return out

    def send(self, data, shown=None):
        if isinstance(data, str):
            data = data.encode("latin-1")
        self.log.append("C: " + (shown if shown is not None else data.decode("latin-1").rstrip("\r\n")[:120]))
        try:
            self.sock.sendall(data)
        except OSError:
            self.closed = True

    def cmd(self, text, shown=None):
        self.send(text + "\r\n", shown)
        return self.reply()

    def starttls(self):
        self.sock = TLS.wrap_socket(self.sock, server_hostname=self.ep.host)
        self.buf = b""
        self.log.append("== TLS")

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


RULES = [
    (re.compile(r"ready at \w{3}, \d+ \w{3} \d{4} [\d:]+ [+-]\d{4}"), "ready at <date>"),
    (re.compile(r"\[\d+\.\d+\.\d+\.\d+\]|\[[0-9a-f:]+\]"), "[<ip>]"),
    (re.compile(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b", re.I), "<guid>"),
]


def normalise(lines, ep):
    host = re.compile(re.escape(ep.host_name), re.I) if getattr(ep, "host_name", None) else None
    out = []
    for l in lines:
        for rx, rep in RULES:
            l = rx.sub(rep, l)
        if host:
            l = host.sub("<host>", l)
        l = re.sub(r"@" + re.escape(ep.domain), "@<dom>", l, flags=re.I)
        l = re.sub(re.escape(ep.user.split("@")[0]), "<user>", l, flags=re.I)
        out.append(l)
    return out


SCENARIOS = {}


def scenario(name, wrong=0):
    def wrap(fn):
        SCENARIOS[name] = (fn, wrong)
        return fn
    return wrap


def sess(ep, port=None, ehlo=True, tls=False):
    s = Smtp(ep, port or ep.port25)
    g = s.reply()
    if g and g[0].startswith("220 "):
        ep.host_name = g[0].split()[1]
    if ehlo:
        s.cmd("EHLO client.example.net")
    if tls:
        s.cmd("STARTTLS")
        s.starttls()
        s.cmd("EHLO client.example.net")
    return s


def each(ep, cmds, prefix=(), port=None, tls=False, ehlo=True):
    """One connection per command (Exchange closes a connection at its sixth protocol error).
    The prefix commands (after EHLO) are not logged; `{d}` is the accepted domain of the server."""
    log = []
    for c in cmds:
        s = None
        for attempt in range(3):
            try:
                s = sess(ep, port, ehlo=ehlo, tls=tls)
                for p in prefix:
                    s.cmd(p.format(d=ep.domain, u=ep.user))
                s.log.clear()
                s.cmd(c.format(d=ep.domain, u=ep.user), shown=c)
                break
            except OSError as e:
                log.append(f"!! {c!r}: {e}")
                time.sleep(2)
        if s:
            s.close()
            log.extend(s.log)
        time.sleep(0.2)
    return log


def bye(s):
    if not s.closed:
        s.cmd("QUIT")
    s.close()
    return s.log


@scenario("banner-ehlo")
def sc_banner(ep):
    s = Smtp(ep, ep.port25)
    s.reply()
    s.cmd("EHLO client.example.net")
    s.cmd("EHLO")
    s.cmd("EHLO a b")
    s.cmd("EHLO bad_host!")
    s.cmd("HELO client.example.net")
    s.cmd("HELO")
    s.cmd("EHLO [127.0.0.1]")
    return bye(s)


@scenario("ehlo-587")
def sc_ehlo587(ep):
    s = Smtp(ep, ep.port587)
    s.reply()
    s.cmd("EHLO client.example.net")
    s.cmd("AUTH LOGIN")
    s.cmd("MAIL FROM:<%s>" % ep.user)
    s.cmd("STARTTLS")
    s.starttls()
    s.cmd("EHLO client.example.net")
    s.cmd("STARTTLS")
    s.cmd("RCPT TO:<x@%s>" % ep.domain)
    s.cmd("AUTH BOGUS")
    s.cmd("AUTH")
    return bye(s)


@scenario("ehlo-25-tls")
def sc_ehlo25tls(ep):
    s = sess(ep, tls=True)
    s.cmd("STARTTLS")
    s.cmd("AUTH LOGIN")
    s.cmd("MAIL FROM:<a@example.net>")
    return bye(s)


@scenario("no-hello")
def sc_nohello(ep):
    return each(ep, ["MAIL FROM:<a@example.net>", "RCPT TO:<a@{d}>", "DATA", "BDAT 5 LAST", "RSET", "NOOP", "VRFY x", "HELP",
                     "AUTH LOGIN", "STARTTLS", "QUIT", "BOGUS"], ehlo=False)


@scenario("error-limit")
def sc_errlimit(ep):
    """Sixth protocol error closes the connection (421 4.7.0 Too many protocol errors)."""
    s = sess(ep)
    for c in ["BOGUS", "MAIL", "RCPT TO:<x@{d}>", "DATA", "NOOP", "BOGUS", "RSET", "BOGUS", "BOGUS", "MAIL FROM:<a@example.net>", "NOOP"]:
        if s.closed:
            break
        s.cmd(c.format(d=ep.domain))
    return bye(s)


@scenario("ehlo-args")
def sc_ehloargs(ep):
    return each(ep, ["EHLO", "EHLO a b", "EHLO bad_host!", "EHLO a_b", "EHLO -a", "EHLO a..b", "EHLO a.", "EHLO localhost",
                     "EHLO [::1]", "EHLO [1.2.3.4]", "EHLO [bogus]", "EHLO IPv6:::1", "EHLO \u00e9.example.net", "EHLO " + "a" * 300,
                     "EHLO " + ".".join(["a" * 60] * 5), "EHLO 1.2.3.4", "HELO", "HELO a b", "HELO bad_host!", "HELO [1.2.3.4]",
                     "ehlo lower.example.net", "EHLO  spaced.example.net", "EHLO x\t"])


@scenario("mail-syntax")
def sc_mail(ep):
    cmds = ["MAIL", "MAIL FROM", "MAIL FROM:", "MAIL FROM:<>", "MAIL FROM: <a@example.net>", "MAIL FROM:a@example.net",
            "MAIL FROM:<a@example.net", "MAIL FROM:<a b@example.net>", "MAIL FROM:<@a.example.net:b@example.net>",
            "MAIL FROM:<a@example.net> SIZE=100", "MAIL FROM:<a@example.net> SIZE=", "MAIL FROM:<a@example.net> SIZE=abc",
            "MAIL FROM:<a@example.net> SIZE=99999999999", "MAIL FROM:<a@example.net> SIZE=37748737",
            "MAIL FROM:<a@example.net> SIZE=37748736", "MAIL FROM:<a@example.net> BODY=8BITMIME",
            "MAIL FROM:<a@example.net> BODY=BINARYMIME", "MAIL FROM:<a@example.net> BODY=7BIT", "MAIL FROM:<a@example.net> BODY=BOGUS",
            "MAIL FROM:<a@example.net> BOGUS=1", "MAIL FROM:<a@example.net> RET=HDRS ENVID=abc",
            "MAIL FROM:<a@example.net> RET=BOGUS", "MAIL FROM:<a@example.net> SMTPUTF8", "MAIL FROM:<a@example.net> AUTH=<>",
            "MAIL FROM:<a@example.net> AUTH=a@b.c", "MAIL FROM:<a@example.net> SIZE=1 SIZE=2", "MAIL FROM:<\u00e9@example.net>",
            "mail from:<lower@example.net>", "MAIL FROM:<a@example.net>  ", "MAIL  FROM:<a@example.net>",
            "MAIL FROM:<postmaster>", "MAIL FROM:<a@>", "MAIL FROM:<@example.net>", "MAIL FROM:<a@[1.2.3.4]>",
            "MAIL FROM:<a@example.net> X-ATTR=1", "MAIL FROM:<a@example.net>SIZE=1", "MAIL FROM:<a@example.net> RET=FULL",
            "MAIL FROM:<a@example.net> XPROXYFROM=1", "MAIL FROM:<" + "a" * 600 + "@example.net>",
            "MAIL FROM:<\"quoted local\"@example.net>", "MAIL FROM:<a@example.net> ENVID=" + "x" * 200,
            "MAIL TO:<a@example.net>", "MAIL FROM:<a@example.net> <b>"]
    return each(ep, cmds)


@scenario("mail-twice")
def sc_mailtwice(ep):
    return each(ep, ["MAIL FROM:<b@example.net>", "RCPT TO:<x@{d}>", "DATA", "BDAT 5 LAST", "EHLO again.example.net"],
                prefix=["MAIL FROM:<a@example.net>"])


@scenario("rcpt-syntax")
def sc_rcpt(ep):
    cmds = ["RCPT", "RCPT TO", "RCPT TO:", "RCPT TO:<>", "RCPT TO:a@{d}", "RCPT TO:<a@{d}", "RCPT TO:<a b@{d}>",
            "RCPT TO:<postmaster>", "RCPT TO:<postmaster@{d}>", "RCPT TO:<someone@example.org>",
            "RCPT TO:<someone@{d}> NOTIFY=SUCCESS,FAILURE", "RCPT TO:<someone@{d}> NOTIFY=NEVER", "RCPT TO:<someone@{d}> NOTIFY=NEVER,FAILURE",
            "RCPT TO:<someone@{d}> NOTIFY=BOGUS", "RCPT TO:<someone@{d}> NOTIFY=", "RCPT TO:<someone@{d}> ORCPT=rfc822;x@y.z",
            "RCPT TO:<someone@{d}> ORCPT=bogus", "RCPT TO:<someone@{d}> BOGUS=1", "RCPT TO:<someone@{d}> NOTIFY=FAILURE NOTIFY=DELAY",
            "RCPT TO:<@a.example.net:someone@{d}>", "RCPT TO:<someone@[127.0.0.1]>", "RCPT TO:<@{d}>", "RCPT TO:<\u00e9@{d}>",
            "RCPT TO:<someone@{d}> SIZE=1", "rcpt to:<x@{d}>", "RCPT TO:<" + "a" * 70 + "@{d}>", "RCPT TO:<x@" + "b" * 260 + ".example.org>",
            "RCPT TO:<someone@{d}>junk", "RCPT TO:<abuse@{d}>", "RCPT FROM:<x@{d}>", "RCPT TO:<x@{d}> <y>"]
    return each(ep, cmds, prefix=["MAIL FROM:<a@example.net>"])


@scenario("rcpt-no-mail")
def sc_rcptnomail(ep):
    return each(ep, ["RCPT TO:<x@{d}>", "RCPT", "RCPT TO:", "DATA", "BDAT 5 LAST", "BDAT", "RSET", "NOOP"])


@scenario("misc-commands")
def sc_misc(ep):
    cmds = ["NOOP", "NOOP x", "HELP", "HELP MAIL", "HELP BOGUS", "VRFY", "VRFY someone", "VRFY <someone@{d}>", "EXPN list", "EXPN",
            "TURN", "ETRN example.org", "SEND FROM:<a@example.net>", "SOML FROM:<a@example.net>", "SAML FROM:<a@example.net>",
            "BOGUS", "BOGUS arg", "", " ", "QUITX", "QUIT now", "X-EXPS", "XEXCH50 1", "XRDST", "XSHADOW", "XPROXY3", "RSET", "RSET now",
            "AUTH LOGIN", "AUTH PLAIN", "AUTH NTLM", "AUTH", "STARTTLS now", "BDAT", "BDAT x", "BDAT -1", "DATA x", "DATA", "bogus",
            "\x16\x03\x01", "HELO"]
    return each(ep, cmds)


@scenario("limits")
def sc_limits(ep):
    s = sess(ep)
    s.cmd("NOOP " + "x" * 400)
    s.cmd("NOOP " + "x" * 1000)
    s.cmd("MAIL FROM:<" + "a" * 600 + "@example.net>")
    s.cmd("NOOP " + "x" * 4000)
    if not s.closed:
        s.cmd("NOOP")
    # unknown commands repeated: Exchange tarpits and closes after a number of errors
    s2 = sess(ep)
    for _ in range(25):
        if s2.closed:
            break
        s2.cmd("BOGUS")
    s.close()
    return s.log + ["--- second connection"] + bye(s2)


@scenario("data-bdat")
def sc_data(ep):
    """Never completes a message: DATA is ended by dropping the connection, BDAT is invalid before RCPT."""
    s = sess(ep)
    s.cmd("MAIL FROM:<a@example.net>")
    s.cmd("RCPT TO:<someone@example.org>")
    s.cmd("DATA")
    s.cmd("BDAT 10")
    s.cmd("BDAT 10 LAST x")
    s.cmd("RSET")
    s.cmd("BDAT 0 LAST")
    s.cmd("BDAT 5")
    s.close()
    return s.log


@scenario("pipelining")
def sc_pipe(ep):
    s = sess(ep)
    s.send("MAIL FROM:<a@example.net>\r\nRCPT TO:<x@example.org>\r\nRSET\r\nNOOP\r\n", "<pipelined MAIL RCPT RSET NOOP>")
    for _ in range(4):
        s.reply()
    s.send("DATA\r\nNOOP\r\n", "<pipelined DATA NOOP>")
    s.reply()
    s.reply()
    return bye(s)


@scenario("auth-587")
def sc_auth587(ep):
    s = sess(ep, ep.port587, tls=True)
    s.cmd("AUTH")
    s.cmd("AUTH BOGUS")
    s.cmd("AUTH LOGIN")
    s.cmd("*", shown="* (cancel)")
    s.cmd("AUTH LOGIN !!notbase64")
    s.cmd("*")
    s.cmd("AUTH PLAIN")
    s.cmd("*")
    s.cmd("AUTH GSSAPI")
    s.cmd("*")
    s.cmd("RCPT TO:<x@%s>" % ep.domain)
    s.cmd("MAIL FROM:<%s>" % ep.user)
    return bye(s)


@scenario("auth-ok-587")
def sc_authok(ep):
    s = sess(ep, ep.port587, tls=True)
    s.send("AUTH LOGIN\r\n")
    s.reply()
    s.send(base64.b64encode(ep.user.encode()).decode() + "\r\n", "<b64 user>")
    s.reply()
    s.send(base64.b64encode(ep.password.encode()).decode() + "\r\n", "<b64 password>")
    s.reply()
    s.cmd("AUTH LOGIN")
    s.cmd("EHLO client.example.net")
    s.cmd("MAIL FROM:<%s>" % ep.user)
    s.cmd("MAIL FROM:<%s>" % ep.user)
    s.cmd("RCPT TO:<x@" + "z" * 5 + ".invalid>")
    s.cmd("RCPT TO:<>")
    s.cmd("RSET")
    s.cmd("MAIL FROM:<%s> SIZE=40000000" % ep.user)
    s.cmd("RSET")
    s.cmd("DATA")
    return bye(s)


@scenario("auth-wrong-587", wrong=1)
def sc_authwrong(ep):
    s = sess(ep, ep.port587, tls=True)
    s.send("AUTH LOGIN\r\n")
    s.reply()
    s.send(base64.b64encode(ep.user.encode()).decode() + "\r\n", "<b64 user>")
    s.reply()
    s.send(base64.b64encode(b"definitely-wrong").decode() + "\r\n", "<b64 wrong password>")
    s.reply()
    s.cmd("MAIL FROM:<%s>" % ep.user)
    return bye(s)


@scenario("timeout", wrong=1)
def sc_timeout(ep):
    s = Smtp(ep, ep.port25, timeout=700)
    s.reply()
    t0 = time.time()
    s.reply()
    s.log.append("(waited %d s)" % ((time.time() - t0) // 60 * 60))
    return s.log


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for side in "ab":
        ap.add_argument(f"--{side}", metavar="LABEL=HOST[:25:587]")
        ap.add_argument(f"--{side}-domain")
        ap.add_argument(f"--{side}-user")
        ap.add_argument(f"--{side}-cred-file")
        ap.add_argument(f"--{side}-pass-env")
    ap.add_argument("--only", nargs="*", default=[])
    ap.add_argument("--list", action="store_true")
    ap.add_argument("--show", action="store_true")
    ap.add_argument("--out")
    args = ap.parse_args()
    if args.list:
        for n, (fn, wrong) in SCENARIOS.items():
            print(f"{n:20} {'(opt-in) ' if wrong else ''}{fn.__doc__ or ''}")
        return 0
    eps = [Endpoint(getattr(args, s), getattr(args, f"{s}_domain"), getattr(args, f"{s}_user"),
                    getattr(args, f"{s}_cred_file"), getattr(args, f"{s}_pass_env")) for s in "ab"]
    names = args.only or [n for n, (_, w) in SCENARIOS.items() if not w]
    res = []
    for ep in eps:
        r = {}
        for n in names:
            try:
                r[n] = normalise(SCENARIOS[n][0](ep), ep)
            except Exception as e:  # noqa: BLE001
                r[n] = [f"!! {type(e).__name__}: {e}"]
            time.sleep(0.5)
        res.append(r)
    differing = 0
    for n in names:
        a, b = res[0][n], res[1][n]
        if args.show:
            for ep, r in zip(eps, res):
                print(f"--- {n} on {ep.label}")
                print("\n".join(r[n]))
        if args.out:
            os.makedirs(args.out, exist_ok=True)
            for ep, r in zip(eps, res):
                with open(os.path.join(args.out, f"{n}.{ep.label}.txt"), "w", encoding="utf-8") as f:
                    f.write("\n".join(r[n]) + "\n")
        if a == b:
            print(f"SAME  {n} ({len(a)} lines)")
            continue
        differing += 1
        print(f"DIFF  {n}")
        for l in difflib.unified_diff(a, b, eps[0].label, eps[1].label, lineterm="", n=1):
            print("   " + l)
    print(f"{len(names) - differing}/{len(names)} scenarios identical")
    return 1 if differing else 0


if __name__ == "__main__":
    sys.exit(main())
