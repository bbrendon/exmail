#!/usr/bin/env python3
"""Replays the same IMAP / POP3 sessions against two servers (normally the lab Exchange and exmail) and diffs
the normalised transcripts.  Test accounts only; never prints a password.

Usage (from the repository root):
  tests/e2e/.venv/bin/python tests/live/imap_pop_compare.py \
      --a lab=192.0.2.104 --a-cred-file analysis/raw/lab-credentials.txt --a-user reatest1@contoso.com \
      --b exmail=127.0.0.1:18143:18993:18110:18995 --b-user alice@example.com --b-pass-env EXMAIL_PASS \
      [--only NAME ...] [--list] [--show] [--keep]

  --a / --b      label=host[:imap:imaps:pop:pops]   (default ports 143 993 110 995)
  --*-cred-file  file with `user<TAB>password` lines (the lab file analysis/raw/lab-credentials.txt)
  --*-pass-env   name of an environment variable holding the password
  --show         print both transcripts, not just the differences
  --keep         do not delete the scratch folder the sessions create (default: it is removed)

The sessions are scripted in SCENARIOS below.  Each creates its own scratch folder (`zcmp-<pid>`) with test
messages via APPEND, so both servers hold the same data, and removes it at the end.  Volatile values (dates,
UIDVALIDITY, UIDs of foreign messages, host names, sizes of server generated content) are masked by normalise().
Wrong-password attempts are never made unless a scenario says so, and the lab allows at most 2 in total.
"""
import argparse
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
    def __init__(self, spec, cred_file, user, pass_env):
        label, _, rest = spec.partition("=")
        parts = rest.split(":")
        self.label = label
        self.host = parts[0]
        ports = [int(p) for p in parts[1:]] + [143, 993, 110, 995][len(parts) - 1 :]
        self.imap, self.imaps, self.pop, self.pops = ports[:4]
        self.user = user
        self.password = None
        if pass_env:
            self.password = os.environ[pass_env]
        elif cred_file:
            with open(cred_file, encoding="utf-8") as f:
                for line in f:
                    u, _, p = line.rstrip("\r\n").partition("\t")
                    if u.lower() == user.lower():
                        self.password = p
        if self.password is None:
            sys.exit(f"{label}: no password for {user}")

    def secret(self, text):
        return text.replace("%PASS%", self.password).replace("%USER%", self.user)


LOGS = []  # the transcript of every connection of the running scenario, in order of creation


class Wire:
    """A raw line oriented connection that records a transcript (passwords masked)."""

    def __init__(self, ep, port, implicit, timeout=15):
        self.ep = ep
        for attempt in range(4):
            try:
                raw = socket.create_connection((ep.host, port), timeout=timeout)
                raw.settimeout(timeout)
                self.sock = TLS.wrap_socket(raw, server_hostname=ep.host) if implicit else raw
                break
            except OSError:
                if attempt == 3:
                    raise
                time.sleep(2)
        self.buf = b""
        self.log = ["--- connection"]
        LOGS.append(self.log)

    def starttls(self):
        self.sock = TLS.wrap_socket(self.sock, server_hostname=self.ep.host)
        self.buf = b""

    def send(self, data, shown=None):
        if isinstance(data, str):
            data = data.encode()
        self.log.append("C: " + (shown if shown is not None else data.decode("latin-1").rstrip("\r\n")))
        try:
            self.sock.sendall(data)
        except OSError:
            self.log.append("S: <send failed, connection closed>")

    def line(self):
        while b"\n" not in self.buf:
            try:
                chunk = self.sock.recv(65536)
            except (ssl.SSLEOFError, ssl.SSLZeroReturnError, ConnectionError):
                return None
            if not chunk:
                return None
            self.buf += chunk
        l, _, self.buf = self.buf.partition(b"\n")
        return l.rstrip(b"\r").decode("latin-1")

    def pending(self):
        """Complete lines that arrive within a few milliseconds (a BYE or a `Connection is closed` line that follows a reply)."""
        out = []
        old = self.sock.gettimeout()
        try:
            self.sock.settimeout(0.25)
            while True:
                if b"\n" not in self.buf:
                    try:
                        chunk = self.sock.recv(65536)
                    except (socket.timeout, ssl.SSLError, ConnectionError):
                        break
                    if not chunk:
                        break
                    self.buf += chunk
                    continue
                l, _, self.buf = self.buf.partition(b"\n")
                out.append(l.rstrip(b"\r").decode("latin-1"))
        finally:
            self.sock.settimeout(old)
        return out

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


class Imap(Wire):
    def __init__(self, ep, implicit=True):
        super().__init__(ep, ep.imaps if implicit else ep.imap, implicit)
        self.n = 0
        self.grab("greeting", None)

    def grab(self, what, tag):
        """Reads server lines until the tagged completion (or one line when tag is None)."""
        out = []
        try:
            while True:
                l = self.line()
                if l is None:
                    self.log.append("S: <connection closed>")
                    break
                self.log.append("S: " + l)
                out.append(l)
                if tag is None or l.startswith(tag + " ") or l.startswith("+ "):
                    if tag is not None and re.match(re.escape(tag) + r" (NO|BAD)\b", l):
                        for extra in self.pending():
                            self.log.append("S: " + extra)
                            out.append(extra)
                    break
                m = re.search(r"\{(\d+)\}$", l)
                if m and not l.startswith(tag):
                    # literal data follows
                    need = int(m.group(1))
                    data = b""
                    while len(data) < need:
                        if self.buf:
                            take = self.buf[: need - len(data)]
                            self.buf = self.buf[len(take):]
                            data += take
                        else:
                            data += self.sock.recv(65536)
                    for dl in data.decode("latin-1").split("\r\n"):
                        self.log.append("S| " + dl)
        except socket.timeout:
            self.log.append("S: <timeout>")
        return out

    def cmd(self, text, shown=None, literal=None):
        self.n += 1
        tag = f"a{self.n}"
        self.send(f"{tag} {self.ep.secret(text)}\r\n", f"{tag} {shown if shown is not None else text}")
        if literal is not None:
            out = self.grab(text, tag)
            if out and out[-1].startswith("+"):
                self.sock.sendall(literal)
                self.log.append(f"C: <{len(literal)} byte literal>")
                self.sock.sendall(b"\r\n")
                return self.grab(text, tag)
            return out
        return self.grab(text, tag)

    def login(self):
        r = self.cmd('LOGIN "%USER%" "%PASS%"', 'LOGIN "<user>" "<pass>"')
        return r


class Pop(Wire):
    def __init__(self, ep, implicit=True):
        super().__init__(ep, ep.pops if implicit else ep.pop, implicit)
        self.grab(False)

    def grab(self, multi):
        out = []
        try:
            l = self.line()
            if l is None:
                self.log.append("S: <connection closed>")
                return out
            self.log.append("S: " + l)
            out.append(l)
            if l.startswith("-ERR"):
                for extra in self.pending():
                    self.log.append("S: " + extra)
                    out.append(extra)
            if multi and l.startswith("+OK"):
                while True:
                    l = self.line()
                    if l is None:
                        self.log.append("S: <connection closed>")
                        break
                    self.log.append("S: " + l)
                    out.append(l)
                    if l == ".":
                        break
        except socket.timeout:
            self.log.append("S: <timeout>")
        return out

    def cmd(self, text, multi=False, shown=None):
        self.send(self.ep.secret(text) + "\r\n", shown if shown is not None else text)
        return self.grab(multi)


