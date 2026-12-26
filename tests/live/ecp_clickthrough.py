#!/usr/bin/env python3
"""Click through the whole ECP of a local exmail in headless Chromium and report what breaks.

usage: tests/live/ecp_clickthrough.py EXMAIL_BINARY OUT_DIR [--ecp DIR] [--owa DIR] [--only REGEX] [--jobs N] [--budget S] [--keep]

Builds a temporary organization (mailboxes, every kind of recipient, rules, connectors, devices, public folders,
retention tags) and runs ecp_clickthrough.js in parts, at most three at once, each against its own copy of the
organization, its own exmail on free ports and its own Chromium, as an administrator or as an ordinary user.
--ecp/--owa are the operator's copies of Exchange's ClientAccess folders. Passwords are random per run and are
written nowhere. One line per failure: part | page | action | what happened | the server's log line. OUT_DIR gets
<part>.log, <part>.exmail.log, <part>.json. Exit status 1 when there is a failure.
The environment variable ECP_ONLY (regex) limits the pages of crawl and the kinds of crud.
"""

import argparse, base64, http.cookiejar, imaplib, json, os, re, secrets, shutil, signal, smtplib, socket, sqlite3, ssl, subprocess, sys, tempfile, time, uuid
import urllib.error, urllib.parse, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
INSTALL = "/srv/exchange/exchange-install/V15/ClientAccess"
PORTS = ("https", "smtp", "submission", "imaps", "imap", "pop3", "pop3s")
# name, mode of ecp_clickthrough.js, who logs on, shard
PARTS = [
    ("flows", "flows", "admin", "0/1"),
    ("dialogs", "toggles", "admin", "0/2"),
    ("toggles", "toggles", "admin", "1/2"),
    ("crud-1", "crud", "admin", "0/2"),
    ("crud-2", "crud", "admin", "1/2"),
    ("edit-1", "edit", "admin", "0/4"),
    ("edit-2", "edit", "admin", "1/4"),
    ("edit-3", "edit", "admin", "2/4"),
    ("edit-4", "edit", "admin", "3/4"),
    ("mobile", "mobile", "admin", "0/1"),
    ("crawl-admin-1", "crawl", "admin", "0/3"),
    ("crawl-admin-2", "crawl", "admin", "1/3"),
    ("crawl-admin-3", "crawl", "admin", "2/3"),
    ("crawl-user", "crawl", "user", "0/1"),
    # "member": a user with the default role assignment policy only
    ("join", "join", "member", "0/1"),
    ("connect", "connect", "admin", "0/1"),
]

TLS = ssl.create_default_context()
TLS.check_hostname = False
TLS.verify_mode = ssl.CERT_NONE