# ----------------------------------------------------------------------------------------------- normalising

MONTH = "Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec"
RULES = [
    (re.compile(r'"\s?\d{1,2}-(?:%s)-\d{4} \d\d:\d\d:\d\d [+-]\d{4}"' % MONTH), '"<internaldate>"'),
    (re.compile(r"UIDVALIDITY \d+"), "UIDVALIDITY <n>"),
    (re.compile(r"\[APPENDUID \d+ "), "[APPENDUID <v> "),
    (re.compile(r"\[COPYUID \d+ "), "[COPYUID <v> "),
    (re.compile(r"zcmp-\d+"), "zcmp-<pid>"),
    (re.compile(r"(?i)\b(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun), \d{1,2} (?:%s) \d{4} \d\d:\d\d:\d\d [+-]\d{4}" % MONTH), "<date>"),
]


def normalise(lines, ep):
    out = []
    users = {ep.user.lower(): "<user>", ep.user.split("@")[0].lower(): "<local>"}
    for l in lines:
        for rx, rep in RULES:
            l = rx.sub(rep, l)
        for k, v in users.items():
            l = re.sub(re.escape(k), v, l, flags=re.I)
        out.append(l)
    return out


# ----------------------------------------------------------------------------------------------- test data

PID = os.getpid()
SCRATCH = f"zcmp-{PID}"

MSGS = [
    # 1: plain text, seen, with Cc and a reply-to
    (r"(\Seen)", "01-Jan-2026 08:20:30 +0000", (
        "From: Alice Example <alice@example.org>\r\nTo: Bob <bob@example.net>, carol@example.net\r\n"
        "Cc: Dave <dave@example.net>\r\nReply-To: noreply@example.org\r\n"
        "Subject: First message\r\nDate: Thu, 01 Jan 2026 08:20:30 +0000\r\n"
        "Message-ID: <zcmp1@example.org>\r\nMIME-Version: 1.0\r\n"
        "Content-Type: text/plain; charset=us-ascii\r\n\r\nHello world\r\nSecond line\r\n")),
    # 2: multipart/mixed with an attachment, unseen
    (None, "02-Feb-2026 10:00:00 +0100", (
        "From: alice@example.org\r\nTo: bob@example.net\r\nSubject: With attachment\r\n"
        "Date: Mon, 02 Feb 2026 10:00:00 +0100\r\nMessage-ID: <zcmp2@example.org>\r\nMIME-Version: 1.0\r\n"
        'Content-Type: multipart/mixed; boundary="BB"\r\n\r\n--BB\r\nContent-Type: text/plain; charset=utf-8\r\n'
        "Content-Transfer-Encoding: quoted-printable\r\n\r\nBody =C3=A9 text\r\n--BB\r\n"
        'Content-Type: application/octet-stream; name="data.bin"\r\nContent-Disposition: attachment; filename="data.bin"\r\n'
        "Content-Transfer-Encoding: base64\r\n\r\nAAECAwQFBgcICQ==\r\n--BB--\r\n")),
    # 3: alternative, encoded subject, flagged + answered
    (r"(\Flagged \Answered)", "03-Mar-2026 23:59:59 -0500", (
        "From: =?utf-8?B?w4lsw6g=?= <ele@example.org>\r\nTo: undisclosed-recipients:;\r\n"
        "Subject: =?utf-8?Q?Caf=C3=A9_menu?=\r\nDate: Tue, 03 Mar 2026 23:59:59 -0500\r\n"
        "Message-ID: <zcmp3@example.org>\r\nMIME-Version: 1.0\r\n"
        'Content-Type: multipart/alternative; boundary="AA"\r\n\r\n--AA\r\nContent-Type: text/plain\r\n\r\nplain\r\n'
        "--AA\r\nContent-Type: text/html\r\n\r\n<b>html</b>\r\n--AA--\r\n")),
    # 4: draft with an attached message and no Message-ID
    (r"(\Draft)", "04-Apr-2026 12:00:00 +0000", (
        "From: alice@example.org\r\nTo: bob@example.net\r\nSubject: Draft with message\r\n"
        "Date: Sat, 04 Apr 2026 12:00:00 +0000\r\nMIME-Version: 1.0\r\n"
        'Content-Type: multipart/mixed; boundary="MM"\r\n\r\n--MM\r\nContent-Type: text/plain\r\n\r\ntop\r\n'
        "--MM\r\nContent-Type: message/rfc822\r\n\r\nFrom: x@example.org\r\nSubject: inner\r\n\r\ninner body\r\n--MM--\r\n")),
]


def fix(msg):
    return msg.encode("latin-1") if isinstance(msg, str) else msg


def setup(ep):
    """Creates the scratch folders and messages (and three POP test messages in INBOX)."""
    c = Imap(ep)
    c.login()
    c.cmd(f"CREATE {SCRATCH}")
    c.cmd(f"CREATE {SCRATCH}/sub")
    for flags, date, msg in MSGS:
        b = fix(msg)
        c.cmd(f'APPEND {SCRATCH} {flags + " " if flags else ""}"{date}" {{{len(b)}}}', literal=b)
    for i in range(1, 4):
        b = fix(f"From: pop@example.org\r\nTo: x@example.net\r\nSubject: {SCRATCH} pop {i}\r\nDate: Thu, 01 Jan 2026 0{i}:00:00 +0000\r\n"
                f"Message-ID: <zcmp-pop{i}@example.org>\r\n\r\nPOP body {i}\r\n.dot line\r\n")
        c.cmd(f'APPEND INBOX "0{i}-Jan-2026 0{i}:00:00 +0000" {{{len(b)}}}', literal=b)
    c.cmd("LOGOUT")
    c.close()


def teardown(ep):
    """Removes everything the run (or an interrupted earlier one) created: `zcmp-*` folders, `INBOX/x`, test mail."""
    c = Imap(ep)
    c.login()
    names = []
    for l in c.cmd('LIST "" "zcmp-*"') + c.cmd('LIST "" "INBOX/x"'):
        m = re.match(r'\* LIST \([^)]*\) "/" (?:"(.*)"|(\S+))\s*$', l)
        if m:
            names.append(m.group(1) or m.group(2))
    # Children before parents.
    for odd in ("a*b", "a%b", "a\\b"):
        names.append(odd)
    for n in sorted(set(names), key=lambda x: (-x.count("/"), x)):
        c.cmd('DELETE "' + n.replace("\\", "\\\\").replace('"', '\\"') + '"')
    c.cmd("SELECT INBOX")
    r = c.cmd('SEARCH SUBJECT "zcmp-"')
    ids = [w for l in r if l.startswith("* SEARCH") for w in l.split()[2:]]
    if ids:
        c.cmd(f"STORE {','.join(ids)} +FLAGS.SILENT (\\Deleted)")
        c.cmd("EXPUNGE")
    c.cmd("LOGOUT")
    c.close()


# ----------------------------------------------------------------------------------------------- scenarios

SCENARIOS = {}


def scenario(name, kind="imap", live_wrong=0):
    def deco(fn):
        SCENARIOS[name] = (fn, kind, live_wrong)
        return fn
    return deco


def sess(ep):
    c = Imap(ep)
    c.login()
    return c


def sel(ep, folder=None, examine=False):
    c = sess(ep)
    c.cmd(f'{"EXAMINE" if examine else "SELECT"} {folder or SCRATCH}')
    return c


@scenario("imap-start")
def sc_start(ep):
    c = Imap(ep, implicit=False)
    c.cmd("CAPABILITY")
    c.cmd("NOOP")
    c.cmd("ID NIL")
    c.cmd('LOGIN "%USER%" "%PASS%"', 'LOGIN "<user>" "<pass>"')
    c.cmd("AUTHENTICATE PLAIN")
    c.cmd("STARTTLS")
    c.starttls()
    c.cmd("CAPABILITY")
    c.cmd("STARTTLS")
    c.cmd("LOGOUT")
    return c.log


@scenario("imap-implicit-tls")
def sc_tls(ep):
    c = Imap(ep)
    c.cmd("CAPABILITY")
    c.cmd("LOGOUT")
    c.cmd("NOOP")
    return c.log


@scenario("imap-auth")
def sc_auth(ep):
    import base64
    c = Imap(ep)
    c.cmd('LOGIN "%USER%" "%PASS%"', 'LOGIN "<user>" "<pass>"')
    c.cmd("CAPABILITY")
    c.cmd('LOGIN "%USER%" "%PASS%"', 'LOGIN "<user>" "<pass>"')
    c.cmd("AUTHENTICATE PLAIN")
    c.close()
    c = Imap(ep)
    plain = base64.b64encode(f"\0{ep.user}\0{ep.password}".encode()).decode()
    c.cmd(f"AUTHENTICATE PLAIN {plain}", "AUTHENTICATE PLAIN <ir>")
    c.cmd("NOOP")
    c.close()
    c = Imap(ep)
    c.send(f"a1 AUTHENTICATE PLAIN\r\n")
    c.grab("a1", "a1")
    c.send(plain + "\r\n", "<plain response>")
    c.grab("a1", "a1")
    c.cmd("NOOP")
    c.close()
    # cancel, unknown mechanisms (no password involved)
    c = Imap(ep)
    c.send("a1 AUTHENTICATE PLAIN\r\n")
    c.grab("a1", "a1")
    c.send("*\r\n")
    c.grab("a1", "a1")
    c.cmd("AUTHENTICATE FOO")
    c.cmd("AUTHENTICATE NTLM")
    c.cmd("AUTHENTICATE GSSAPI")
    c.cmd("AUTHENTICATE")
    c.close()
    c = Imap(ep)
    c.send("a1 AUTHENTICATE XOAUTH2\r\n")
    c.grab("a1", "a1")
    c.send("*\r\n")
    c.grab("a1", "a1")
    c.cmd("AUTHENTICATE PLAIN =")
    c.cmd("AUTHENTICATE PLAIN a b c")
    c.close()
    return c.log


def login_variants(ep):
    """LOGIN with the other spellings of the account name; right password only."""
    out = []
    local = ep.user.split("@")[0]
    domain = ep.user.split("@")[1]
    nb = domain.split(".")[0].upper()
    forms = [ep.user, local, f"{nb}\\{local}", f"{nb}/{local}", ep.user.upper(), f"{local}@{domain.upper()}"]
    for f in forms:
        c = Imap(ep)
        c.send(f'a1 LOGIN "{f.replace(chr(92), chr(92) * 2)}" "{ep.password}"\r\n', f'a1 LOGIN "{f.replace(local, "<local>").replace(domain, "<domain>").replace(nb, "<nb>")}" "<pass>"')
        c.grab("a1", "a1")
        c.close()
        out += c.log
    return out


@scenario("imap-login-failure", live_wrong=1)
def sc_login_failure(ep):
    """One wrong password (opt-in: name it with --only): the answer and how long it takes."""
    import time
    c = Imap(ep)
    t = time.monotonic()
    c.send(f'a1 LOGIN "{ep.user}" "%PASS%-wrong"\r\n'.replace("%PASS%", ep.password), 'a1 LOGIN "<user>" "<wrong pass>"')
    c.grab("a1", "a1")
    took = time.monotonic() - t
    c.log.append("S: <answered %s>" % ("at once (under 1 s)" if took < 1 else "after 1-5 s" if took < 5 else "after more than 5 s"))
    c.cmd("NOOP")
    c.close()
    return c.log


@scenario("imap-login-names")
def sc_login_names(ep):
    return login_variants(ep)


@scenario("imap-invalid-counters")
def sc_counters(ep):
    out = []
    # three unknown commands
    c = Imap(ep)
    for w in ("FOO", "BAR", "BAZ"):
        c.cmd(w)
    out += c.log
    # invalid state x3 (pre-auth)
    c = Imap(ep)
    for w in ("SELECT INBOX", "LIST \"\" *", "FETCH 1 FLAGS"):
        c.cmd(w)
    out += c.log
    # parse errors x3 logged in
    c = sess(ep)
    c.log.clear()
    for w in ("NOOP x", "SELECT", "LIST"):
        c.cmd(w)
    out += c.log
    # non-ASCII, line too long, tag only, empty line
    c = Imap(ep)
    c.send("a1 NOOP \u00e9\r\n".encode("utf-8"), "a1 NOOP <non-ascii>")
    c.grab("x", "a1")
    c.close()
    out += c.log
    c = Imap(ep)
    c.send(b"a1 NOOP " + b"x" * 11000 + b"\r\n", "a1 NOOP <11000 x>")
    c.grab("x", "a1")
    c.close()
    out += c.log
    c = Imap(ep)
    c.send(b"y" * 11000 + b"\r\n", "<11000 y>")
    c.grab("x", "*")
    c.close()
    out += c.log
    for raw in ("a1\r\n", "\r\n", "a1 \r\n", "(a NOOP\r\n", "a%1 NOOP\r\n"):
        c = Imap(ep)
        c.send(raw)
        c.grab("x", None)
        c.close()
        out += c.log
    # oversize literals
    c = Imap(ep)
    c.send("a1 LOGIN {70000}\r\n")
    c.grab("x", None)
    c.close()
    out += c.log
    c = sess(ep)
    c.log.clear()
    c.send("a9 SEARCH SUBJECT {99999999}\r\n")
    c.grab("x", "a9")
    c.send("a10 APPEND INBOX {99999999}\r\n")
    c.grab("x", "a10")
    c.close()
    out += c.log
    return out