def main():
    # so that `finally` stops the servers when the run is stopped
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    ap = argparse.ArgumentParser()
    ap.add_argument("binary")
    ap.add_argument("out")
    ap.add_argument("--ecp", default=INSTALL + "/ecp")
    ap.add_argument("--owa", default=INSTALL + "/Owa")
    ap.add_argument("--keep", action="store_true", help="keep the data of the parts (and so their logs' context)")
    ap.add_argument("--only", help="regex over the part names: " + ", ".join(p[0] for p in PARTS))
    ap.add_argument("--jobs", type=int, default=3, choices=(1, 2, 3))
    ap.add_argument("--budget", type=int, default=420, help="seconds a part may run")
    a = ap.parse_args()
    out = os.path.abspath(a.out)
    os.makedirs(out, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="ecp-clicks-", dir=out)
    exe = os.path.abspath(a.binary)
    clients = f'[ecp]\nclient_dir = "{os.path.abspath(a.ecp)}"\n[owa]\nclient_dir = "{os.path.abspath(a.owa)}"\n'
    pw = {u: "Zz9!" + secrets.token_urlsafe(12) for u in ("admin", "alice", "bob", "carol", "dave")}
    parts = [p for p in PARTS if not a.only or re.search(a.only, p[0])]

    def config(directory):
        """A config with ports that are free now."""
        os.makedirs(directory, exist_ok=True)
        socks = [socket.socket() for _ in PORTS]
        for s in socks:
            s.bind(("127.0.0.1", 0))
        ports = dict(zip(PORTS, (s.getsockname()[1] for s in socks)))
        for s in socks:
            s.close()
        cfg = directory + "/exmail.toml"
        with open(cfg, "w") as f:
            f.write(f'hostname = "mail.example.com"\ndomains = ["example.com"]\ndata_dir = "{directory}/data"\n[listen]\n')
            f.write("".join(f'{k} = "127.0.0.1:{v}"\n' for k, v in ports.items()) + clients)
        return cfg, ports

    def commands(cfg):
        def cmd(*args, stdin=None, check=True):
            r = subprocess.run([exe, "-c", cfg, *args], input=stdin or "", capture_output=True, text=True, timeout=300)
            if check and r.returncode:
                print(f"FAIL setup | cmdlet | {' '.join(args[:4])} | {r.stderr.strip()[:200]}", flush=True)
            return r.stdout

        return cmd

    started = time.time()
    failures, servers, running = 0, [], {}
    try:
        # one organization, copied for every part, so that each has its own data
        template = tmp + "/template"
        cmd = commands(config(template)[0])
        for u, p in pw.items():
            cmd("user", "add", f"{u}@example.com", "--name", u.capitalize(), stdin=p + "\n")
        populate(cmd)
        synced(cmd, template + "/data")
        waiting = list(parts)
        while waiting or running:
            while waiting and len(running) < a.jobs:
                name, mode, who, shard = waiting.pop(0)
                directory = f"{tmp}/{name}"
                cfg, ports = config(directory)
                shutil.copytree(template + "/data", directory + "/data")
                server_log = f"{out}/{name}.exmail.log"
                srv = subprocess.Popen([exe, "-c", cfg], stdout=open(server_log, "w"), stderr=subprocess.STDOUT)
                servers.append(srv)
                base = f"https://127.0.0.1:{ports['https']}"
                wait(base)
                if mode == "mobile":
                    # before the devices connect, so that they are quarantined (alice's is blocked by her policy instead)
                    commands(cfg)("Set-ActiveSyncOrganizationSettings", "-DefaultAccessLevel", "Quarantine")
                for u in ("alice", "bob"):
                    sync_device(base, u, pw[u])
                    if mode in ("mobile", "crud"):
                        # the model, so that the organization has a device class for the pickers
                        sync_device(base, u, pw[u], "Settings", DEVICE_INFORMATION)
                        # the device is known now, so this one leaves the discovery state
                        sync_device(base, u, pw[u])
                passwords = make_mailboxes(commands(cfg), ports["imaps"], ports["smtp"]) if mode == "connect" else {}
                user = {"admin": "admin", "user": "alice", "member": "bob"}[who]
                env = dict(os.environ, ECP_SERVER=f"127.0.0.1:{ports['https']}", ECP_OUT=out, ECP_EXMAIL=exe, ECP_CONFIG=cfg, ECP_LOG=server_log,
                           ECP_PART=name, ECP_WHO=who, ECP_SHARD=shard, ECP_BUDGET=str(a.budget),
                           ECP_COOKIES=json.dumps(logon(base, user, pw[user])), ECP_PASSWORDS=json.dumps(passwords))
                job = subprocess.Popen(["node", HERE + "/ecp_clickthrough.js", mode], env=env, stdout=open(f"{out}/{name}.log", "w"),
                                       stderr=subprocess.STDOUT, start_new_session=True)
                running[name] = (job, srv, time.time())
            time.sleep(0.5)
            for name, (job, srv, begun) in list(running.items()):
                late = time.time() - begun > a.budget + 120
                if job.poll() is None and not late:
                    continue
                if late and job.poll() is None:
                    stop_group(job)
                    print(f"FAIL {name} | part | run | did not end in {a.budget + 120} s", flush=True)
                    failures += 1
                del running[name]
                srv.terminate()
                with open(f"{out}/{name}.log") as f:
                    lines = f.read().splitlines()
                for line in lines:
                    if line.startswith(("FAIL ", "KNOWN ")):
                        print(line, flush=True)
                n = sum(line.startswith("FAIL ") for line in lines)
                failures += n
                if job.returncode and not n and not late:
                    failures += 1
                    print(f"FAIL {name} | part | run | exit {job.returncode}: {' / '.join(lines[-3:])[:300]}", flush=True)
                print(f"== {name}: {n} failures, {time.time() - begun:.0f} s", flush=True)
    finally:
        for job, _, _ in running.values():
            stop_group(job)
        for srv in servers:
            srv.terminate()
            try:
                srv.wait(5)
            except subprocess.TimeoutExpired:
                srv.kill()
        if not a.keep:
            shutil.rmtree(tmp, ignore_errors=True)
    print(f"{'FAIL' if failures else 'PASS'}: {failures} failures in {len(parts)} parts, {time.time() - started:.0f} s")
    sys.exit(1 if failures else 0)