PARSE_CASES = [
    "NOOP x", "CAPABILITY x", "LOGOUT x", "SELECT", "SELECT a b", "EXAMINE", "CREATE", "CREATE a b", "DELETE", "RENAME a",
    "LIST", 'LIST ""', 'LIST "" * x', "LSUB", "STATUS INBOX", "STATUS INBOX MESSAGES", "STATUS INBOX (FOO)", "STATUS",
    "FETCH 1", "FETCH", "FETCH 1 (FOO)", "FETCH 1 FLAGS x", "STORE 1 FLAGS", "STORE 1 FLAGS \\Seen", "STORE 1 FOO (\\Seen)",
    "STORE 1 +FLAGS (\\Recent)", "STORE 1 +FLAGS (\\Bogus)", "STORE 1 +FLAGS (keyword)", "COPY 1", "COPY 1 a b", "SEARCH", "SEARCH FOO",
    "SEARCH CHARSET FOO ALL", "SEARCH 0", "SEARCH 1:*", "EXPUNGE x", "CLOSE x", "CHECK x", "SUBSCRIBE", "UID", "UID FOO", "UID FETCH",
    "NAMESPACE x", "IDLE x", "APPEND", "APPEND a", 'APPEND nosuch {1}', "FETCH 0 FLAGS", "FETCH 99 FLAGS", "FETCH 1:* FLAGS",
    "FETCH 4294967295 FLAGS", "FETCH 5000000000 FLAGS", "FETCH a FLAGS", "FETCH 2:1 FLAGS", "UID FETCH 99 FLAGS", "UID FETCH 0 FLAGS",
    "UID STORE 99 FLAGS (\\Seen)", "UID SEARCH 99", "UID COPY 99 INBOX", "UID EXPUNGE 1", "UID MOVE 99 INBOX", "MOVE 1", "MOVE 99 INBOX",
    "COPY 99 INBOX", "COPY 1 nosuch", "MOVE 1 nosuch", "STORE 99 FLAGS (\\Seen)", "SORT (DATE) UTF-8 ALL", "THREAD REFERENCES UTF-8 ALL",
    "ENABLE UTF8=ACCEPT", "X-FOO", "GETQUOTA \"\"", "GETQUOTAROOT INBOX", "SETACL INBOX a b", "LIST (SPECIAL-USE) \"\" *",
    "LIST \"\" \"*\" RETURN (CHILDREN)", "XLIST \"\" *", "LOGIN a b", "STARTTLS", "UNSELECT x", "NOOP \"\"",
]


@scenario("imap-parse-errors")
def sc_parse(ep):
    out = []
    for case in PARSE_CASES:
        c = sel(ep)
        c.log.clear()
        c.log.append("--- " + case)
        if case.startswith("APPEND nosuch"):
            c.send("a3 APPEND nosuch {1}\r\n")
            c.grab("x", "a3")
            c.sock.sendall(b"x\r\n")
            c.grab("x", "a3")
        else:
            c.cmd(case)
        c.close()
        out += ["--- " + case] + c.log
    return out


@scenario("imap-select-status")
def sc_select(ep):
    c = sess(ep)
    for cmd in (f"SELECT {SCRATCH}", f"EXAMINE {SCRATCH}", "SELECT nosuch", f"SELECT {SCRATCH}/sub", "SELECT INBOX/nosuch",
                f'SELECT "{SCRATCH}"', f"SELECT {SCRATCH.upper()}", "SELECT \"\"", "CHECK", "CLOSE", "CHECK",
                f"STATUS {SCRATCH} (MESSAGES RECENT UIDNEXT UIDVALIDITY UNSEEN)", f"STATUS {SCRATCH} (messages uidnext)",
                f"STATUS {SCRATCH}/sub (MESSAGES UNSEEN UIDNEXT)", "STATUS nosuch (MESSAGES)", f"STATUS {SCRATCH} ()",
                f"STATUS {SCRATCH} (MESSAGES MESSAGES)", f"STATUS {SCRATCH} (HIGHESTMODSEQ)", f"STATUS {SCRATCH} (SIZE)",
                f"STATUS {SCRATCH} MESSAGES", f"STATUS {SCRATCH} (MESSAGES"):
        c.cmd(cmd)
    c.cmd(f"SELECT {SCRATCH}")
    c.cmd(f"SELECT {SCRATCH}")
    c.cmd("UNSELECT")
    c.cmd("NOOP")
    c.cmd(f"EXAMINE {SCRATCH}")
    c.cmd("STORE 1 +FLAGS (\\Seen)")
    c.cmd("EXPUNGE")
    c.cmd("CLOSE")
    c.cmd("NAMESPACE")
    c.cmd("ID (\"name\" \"x\")")
    c.cmd("ID NIL")
    c.cmd("LOGOUT")
    return c.log


FETCH_ITEMS = [
    "FLAGS", "UID", "INTERNALDATE", "RFC822.SIZE", "ENVELOPE", "BODYSTRUCTURE", "BODY", "RFC822", "RFC822.HEADER", "RFC822.TEXT",
    "BODY[]", "BODY.PEEK[]", "BODY[HEADER]", "BODY[TEXT]", "BODY[1]", "BODY[1.MIME]", "BODY[2]", "BODY[MIME]", "BODY[HEADER.FIELDS (SUBJECT FROM)]",
    "BODY[HEADER.FIELDS.NOT (SUBJECT FROM)]", "BODY[]<0.20>", "BODY[TEXT]<5.10>", "BODY[1]<100.10>", "BODY[3]", "BODY[1.1]", "BODY[2.TEXT]",
    "ALL", "FAST", "FULL", "(FLAGS UID)", "(UID FLAGS INTERNALDATE RFC822.SIZE)", "(BODY.PEEK[HEADER.FIELDS (DATE)] UID)", "BODYSTRUCTURE UID",
    "(FLAGS BODY[1])", "(UID BODY.PEEK[TEXT])", "BINARY[1]", "BINARY.SIZE[1]", "X-GM-MSGID", "MODSEQ", "(FLAGS FLAGS)", "FLAGS UID FLAGS",
]


@scenario("imap-fetch")
def sc_fetch(ep):
    out = []
    for n in range(1, 5):
        c = sel(ep, examine=True)
        c.log.clear()
        for it in FETCH_ITEMS:
            c.cmd(f"FETCH {n} {it}")
        c.cmd("UID FETCH 1:* (UID FLAGS)")
        c.cmd("FETCH 1:* (FLAGS)")
        c.cmd("FETCH 2:3 (UID)")
        c.cmd("FETCH 1,3 (UID)")
        c.cmd("FETCH * (UID)")
        c.cmd("UID FETCH 3:* (UID)")
        c.cmd("UID FETCH * (UID)")
        c.cmd("UID FETCH 2 (UID FLAGS) ")
        c.close()
        out += c.log
        if n == 2:
            break
    # item set on message 3 and 4 with fewer items (bodystructure variety)
    for n in (3, 4):
        c = sel(ep, examine=True)
        c.log.clear()
        for it in ("ENVELOPE", "BODYSTRUCTURE", "BODY", "BODY[]", "BODY[HEADER]", "BODY[1]", "BODY[2]", "BODY[2.HEADER]", "BODY[2.1]",
                   "RFC822.SIZE", "BODY[1.MIME]", "BODY[2.MIME]", "BODY[TEXT]", "RFC822.TEXT"):
            c.cmd(f"FETCH {n} {it}")
        c.close()
        out += c.log
    # SEEN side effects
    c = sel(ep)
    c.log.clear()
    c.cmd("FETCH 2 BODY[TEXT]")
    c.cmd("FETCH 2 FLAGS")
    c.cmd("FETCH 3 BODY.PEEK[TEXT]")
    c.cmd("FETCH 3 FLAGS")
    c.cmd("STORE 2 -FLAGS.SILENT (\\Seen)")
    c.cmd("FETCH 4 RFC822.HEADER")
    c.cmd("FETCH 4 FLAGS")
    c.cmd("FETCH 4 RFC822")
    c.cmd("FETCH 4 FLAGS")
    c.cmd("STORE 4 -FLAGS.SILENT (\\Seen)")
    c.close()
    out += c.log
    return out


SEARCHES = [
    "ALL", "SEEN", "UNSEEN", "FLAGGED", "UNFLAGGED", "ANSWERED", "UNANSWERED", "DELETED", "UNDELETED", "DRAFT", "UNDRAFT", "RECENT", "NEW", "OLD",
    "SUBJECT first", "SUBJECT FIRST", "SUBJECT \"caf\u00e9\"", "SUBJECT Café", "FROM alice", "TO bob", "CC dave", "BCC x", "BODY hello", "TEXT hello",
    'TEXT "Second line"', "HEADER Message-ID zcmp2", "HEADER X-None x", "KEYWORD foo", "UNKEYWORD foo", "BEFORE 2-Feb-2026", "ON 2-Feb-2026",
    "SINCE 2-Feb-2026", "SENTBEFORE 2-Feb-2026", "SENTON 2-Feb-2026", "SENTSINCE 2-Feb-2026", "LARGER 500", "SMALLER 500", "UID 2:3", "1:2", "2:*",
    "NOT SEEN", "OR SEEN FLAGGED", "(SEEN FLAGGED)", "SEEN UNFLAGGED", "OR OR SEEN FLAGGED DRAFT", "ALL UNSEEN", "CHARSET UTF-8 SUBJECT caf\u00e9",
    "CHARSET US-ASCII ALL", "CHARSET ISO-8859-1 ALL", "CHARSET BOGUS ALL", "UNSEEN SUBJECT x", "NOT", "OR SEEN", "SUBJECT", "SINCE bogus", "()",
    "99", "0", "SUBJECT {5}", "MODSEQ 1", "ANSWERED DELETED", "BODY Second", "BODY \"\"", "SUBJECT \"\"",
]


@scenario("imap-search")
def sc_search(ep):
    c = sel(ep, examine=True)
    for q in SEARCHES:
        c.cmd(f"SEARCH {q}")
    for q in ("ALL", "UNSEEN", "UID 2:3", "SUBJECT first", "2:*", "FROM alice", "CHARSET UTF-8 ALL"):
        c.cmd(f"UID SEARCH {q}")
    c.send("a99 SEARCH SUBJECT {5}\r\n")
    c.grab("x", "a99")
    c.send("first\r\n")
    c.grab("x", "a99")
    c.cmd("LOGOUT")
    return c.log


@scenario("imap-store-copy-expunge")
def sc_store(ep):
    c = sel(ep)
    for cmd in ("STORE 1 +FLAGS (\\Deleted)", "FETCH 1 FLAGS", "STORE 1 -FLAGS (\\Deleted)", "STORE 1 FLAGS (\\Flagged \\Draft)", "STORE 1 FLAGS ()",
                "STORE 1 FLAGS.SILENT (\\Seen)", "STORE 1 +FLAGS \\Answered", "STORE 1:2 +FLAGS ($MDNSent)", "STORE 1 +FLAGS ($Forwarded)",
                "STORE 1 +FLAGS (foo)", "STORE 1 +FLAGS (\\Seen foo)", "FETCH 1:2 FLAGS", "STORE 1 -FLAGS (\\Seen \\Answered \\Flagged $MDNSent)",
                "STORE 1:* +FLAGS.SILENT (\\Deleted)", "FETCH 1:* FLAGS", "STORE 1:* -FLAGS.SILENT (\\Deleted)",
                "STORE 5 +FLAGS (\\Seen)", "STORE 3:9 +FLAGS (\\Seen)", "UID STORE 2 +FLAGS (\\Deleted)", "UID STORE 2:99 -FLAGS (\\Deleted)",
                "UID STORE 99 +FLAGS (\\Seen)", f"COPY 1 {SCRATCH}/sub", f"COPY 1:2 {SCRATCH}/sub", f"UID COPY 3 {SCRATCH}/sub",
                f"COPY 99 {SCRATCH}/sub", "COPY 1 nosuch", f"COPY 1 {SCRATCH}", f"STATUS {SCRATCH}/sub (MESSAGES UIDNEXT)",
                f"MOVE 1 {SCRATCH}", f"UID MOVE 4 {SCRATCH}/sub", f"MOVE 99 {SCRATCH}/sub", "MOVE 1 nosuch", "NOOP", "FETCH 1:* (UID FLAGS)",
                "STORE 1 +FLAGS (\\Deleted)", "EXPUNGE", "FETCH 1:* (UID)", "UID EXPUNGE 1:99", "EXPUNGE", "CLOSE"):
        c.cmd(cmd)
    c.cmd(f"SELECT {SCRATCH}/sub")
    c.cmd("FETCH 1:* (UID FLAGS RFC822.SIZE)")
    c.cmd("STORE 1:* +FLAGS (\\Deleted)")
    c.cmd("CLOSE")
    c.cmd(f"SELECT {SCRATCH}")
    c.cmd("FETCH 1:* (UID FLAGS)")
    c.cmd("LOGOUT")
    return c.log