def stop_group(job):
    """The driver and its Chromium (its own process group)."""
    try:
        os.killpg(job.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass


def make_mailboxes(cmd, imaps, smtp):
    """The mailboxes of the `connect` part, one message each; the users' passwords."""
    passwords = {}
    for alias, name in (("zzdora", "ZZ Dora"), ("zzemil", "ZZ Emil"), ("zzfrida", "ZZ Frida")):
        passwords[alias] = "Zz9!" + secrets.token_urlsafe(12)
        cmd("New-Mailbox", "-Name", name, "-UserPrincipalName", f"{alias}@example.com", "-Password", passwords[alias])
        with imaplib.IMAP4_SSL("127.0.0.1", imaps, ssl_context=TLS) as m:
            m.login(f"{alias}@example.com", passwords[alias])
            m.append("INBOX", None, None, b"Subject: kept\r\n\r\nx\r\n")
    cmd("New-Mailbox", "-Shared", "-Name", "ZZ Sales", "-PrimarySmtpAddress", "zzsales@example.com")
    cmd("New-Mailbox", "-Room", "-Name", "ZZ Attic", "-PrimarySmtpAddress", "zzattic@example.com")
    # the shared and the room mailbox get theirs by mail (they have no logon)
    with smtplib.SMTP("127.0.0.1", smtp, timeout=30) as m:
        for to in ("zzsales@example.com", "zzattic@example.com"):
            m.sendmail("partner@elsewhere.example", [to], b"Subject: kept\r\n\r\nx\r\n")
    return passwords


def populate(cmd):
    """One of each thing the pages list."""
    cmd("Add-RoleGroupMember", "Organization Management", "-Member", "admin@example.com")
    for u in ("admin", "alice", "bob", "carol", "dave"):
        cmd("Set-MailboxRegionalConfiguration", f"{u}@example.com", "-Language", "en-US", "-TimeZone", "Pacific Standard Time")
    cmd("New-Mailbox", "-Room", "-Name", "Board Room", "-Alias", "room1", "-PrimarySmtpAddress", "room1@example.com")
    cmd("New-Mailbox", "-Equipment", "-Name", "Projector", "-Alias", "proj1", "-PrimarySmtpAddress", "proj1@example.com")
    cmd("New-Mailbox", "-Shared", "-Name", "Help Desk", "-Alias", "help", "-PrimarySmtpAddress", "help@example.com")
    cmd("New-DistributionGroup", "-Name", "team", "-ManagedBy", "alice@example.com", "-Members", "alice@example.com")
    cmd("New-DistributionGroup", "-Name", "secgroup", "-Type", "Security", "-ManagedBy", "admin@example.com", "-Members", "bob@example.com")
    cmd("New-DistributionGroup", "-Name", "rooms", "-RoomList", "-Members", "room1@example.com")
    for name, rule in (("open club", "Open"), ("closed club", "Closed")):
        cmd("New-DistributionGroup", "-Name", name, "-ManagedBy", "admin@example.com", "-MemberJoinRestriction", rule, "-MemberDepartRestriction", rule)
    cmd("New-DynamicDistributionGroup", "-Name", "everyone", "-IncludedRecipients", "MailboxUsers")
    cmd("New-MailContact", "-Name", "Partner", "-ExternalEmailAddress", "partner@elsewhere.example")
    cmd("New-MailUser", "-Name", "Vendor", "-ExternalEmailAddress", "vendor@elsewhere.example", "-Password", "Zz9!" + secrets.token_urlsafe(12))
    cmd("New-TransportRule", "-Name", "tag external", "-FromScope", "NotInOrganization", "-PrependSubject", "[ext] ")
    cmd("New-JournalRule", "-Name", "journal all", "-JournalEmailAddress", "bob@example.com", "-Enabled", "$true")
    cmd("New-SendConnector", "-Name", "out", "-AddressSpaces", "*", "-Internet")
    cmd("New-ReceiveConnector", "-Name", "extra", "-Bindings", "127.0.0.1:2599", "-RemoteIPRanges", "10.0.0.0/8", "-Usage", "Custom")
    cmd("New-AcceptedDomain", "-Name", "second.example", "-DomainName", "second.example")
    cmd("New-RemoteDomain", "-Name", "remote", "-DomainName", "remote.example")
    cmd("New-RetentionPolicyTag", "-Name", "one year", "-Type", "Personal", "-AgeLimitForRetention", "365", "-RetentionAction", "DeleteAndAllowRecovery")
    cmd("New-RetentionPolicyTag", "-Name", "optional", "-Type", "Personal", "-AgeLimitForRetention", "30", "-RetentionAction", "PermanentlyDelete")
    cmd("New-RetentionPolicy", "-Name", "standard", "-RetentionPolicyTagLinks", "one year")
    cmd("Set-Mailbox", "alice@example.com", "-RetentionPolicy", "standard")
    # so that "Delivery Options" has something to show
    cmd("Set-Mailbox", "alice@example.com", "-MaxSendSize", "20MB", "-MaxReceiveSize", "25MB")
    cmd("Set-Mailbox", "alice@example.com", "-ForwardingAddress", "bob@example.com", "-DeliverToMailboxAndForward", "$true", "-RecipientLimits", "100")
    cmd("New-MobileDeviceMailboxPolicy", "-Name", "strict", "-PasswordEnabled", "$true")
    cmd("Set-CASMailbox", "alice@example.com", "-ActiveSyncMailboxPolicy", "strict")
    cmd("New-ActiveSyncDeviceAccessRule", "-QueryString", "TestPhone", "-Characteristic", "DeviceModel", "-AccessLevel", "Quarantine")
    cmd("New-RoleGroup", "-Name", "Helpers", "-Roles", "View-Only Recipients", "-Members", "carol@example.com")
    cmd("New-Mailbox", "-PublicFolder", "-Name", "pfmbx")
    cmd("New-PublicFolder", "-Name", "Announcements")
    cmd("New-PublicFolder", "-Name", "Mailed")
    cmd("Enable-MailPublicFolder", "-Identity", "\\Mailed")
    cmd("Enable-Mailbox", "bob@example.com", "-Archive")
    cmd("Add-PublicFolderClientPermission", "\\Announcements", "-User", "alice@example.com", "-AccessRights", "Editor")
    cmd("New-InboxRule", "-Mailbox", "alice@example.com", "-Name", "flag partner", "-From", "partner@elsewhere.example", "-MarkImportance", "High")
    cmd("New-ManagementRoleAssignment", "-Name", "alice-groups", "-Role", "MyDistributionGroups", "-User", "alice@example.com")


def synced(cmd, data):
    """A mailbox, a group and a contact as AD synchronisation leaves them: another unit and domain than the default one."""
    cmd("user", "add", "erin@example.com", "--name", "Erin Synced", stdin="Zz9!" + secrets.token_urlsafe(12) + "\n")
    cmd("New-DistributionGroup", "-Name", "Synced Team", "-Members", "erin@example.com")
    cmd("New-MailContact", "-Name", "Synced Contact", "-ExternalEmailAddress", "synced@elsewhere.example")
    dn = "OU=Sales,OU=ZZ,DC=ad,DC=corp,DC=test"
    db = sqlite3.connect(data + "/store.db")
    with db:
        for sql, name in (
            ("UPDATE account_all SET source = 'ad', ad_guid = ?, ad_dn = ? WHERE display_name = ?", "Erin Synced"),
            ("UPDATE dir_contact SET source = 'ad', ad_guid = ?, ad_dn = ? WHERE display_name = ?", "Synced Contact"),
        ):
            if db.execute(sql, (str(uuid.uuid4()), f"CN={name},{dn}", name)).rowcount != 1:
                print(f"FAIL setup | synced | {name} is not there", flush=True)
        if db.execute("UPDATE dir_group SET source = 'ad', ad_dn = ? WHERE name = ?", (f"CN=Synced Team,{dn}", "Synced Team")).rowcount != 1:
            print("FAIL setup | synced | the group is not there", flush=True)
    db.close()


def wait(base):
    # (a loaded machine can take a while)
    for _ in range(450):
        try:
            urllib.request.urlopen(base + "/owa/auth/logon.aspx", context=TLS, timeout=2)
            return
        except urllib.error.HTTPError:
            return
        except OSError:
            time.sleep(0.2)
    sys.exit("exmail did not come up")


def logon(base, user, password):
    jar = http.cookiejar.CookieJar()

    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *a):
            return None

    op = urllib.request.build_opener(NoRedirect, urllib.request.HTTPCookieProcessor(jar), urllib.request.HTTPSHandler(context=TLS))
    form = urllib.parse.urlencode(dict(username=f"{user}@example.com", password=password, flags="4", forcedownlevel="0", destination=base + "/ecp/"))
    try:
        op.open(base + "/owa/auth.owa", form.encode(), timeout=30)
    except urllib.error.HTTPError as e:
        if e.code != 302:
            raise
    try:
        op.open(base + "/ecp/", timeout=30)
    except urllib.error.HTTPError:
        pass
    return [dict(name=c.name, value=c.value) for c in jar]


# <Settings><DeviceInformation><Set><Model>ZZPhone</Model></Set></DeviceInformation></Settings>
DEVICE_INFORMATION = bytes.fromhex("03016a000012455648 5703".replace(" ", "")) + b"ZZPhone\0" + bytes([1, 1, 1, 1])


def sync_device(base, user, password, command="FolderSync", body=bytes.fromhex("03016a00000756520330000101")):
    """An ActiveSync request (by default a FolderSync, so the mailbox has a device)."""
    req = urllib.request.Request(f"{base}/Microsoft-Server-ActiveSync?Cmd={command}&User={user}@example.com&DeviceId=ZZCLICK{user}&DeviceType=SmartPhone", body)
    req.add_header("Authorization", "Basic " + base64.b64encode(f"{user}@example.com:{password}".encode()).decode())
    req.add_header("MS-ASProtocolVersion", "14.1")
    req.add_header("Content-Type", "application/vnd.ms-sync.wbxml")
    urllib.request.urlopen(req, context=TLS, timeout=30).read()


if __name__ == "__main__":
    main()