@scenario("imap-folders")
def sc_folders(ep):
    c = sess(ep)
    z = SCRATCH
    for cmd in ('LIST "" ""', f'LIST "" {z}*', f'LIST "" "{z}/%"', f'LIST {z} "*"', f'LIST "{z}/" "*"', f'LIST "" "{z.upper()}*"', f'LIST "" "{z}/SUB"',
                'LIST "" INBOX', 'LIST "" inbox', 'LIST "" "*"', 'LIST "" "%"', 'LIST "INBOX" "*"', 'LIST "" "INBOX/*"', 'LIST "" "I*"',
                'LIST "" "***********"', 'LIST "" "*%*%*%*%*%*%*%*%*%*%*"', 'LIST "" "*%*%*%*%*%*%*%*%*%*%*%*"', 'LIST "#news" "*"', 'LIST "/" "*"',
                f'LSUB "" "{z}*"', 'LSUB "" ""', 'LSUB "" "*"', 'LSUB "" "%"',
                f"SUBSCRIBE {z}/sub", f'LSUB "" "{z}*"', f'LSUB "" "{z}/%"', f'LSUB "" "{z}/*"', f"UNSUBSCRIBE {z}/sub", f'LSUB "" "{z}*"',
                f"SUBSCRIBE {z}/sub/deep", f'LSUB "" "{z}*"', f'LSUB "" "{z}/%"', f"UNSUBSCRIBE {z}/sub/deep", "SUBSCRIBE nosuch-zcmp", "UNSUBSCRIBE nosuch-zcmp",
                'SUBSCRIBE ""', "SUBSCRIBE INBOX", "UNSUBSCRIBE INBOX", 'LSUB "" "*"',
                f"CREATE {z}/a", f"CREATE {z}/a", f"CREATE {z}/b/c/d", f'LIST "" "{z}/*"', f"CREATE {z}/a/", f"CREATE {z}/E&AOk-", f"CREATE {z}/x/y z",
                f'LIST "" "{z}/*"', "@new", "CREATE INBOX", "CREATE inbox", "CREATE INBOX/x", "CREATE Drafts", "CREATE \"Sent Items\"", "CREATE \"Deleted Items\"",
                "@new", 'CREATE ""', "CREATE /", f"CREATE {z}//x", f"CREATE /{z}x", "CREATE a\\b", 'CREATE "a*b"', 'CREATE "a%b"', f"CREATE {z}/&-amp", "@new",
                f"RENAME {z}/a {z}/a2", f"RENAME {z}/a {z}/a3", f"RENAME {z}/a2 {z}/a2", f"RENAME {z}/a2 {z}/b", f"RENAME {z}/a2 {z}/n/m/o", f"RENAME {z}/a2 {z}/a2/inner",
                f"RENAME nosuch {z}/q", f"RENAME {z}/a2 INBOX", "RENAME INBOX zcmp-inbox-copy", f"SUBSCRIBE {z}/b", f"RENAME {z}/b {z}/b2", f'LSUB "" "{z}/*"', f"UNSUBSCRIBE {z}/b", f"UNSUBSCRIBE {z}/b2", f'LIST "" "{z}/*"', "@new",
                f"DELETE {z}/a2", f"DELETE {z}/b2", f"DELETE {z}/b2/c", f"DELETE {z}/b2/c/d", f"DELETE {z}/b2/c", f"DELETE {z}/b2", "DELETE nosuch", "DELETE INBOX",
                "DELETE inbox", "@new", "DELETE Drafts", "DELETE \"Sent Items\"", "DELETE \"Deleted Items\"", "DELETE Calendar", 'DELETE ""', f"DELETE {z}/x/y z",
                f"DELETE {z}/x", f"DELETE {z}/E&AOk-", f"DELETE {z}/&-amp", f'LIST "" "{z}/*"', 'LIST "" "*"'):
        if cmd == "@new":  # the failure counters end a connection after ten failed commands
            c.cmd("LOGOUT")
            c = sess(ep)
            continue
        c.cmd(cmd)
    c.cmd("DELETE zcmp-inbox-copy")
    c.cmd("LOGOUT")
    return c.log


@scenario("imap-append")
def sc_append(ep):
    c = sess(ep)
    z = SCRATCH
    small = b"Subject: tiny\r\n\r\nx\r\n"
    n = [0]

    def app(text, body, shown=None):
        c.cmd(text.replace("{n}", "{%d}" % len(body)), shown, literal=body)

    c.cmd(f"SELECT {z}/sub")
    app(f"APPEND {z}/sub {{n}}", small)
    app(f'APPEND {z}/sub (\\Seen \\Flagged) "05-May-2026 05:05:05 +0200" {{n}}', small)
    app(f"APPEND {z}/sub (\\Seen) {{n}}", small)
    app(f'APPEND {z}/sub "05-May-2026 05:05:05 +0200" {{n}}', small)
    app(f"APPEND {z}/sub (foo \\Deleted \\Draft \\Answered) {{n}}", small)
    app(f"APPEND {z}/sub (\\Recent) {{n}}", small)
    app(f"APPEND {z}/sub {{n}}", b"")
    app(f"APPEND {z}/sub {{n}}", b"no headers at all\n")
    app(f"APPEND {z}/sub {{n}}", b"Subject: lf only\n\nbody\n")
    app(f"APPEND {z}/sub {{n}}", b"Subject: bare cr\r\rbody\r\n")
    app(f"APPEND nosuch-zcmp {{n}}", small)
    app("APPEND INBOX/nosuch {n}", small)
    app('APPEND "" {n}', small)
    app(f'APPEND {z}/sub "bad date" {{n}}', small)
    app(f"APPEND {z}/sub (\\Bogus) {{n}}", small)
    app(f"APPEND Calendar {{n}}", small)
    app(f"APPEND Contacts {{n}}", small)
    app("APPEND Drafts {n}", small)
    c.cmd(f"SELECT {z}/sub")
    c.cmd("FETCH 1:* (UID FLAGS INTERNALDATE RFC822.SIZE)")
    c.cmd("FETCH 1:* (BODY.PEEK[HEADER])")
    c.cmd("FETCH 8:9 (BODY.PEEK[])")
    c.cmd(f"STORE 1:* +FLAGS.SILENT (\\Deleted)")
    c.cmd("CLOSE")
    c.cmd("LOGOUT")
    # drafts cleanup
    d = sel(ep, "Drafts")
    r = d.cmd(f"SEARCH SUBJECT tiny")
    ids = [w for l in r if l.startswith("* SEARCH") for w in l.split()[2:]]
    if ids:
        d.cmd(f"STORE {','.join(ids)} +FLAGS.SILENT (\\Deleted)")
        d.cmd("CLOSE")
    d.close()
    return c.log


@scenario("imap-idle")
def sc_idle(ep):
    c = sel(ep)
    c.cmd("IDLE")
    c.send("DONE\r\n")
    c.grab("IDLE", "a")
    c.cmd("IDLE")
    c.send("DONE\r\n")
    c.grab("IDLE", "a")
    c.send("a50 IDLE\r\n")
    c.grab("IDLE", "a50")
    c.send("NOOP\r\n")
    c.grab("IDLE", "a50")
    c.cmd("NOOP")
    c.close()
    return c.log


@scenario("imap-shared-names", "imap")
def sc_shared(ep):
    out = []
    if not ep.shared:
        return ["<no shared mailbox configured>"]
    local = ep.user.split("@")[0]
    domain = ep.user.split("@")[1]
    nb = domain.split(".")[0].upper()
    sh_local = ep.shared.split("@")[0]
    forms = [f"{ep.user}/{ep.shared}", f"{ep.user}/{sh_local}", f"{nb}/{local}/{sh_local}", f"{nb}\\{local}/{sh_local}", f"{ep.user}/nosuchmailbox"]
    for f in forms:
        c = Imap(ep)
        shown = f.replace(ep.user, "<user>").replace(ep.shared, "<shared>").replace(sh_local, "<sh>").replace(local, "<local>").replace(nb, "<nb>")
        c.send(f'a1 LOGIN "{f.replace(chr(92), chr(92) * 2)}" "{ep.password}"\r\n', f'a1 LOGIN "{shown}" "<pass>"')
        r = c.grab("a1", "a1")
        if r and " OK " in r[-1]:
            c.cmd("LIST \"\" INBOX")
            c.cmd("SELECT INBOX")
            c.cmd("STATUS INBOX (MESSAGES)")
        c.close()
        out += c.log
    return out


# ------------------------------------------------------------------------------------------------- POP3

def popc(ep, implicit=True, login=True):
    p = Pop(ep, implicit)
    p.total = None
    if login:
        p.cmd("USER %USER%", shown="USER <user>")
        p.cmd("PASS %PASS%", shown="PASS <pass>")
    return p


def mine(ep):
    """A logged in POP session and the total, with STAT hidden from the transcript. The last three messages are the test ones."""
    p = popc(ep)
    r = p.cmd("STAT")
    p.total = int(r[0].split()[1])
    del p.log[-2:]
    return p


def rel(p, lines_from):
    """Rewrites absolute message numbers near the end of the maildrop as T-k so both servers read alike."""
    for i in range(lines_from, len(p.log)):
        l = p.log[i]
        m = re.match(r"S: (\+OK )?(\d+)( .*)?$", l)
        if m and p.total and p.total - 8 <= int(m.group(2)) <= p.total:
            p.log[i] = f"S: {m.group(1) or ''}T-{p.total - int(m.group(2))}{m.group(3) or ''}"


def pcmd(p, text, multi=False, shown=None):
    """Sends a command that names messages as T-k (T = number of messages)."""
    real = re.sub(r"T-(\d+)", lambda m: str(p.total - int(m.group(1))), text.replace("T+1", str(p.total + 1)))
    start = len(p.log)
    r = p.cmd(real, multi, shown=shown if shown else text)
    rel(p, start)
    return r


def summarise(p, cmd, keep=3):
    """A multi-line listing: the status line and the last `keep` entries (the maildrop of the account is not ours)."""
    r = p.cmd(cmd, True)
    del p.log[-len(r):]
    if r and r[0].startswith("+OK"):
        p.log.append("S: " + re.sub(r"\d+", "<n>", r[0], count=2 if cmd == "LIST" else 0))
        p.log.append(f"S: <{len(r) - 2} entries>" if len(r) - 2 == p.total else f"S: <{len(r) - 2} entries, expected {p.total}>")
        for l in r[-1 - keep: -1]:
            n, _, rest = l.partition(" ")
            p.log.append(f"S: T-{p.total - int(n)} " + (re.sub(r"\d+", "<id>", rest) if cmd == "UIDL" else rest))
        p.log.append("S: .")
    else:
        p.log.extend("S: " + l for l in r)
    return r


@scenario("pop-start", "pop")
def sc_pop_start(ep):
    p = Pop(ep, implicit=False)
    p.cmd("CAPA", True)
    p.cmd("USER %USER%", shown="USER <user>")
    p.cmd("STLS")
    p.starttls()
    p.cmd("CAPA", True)
    p.cmd("STLS")
    p.cmd("QUIT")
    p = Pop(ep, implicit=False)
    p.cmd("STLS x")
    p.cmd("AUTH")
    p.cmd("NOOP")
    p.cmd("QUIT")


@scenario("pop-capa-auth", "pop")
def sc_pop_capa(ep):
    p = Pop(ep)
    p.cmd("CAPA", True)
    p.cmd("CAPA x", True)
    p.cmd("AUTH", True)
    p.cmd("QUIT")
    p = Pop(ep)
    p.cmd("AUTH FOO")
    p.cmd("AUTH PLAIN a b")
    p.cmd("QUIT")
    p = Pop(ep)
    p.cmd("AUTH NTLM")
    p.cmd("AUTH GSSAPI")
    p.cmd("AUTH XOAUTH2")
    p.cmd("QUIT")
    p = Pop(ep)
    p.send("AUTH PLAIN\r\n")
    p.grab(False)
    p.send("*\r\n")
    p.grab(False)
    p.cmd("STAT")
    p.cmd("QUIT")


@scenario("pop-login", "pop")
def sc_pop_login(ep):
    import base64
    plain = base64.b64encode(f"\0{ep.user}\0{ep.password}".encode()).decode()
    p = Pop(ep)
    p.cmd("USER %USER%", shown="USER <user>")
    p.cmd("USER %USER%", shown="USER <user>")
    p.cmd("PASS %PASS%", shown="PASS <pass>")
    p.cmd("PASS %PASS%", shown="PASS <pass>")
    p.cmd("USER %USER%", shown="USER <user>")
    p.cmd("AUTH")
    p.cmd("QUIT")
    p = Pop(ep)
    p.send("AUTH PLAIN\r\n")
    p.grab(False)
    p.send(plain + "\r\n", "<plain response>")
    p.grab(False)
    p.cmd("NOOP")
    p.cmd("AUTH")
    p.cmd("QUIT")
    p = Pop(ep)
    p.cmd("USER %USER% extra", shown="USER <user> extra")
    p.cmd("PASS %PASS%", shown="PASS <pass>")
    p.cmd("QUIT")
    p = Pop(ep)
    p.cmd("USER")
    p.cmd("PASS")
    p.cmd("PASS x")
    p = Pop(ep)
    p.cmd("USER %USER%", shown="USER <user>")
    p.cmd("PASS", shown="PASS")
    p.cmd("QUIT")
    local = ep.user.split("@")[0]
    domain = ep.user.split("@")[1]
    nb = domain.split(".")[0].upper()
    for f in (ep.user, local, f"{nb}\\{local}", f"{nb}/{local}"):
        p = Pop(ep)
        p.send(f"USER {f}\r\n", "USER <variant>")
        p.grab(False)
        p.send(f"PASS {ep.password}\r\n", "PASS <pass>")
        p.grab(False)
        p.cmd("QUIT")
    for f in (ep.user, f"{nb}/{local}", local):
        p = Pop(ep)
        p.send("AUTH PLAIN\r\n")
        p.grab(False)
        p.send(base64.b64encode(f"\0{f}\0{ep.password}".encode()).decode() + "\r\n", "<plain response with variant name>")
        p.grab(False)
        p.cmd("QUIT")


@scenario("pop-invalid-counters", "pop")
def sc_pop_counters(ep):
    p = Pop(ep)
    for w in ("FOO", "BAR", "BAZ"):
        p.cmd(w)
    p = Pop(ep)
    for w in ("STAT", "LIST", "RETR 1", "NOOP"):
        p.cmd(w)
    p = Pop(ep)
    for w in ("USER", "STAT", "PASS x", "NOOP"):
        p.cmd(w)
    p = Pop(ep)
    p.send(b"USER " + b"x" * 600 + b"\r\n", "USER <600 x>")
    p.grab(False)
    p = Pop(ep)
    p.send("USER \u00e9\r\n".encode("utf-8"), "USER <non-ascii>")
    p.grab(False)
    p.send("USER \u00e9\r\n".encode("utf-8"), "USER <non-ascii>")
    p.grab(False)
    p.send("USER \u00e9\r\n".encode("utf-8"), "USER <non-ascii>")
    p.grab(False)
    p = Pop(ep)
    for raw in ("\r\n", " \r\n", "stat\r\n"):
        p.send(raw)
        p.grab(False)
    p = mine(ep)
    for w in ("FOO", "STAT x y", "LIST x"):
        pcmd(p, w)
    p = mine(ep)
    for i in range(12):
        pcmd(p, "RETR T+1")


@scenario("pop-listing", "pop")
def sc_pop_listing(ep):
    p = mine(ep)
    r = p.cmd("STAT")
    del p.log[-2:]
    p.log.append("S: " + re.sub(r"\d+", "<n>", r[0]))
    summarise(p, "LIST")
    summarise(p, "UIDL")
    pcmd(p, "LIST T-0")
    pcmd(p, "LIST T-2")
    pcmd(p, "UIDL T-0")
    pcmd(p, "UIDL T-2")
    pcmd(p, "LIST T+1")
    pcmd(p, "UIDL T+1")
    p = mine(ep)
    for w in ("LIST 0", "LIST -1", "LIST x"):
        pcmd(p, w)
    p = mine(ep)
    for w in ("UIDL 0", "UIDL -1", "UIDL x"):
        pcmd(p, w)
    p = mine(ep)
    for w in ("LIST 1 2", "UIDL 1 2", "STAT x"):
        pcmd(p, w)


@scenario("pop-retr-top", "pop")
def sc_pop_retr(ep):
    p = mine(ep)
    pcmd(p, "RETR T-2", True)
    pcmd(p, "RETR T-1", True)
    pcmd(p, "TOP T-2 0", True)
    pcmd(p, "TOP T-2 1", True)
    pcmd(p, "TOP T-2 100", True)
    pcmd(p, "LIST T-2")
    pcmd(p, "QUIT")
    for case in ("RETR", "RETR 0", "RETR -1", "RETR x", "RETR T+1", "RETR 1 2", "TOP", "TOP T-2", "TOP T-2 x", "TOP T-2 -1", "TOP 0 1",
                 "TOP T+1 1", "TOP T-2 1 2", "TOP T-2 99999999999"):
        p = mine(ep)
        pcmd(p, case, True)
        p.cmd("QUIT")


@scenario("pop-dele-rset-quit", "pop")
def sc_pop_dele(ep):
    p = mine(ep)
    pcmd(p, "DELE T-0")
    pcmd(p, "DELE T-0")
    pcmd(p, "RETR T-0")
    pcmd(p, "LIST T-0")
    pcmd(p, "UIDL T-0")
    pcmd(p, "TOP T-0 0")
    r = p.cmd("STAT")
    del p.log[-2:]
    p.log.append("S: " + re.sub(r"\d+", "<n>", r[0]))
    pcmd(p, "RSET")
    pcmd(p, "LIST T-0")
    pcmd(p, "DELE T-0")
    pcmd(p, "NOOP")
    pcmd(p, "QUIT")
    for case in ("DELE", "DELE 0", "DELE x", "DELE T+1", "DELE 1 2", "RSET x", "NOOP x", "QUIT x"):
        p = mine(ep)
        pcmd(p, case)
        p.cmd("QUIT")
    # RETR / TOP then QUIT: Seen flags through IMAP (the test messages are the last three)
    p = mine(ep)
    pcmd(p, "RETR T-2", True)
    pcmd(p, "TOP T-1 1", True)
    pcmd(p, "TOP T-0 0", True)
    p.cmd("QUIT")
    c = sel(ep, "INBOX", examine=True)
    c.log.clear()
    r = c.cmd(f'SEARCH SUBJECT "{SCRATCH} pop"')
    ids = [w for l in r if l.startswith("* SEARCH") for w in l.split()[2:]]
    for i in ids:
        c.cmd(f"FETCH {i} (FLAGS UID)")
    c.close()
    # DELE then QUIT removes the message for good (also from Deleted Items)
    p = mine(ep)
    t = p.total
    pcmd(p, "DELE T-0")
    p.cmd("QUIT")
    p = mine(ep)
    p.log.append(f"S: <maildrop shrank by {t - p.total}>")
    p.cmd("QUIT")
    d = sel(ep, "\"Deleted Items\"", examine=True)
    d.log.clear()
    d.cmd(f'SEARCH SUBJECT "{SCRATCH} pop 3"')
    d.close()


# ------------------------------------------------------------------------------------------------- running

def run(ep, names, show):
    results = {}
    for n in names:
        fn, kind, _ = SCENARIOS[n]
        LOGS.clear()
        try:
            fn(ep)
        except Exception as e:  # keep going; a crashed scenario shows in the diff
            LOGS.append([f"!! scenario crashed: {type(e).__name__}: {e}"])
        log = [l for part in LOGS for l in part]
        results[n] = normalise(log, ep)
        if show:
            print(f"==== {ep.label}: {n}")
            print("\n".join(results[n]))
    return results


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for side in "ab":
        ap.add_argument(f"--{side}", metavar="LABEL=HOST[:imap:imaps:pop:pops]")
        ap.add_argument(f"--{side}-user")
        ap.add_argument(f"--{side}-cred-file")
        ap.add_argument(f"--{side}-pass-env")
        ap.add_argument(f"--{side}-shared", help="a shared mailbox the user has FullAccess to (enables imap-shared-names)")
    ap.add_argument("--only", nargs="*", default=[])
    ap.add_argument("--list", action="store_true")
    ap.add_argument("--show", action="store_true")
    ap.add_argument("--keep", action="store_true")
    ap.add_argument("--out", help="write the full normalised transcripts to this directory")
    args = ap.parse_args()
    if args.list:
        for n, (fn, kind, _) in SCENARIOS.items():
            print(f"{n:28} {fn.__doc__ or ''}")
        return 0
    if not (args.a and args.b and args.a_user and args.b_user):
        ap.error("--a, --a-user, --b and --b-user are required")
    eps = []
    for side in "ab":
        ep = Endpoint(getattr(args, side), getattr(args, f"{side}_cred_file"), getattr(args, f"{side}_user"), getattr(args, f"{side}_pass_env"))
        ep.shared = getattr(args, f"{side}_shared")
        eps.append(ep)
    # Scenarios that make wrong login attempts on the lab only run when named.
    names = args.only or [n for n, (_, _, wrong) in SCENARIOS.items() if not wrong]
    unknown = [n for n in names if n not in SCENARIOS]
    if unknown:
        sys.exit(f"unknown scenarios: {unknown}")
    res = []
    for ep in eps:
        setup(ep)
        try:
            res.append(run(ep, names, args.show))
        finally:
            if not args.keep:
                teardown(ep)
    differing = 0
    for n in names:
        a, b = res[0][n], res[1][n]
        if a == b:
            print(f"SAME  {n} ({len(a)} lines)")
            continue
        differing += 1
        print(f"DIFF  {n}")
        for l in difflib.unified_diff(a, b, eps[0].label, eps[1].label, lineterm="", n=1):
            print("   " + l)
        if args.out:
            os.makedirs(args.out, exist_ok=True)
            for ep, r in zip(eps, res):
                with open(os.path.join(args.out, f"{n}.{ep.label}.txt"), "w", encoding="utf-8") as f:
                    f.write("\n".join(r[n]) + "\n")
    print(f"{len(names) - differing}/{len(names)} scenarios identical")
    return 1 if differing else 0


if __name__ == "__main__":
    sys.exit(main())
