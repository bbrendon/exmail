#!/usr/bin/env python3
"""Compare ActiveSync behaviour of the lab Exchange 2019 and exmail, request by request.

Every scenario sends the same request to both endpoints and compares a normalised view of the answer:
HTTP status, the response headers that matter (names only, the volatile ones are dropped) and the WBXML
document with sync keys, policy keys and server ids masked.  Differences are listed as DIFF; those that are
known and intentional (see KNOWN) are listed as KNOWN and do not fail the run.

Safety: only the two lab test accounts (reatest1@contoso.com and reatest2@contoso.com) are ever used, and
mail is only ever sent between them.  The lab passwords are read from analysis/raw/lab-credentials.txt
(address<TAB>password) inside this process and never printed.

    tests/e2e/.venv/bin/python tests/live/eas_compare.py \\
        --lab https://192.0.2.104 --exmail https://127.0.0.1:18443 [--only http,sync] [--send]

The lab delays error answers by about 20 s (EAS error tarpit), so scenarios run in parallel; each uses its
own device id (CMP<run>NNN) so that device state never leaks between scenarios; the lab refuses new devices
beyond 100 per user (status 177), so remove old ones with --cleanup-lab.  --exmail-password defaults to the value
of $EXMAIL_EAS_PASSWORD, then to Secret-1 (the password the local test instance is set up with).
"""
import argparse
import concurrent.futures as cf
import os
import sys
import threading
import time
import warnings

import requests

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from eas_wbxml import E, El, decode, encode  # noqa: E402

warnings.filterwarnings("ignore")
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
ALLOWED = ("reatest1@contoso.com", "reatest2@contoso.com")
PATH = "/Microsoft-Server-ActiveSync"
WBXML = "application/vnd.ms-sync.wbxml"
RUN = "%05d" % int(time.time() % 100000)
DEVICE_PREFIX = "CMP"  # every device id the script creates starts with this, so --cleanup-lab can remove them (as the user, through ECP)
# Response headers that vary per request or per front end and say nothing about the protocol.
NOISE = {
    "date", "content-length", "set-cookie", "request-id", "x-calculatedbetarget", "x-owa-version", "x-powered-by",
    "x-aspnet-version", "server", "x-diaginfo", "x-beserver", "x-feserver", "x-ms-backoffduration", "content-encoding",
    "vary", "connection", "keep-alive", "transfer-encoding", "x-ms-diagnostics", "x-ms-exchange-diagnostics",
    "x-ms-aserror", "x-olk-extensions", "x-transactionid", "x-ms-rp-hash", "strict-transport-security",
}
# Scenario -> reason, for differences that are understood and deliberately kept.
KNOWN = {
    "ver 2.5": "2.0/2.1/2.5 are served by Exchange; exmail starts at 12.0",
    "ver 2.0": "2.0/2.1/2.5 are served by Exchange; exmail starts at 12.0",
    "options 12.0": "MS-ASSeamlessUpgradeVersions follows the lab only for the exact string 12.0",
    "search": "GAL: the lab has FirstName/LastName from the directory, exmail accounts only have a display name",
    "settings": "the lab test account has an Oof schedule set (data); shapes are the same",
}


class Endpoint:
    def __init__(self, label, base, user, password):
        assert user in ALLOWED, "refusing to use any account but the test accounts"
        self.label, self.base, self.user, self.password = label, base.rstrip("/") + PATH, user, password
        self.s = requests.Session()
        self.s.verify = False

    def request(self, cmd, body=None, ver="14.1", device="DEV", dtype="iPhone", headers=None, query=None, raw=None,
                ctype=WBXML, method="POST", user=None, timeout=70):
        user = user or self.user
        assert user in ALLOWED
        h = {}
        if ver:
            h["MS-ASProtocolVersion"] = ver
        data = raw if raw is not None else (encode(body) if body is not None else None)
        if ctype and data is not None:
            h["Content-Type"] = ctype
        h.update(headers or {})
        if query is None:
            query = f"Cmd={cmd}&User={user}&DeviceId={device}&DeviceType={dtype}" if cmd else ""
        pw = self.password if user == self.user else self.other_password
        return self.s.request(method, self.base + ("?" + query if query else ""), data=data, headers=h,
                              auth=(user, pw), timeout=timeout)

    other_password = None


def lab_password(addr):
    # EAS_LAB_CREDENTIALS: credentials file outside this checkout (worktrees have no analysis/raw)
    with open(os.environ.get("EAS_LAB_CREDENTIALS") or os.path.join(ROOT, "analysis", "raw", "lab-credentials.txt"), encoding="utf-8") as f:
        for line in f:
            p = line.rstrip("\r\n").split("\t")
            if len(p) >= 2 and p[0].lower() == addr:
                return p[1]
    raise SystemExit("no lab credentials for " + addr)


# ------------------------------------------------------------------------------------------ normalisation

MASK = {"SyncKey", "PolicyKey", "ServerId", "CollectionId", "Id", "SrcMsgId", "DstMsgId", "SrcFldId", "DstFldId", "Limit", "Count", "Estimate", "RequestId",
        "CalId", "LongId"}
# Folders both servers have; a hierarchy answer is reduced to (name, type) of these (the lab mailbox holds more).
DEFAULT_FOLDERS = {"Inbox", "Drafts", "Sent Items", "Deleted Items", "Outbox", "Calendar", "Contacts", "Tasks", "Notes", "Journal", "Junk Email", "RecipientInfo"}


def norm_doc(el, keep=()):
    """One-line rendering of a WBXML document; ids and keys are masked, values of other elements are kept."""
    name = el.tag
    kids = [c for c in el.children if isinstance(c, El)]
    if name == "Changes" and any(k.tag == "Add" for k in kids):
        keep_adds = sorted((a.get("DisplayName"), a.get("Type")) for a in kids if a.tag == "Add" and a.get("DisplayName") in DEFAULT_FOLDERS)
        return f"<Changes>{keep_adds}</Changes>"
    t = el.text
    if isinstance(t, bytes):
        t = f"<{len(t)} bytes>"
    if not kids:
        if t in (None, ""):
            return f"<{name}/>"
        if name in MASK and name not in keep:
            return f"<{name}>#</{name}>"
        return f"<{name}>{str(t).replace(chr(10), ' ').replace(chr(13), '')}</{name}>"
    return f"<{name}>" + "".join(norm_doc(c, keep) for c in kids) + f"</{name}>"


def view(r, strip=(), keep=()):
    heads = sorted(k.lower() for k in r.headers if k.lower() not in NOISE and k.lower() not in strip)
    s = f"{r.status_code} {heads}"
    ct = r.headers.get("Content-Type", "")
    if r.content and WBXML in ct:
        try:
            s += " " + norm_doc(decode(r.content), keep)
        except Exception as e:  # noqa: BLE001
            s += f" undecodable({e})"
    # Bodies of bare HTTP errors (IIS error pages) are not compared.
    return s


# ------------------------------------------------------------------------------------------ scenarios

SCENARIOS = []  # (group, name, fn(ep, device) -> str)


def scenario(group, name, **opts):
    def deco(fn):
        SCENARIOS.append((group, name, fn, opts))
        return fn
    return deco


def fs(key="0"):
    return E("FolderHierarchy:FolderSync", E("SyncKey", key))


def folder_ids(ep, device, ver="14.1"):
    r = ep.request("FolderSync", fs(), ver=ver, device=device)
    d = decode(r.content)
    return {a.get("DisplayName"): a.get("ServerId") for a in d.find("Changes").find_all("Add")}


def sync_body(key, cid, *extra, wait=None, hbi=None, win=None):
    c = E("AirSync:Collection", E("SyncKey", key), E("CollectionId", cid), *extra)
    return E("AirSync:Sync", E("Collections", c),
             E("Wait", str(wait)) if wait is not None else None,
             E("HeartbeatInterval", str(hbi)) if hbi is not None else None,
             E("WindowSize", str(win)) if win is not None else None)


def simple(group, name, cmd="FolderSync", body=fs, own_device=False, **kw):
    """A request that needs no folder ids."""
    @scenario(group, name, shared=not own_device)
    def run(ep, device):
        b = body() if callable(body) else body
        return view(ep.request(cmd, b, device=device, **kw))
    return run


# --- HTTP layer
for v in ["14.1", "12.1", "12.0", "14.0", "16.0", "16.1", "2.5", "2.0", "1.0", "15.0", "16.2", "abc", "14", "14.1 "]:
    # A device keeps one protocol version for good: every version gets a device of its own.
    simple("http", f"ver {v}", ver=v, own_device=True)
simple("http", "no version", ver=None)
simple("http", "unknown cmd", cmd="Frobnicate")
for legacy in ["GetHierarchy", "CreateCollection", "DeleteCollection", "MoveCollection", "Notify"]:
    simple("http", f"cmd {legacy}", cmd=legacy)
simple("http", "cmd Find", cmd="Find", body=lambda: E("Find:Find"))
simple("http", "cmd ValidateCert", cmd="ValidateCert", body=lambda: E("ValidateCert:ValidateCert"))
simple("http", "no deviceid", query="Cmd=FolderSync&User=reatest1@contoso.com&DeviceType=iPhone")
simple("http", "no deviceid sync", cmd="Sync", query="Cmd=Sync&User=reatest1@contoso.com&DeviceType=iPhone", body=lambda: sync_body("0", "1"))
simple("http", "device id with dash", query="Cmd=FolderSync&DeviceId=a-b&DeviceType=iPhone")
simple("http", "device id 33 chars", query="Cmd=FolderSync&DeviceId=" + "A" * 33 + "&DeviceType=iPhone")
simple("http", "no devicetype", query="Cmd=FolderSync&DeviceId=ABC123")
simple("http", "devicetype with dash", query="Cmd=FolderSync&DeviceId=ABC123&DeviceType=a-b")
simple("http", "12.1 no deviceid", ver="12.1", query="Cmd=FolderSync&DeviceType=iPhone")
simple("http", "no content type", ctype=None, raw=encode(fs()))
simple("http", "text/xml", ctype="text/xml", raw=b"<a/>")
simple("http", "garbage wbxml foldersync", raw=bytes([3, 1, 0x6A, 0, 0x45, 0xFF]))
simple("http", "garbage wbxml sync", cmd="Sync", raw=bytes([3, 1, 0x6A, 0, 0x45, 0xFF]))
simple("http", "garbage wbxml 12.1", cmd="Sync", ver="12.1", raw=bytes([3, 1, 0x6A, 0, 0x45, 0xFF]))
for cmd in ["FolderSync", "FolderCreate", "FolderDelete", "FolderUpdate", "Sync", "GetItemEstimate", "Ping", "Provision",
            "Settings", "Search", "ItemOperations", "MoveItems", "MeetingResponse", "ResolveRecipients", "SendMail",
            "SmartReply", "SmartForward"]:
    simple("http", f"empty body {cmd.lower()}", cmd=cmd, body=None, ctype=None)
for cmd, root in [("Provision", "Provision:Provision"), ("Settings", "Settings:Settings"), ("Ping", "Ping:Ping"),
                  ("Sync", "AirSync:Sync"), ("GetItemEstimate", "GetItemEstimate:GetItemEstimate"),
                  ("ItemOperations", "ItemOperations:ItemOperations"), ("MoveItems", "Move:MoveItems"),
                  ("ResolveRecipients", "ResolveRecipients:ResolveRecipients"), ("MeetingResponse", "MeetingResponse:MeetingResponse"),
                  ("Search", "Search:Search"), ("FolderCreate", "FolderHierarchy:FolderCreate")]:
    simple("http", f"wrong root {cmd}", cmd=cmd, body=lambda: E("FolderHierarchy:FolderSync", E("SyncKey", "0")))
    simple("http", f"bare root {cmd}", cmd=cmd, body=lambda root=root: E(root))


@scenario("http", "get method")
def _(ep, device):
    return view(ep.request("FolderSync", method="GET", device=device))


@scenario("http", "options")
def _(ep, device):
    return view(ep.request(None, ver=None, method="OPTIONS", query=""), strip=())


@scenario("http", "options 12.0")
def _(ep, device):
    return view(ep.request(None, ver="12.0", method="OPTIONS", query=""))


@scenario("http", "headers of a successful hierarchy sync")
def _(ep, device):
    r1 = ep.request("FolderSync", fs(), device=device)
    k = decode(r1.content).get("SyncKey")
    r2 = ep.request("FolderSync", fs(k), device=device)
    return view(r1) + " || " + view(r2)


# --- policy
for ver in ["14.1", "12.1", "14.0", "16.1"]:
    for key in ["0", "12345"]:
        simple("policy", f"fs {ver} policy key {key}", ver=ver, headers={"X-MS-PolicyKey": key})
simple("policy", "policy key not a number", headers={"X-MS-PolicyKey": "abc"})
for cmd, body in [("Sync", lambda: sync_body("0", "1")), ("GetItemEstimate", lambda: E("GetItemEstimate:GetItemEstimate")),
                  ("Settings", lambda: E("Settings:Settings")), ("Search", lambda: E("Search:Search")),
                  ("ItemOperations", lambda: E("ItemOperations:ItemOperations")), ("MoveItems", lambda: E("Move:MoveItems")),
                  ("SendMail", lambda: E("ComposeMail:SendMail")), ("ResolveRecipients", lambda: E("ResolveRecipients:ResolveRecipients")),
                  ("FolderCreate", lambda: E("FolderHierarchy:FolderCreate")), ("Ping", lambda: E("Ping:Ping")),
                  ("Provision", lambda: E("Provision:Provision"))]:
    simple("policy", f"{cmd} with a policy key the device never got", cmd=cmd, body=body, headers={"X-MS-PolicyKey": "999"})


def provision_phase1(ep, device, ver="14.1"):
    body = E("Provision:Provision",
             E("Settings:DeviceInformation", E("Settings:Set", E("Settings:Model", "EASCMP"), E("Settings:OS", "TestOS"))),
             E("Provision:Policies", E("Provision:Policy", E("Provision:PolicyType", "MS-EAS-Provisioning-WBXML"))))
    return ep.request("Provision", body, device=device, ver=ver)


def provision_ack(ep, device, key, ver="14.1"):
    body = E("Provision:Provision", E("Provision:Policies", E("Provision:Policy", E("Provision:PolicyType", "MS-EAS-Provisioning-WBXML"),
                                                                  E("Provision:PolicyKey", key), E("Provision:Status", "1"))))
    return ep.request("Provision", body, device=device, ver=ver)


@scenario("policy", "provision handshake then keys")
def _(ep, device):
    out = []
    r1 = provision_phase1(ep, device)
    out.append(view(r1))
    d = decode(r1.content)
    wait_key = d.find("Policies").find("Policy").get("PolicyKey")
    bad = provision_ack(ep, device, "1")
    out.append("badack " + view(bad))
    ok = provision_ack(ep, device, wait_key)
    out.append("ack " + view(ok))
    final = decode(ok.content).find("Policies").find("Policy").get("PolicyKey")
    out.append("final-ok " + view(ep.request("FolderSync", fs(), device=device, headers={"X-MS-PolicyKey": final})))
    out.append("final-wrong " + view(ep.request("FolderSync", fs(), device=device, headers={"X-MS-PolicyKey": "7"})))
    out.append("final-none " + view(ep.request("FolderSync", fs(), device=device)))
    out.append("final-12.1-wrong " + view(ep.request("FolderSync", fs(), device=device, ver="12.1", headers={"X-MS-PolicyKey": "7"})))
    out.append("ack-again " + view(provision_ack(ep, device, wait_key)))
    return "\n      ".join(out)


@scenario("policy", "provision variants")
def _(ep, device):
    out = []
    out.append("12.1 phase1 " + view(provision_phase1(ep, device + "A", ver="12.1")))
    out.append("14.1 no devinfo " + view(ep.request("Provision", E("Provision:Provision", E("Provision:Policies", E("Provision:Policy", E("Provision:PolicyType", "MS-EAS-Provisioning-WBXML")))), device=device + "B")))
    out.append("unknown type " + view(ep.request("Provision", E("Provision:Provision", E("Settings:DeviceInformation", E("Settings:Set", E("Settings:Model", "x"))), E("Provision:Policies", E("Provision:Policy", E("Provision:PolicyType", "Nope")))), device=device + "C")))
    out.append("no policies " + view(ep.request("Provision", E("Provision:Provision", E("Settings:DeviceInformation", E("Settings:Set", E("Settings:Model", "x")))), device=device + "D")))
    return "\n      ".join(out)


# --- FolderSync
@scenario("folders", "foldersync keys")
def _(ep, device):
    out = []
    r = ep.request("FolderSync", fs(), device=device)
    d = decode(r.content)
    k = d.get("SyncKey")
    types = sorted((a.get("DisplayName"), a.get("Type")) for a in d.find("Changes").find_all("Add"))
    out.append("default types " + str([t for t in types if t[0] in ("Inbox", "Drafts", "Sent Items", "Deleted Items", "Outbox", "Calendar", "Contacts", "Tasks", "Notes", "Journal", "Junk Email", "RecipientInfo")]))
    out.append("again " + view(ep.request("FolderSync", fs(k), device=device)))
    out.append("bad key " + view(ep.request("FolderSync", fs("99999"), device=device)))
    out.append("abc key " + view(ep.request("FolderSync", fs("abc"), device=device)))
    out.append("no key " + view(ep.request("FolderSync", E("FolderHierarchy:FolderSync"), device=device)))
    out.append("12.1 " + view(ep.request("FolderSync", fs(), device=device + "X", ver="12.1")))
    return "\n      ".join(out)


@scenario("folders", "foldercreate update delete", serial=True)  # changes the hierarchy of the mailbox: Sync of other devices answers 12
def _(ep, device):
    out = []
    r = ep.request("FolderSync", fs(), device=device)
    k = decode(r.content).get("SyncKey")
    name = "EASCMP" + RUN
    cr = ep.request("FolderCreate", E("FolderHierarchy:FolderCreate", E("SyncKey", k), E("ParentId", "0"), E("DisplayName", name), E("Type", "12")), device=device)
    out.append("create " + view(cr))
    d = decode(cr.content)
    sid, k2 = d.get("ServerId"), d.get("SyncKey")
    up = ep.request("FolderUpdate", E("FolderHierarchy:FolderUpdate", E("SyncKey", k2), E("ServerId", sid), E("ParentId", "0"), E("DisplayName", name + "b")), device=device)
    out.append("update " + view(up))
    k3 = decode(up.content).get("SyncKey")
    out.append("update stale key " + view(ep.request("FolderUpdate", E("FolderHierarchy:FolderUpdate", E("SyncKey", k2), E("ServerId", sid), E("ParentId", "0"), E("DisplayName", name + "c")), device=device)))
    out.append("delete unknown " + view(ep.request("FolderDelete", E("FolderHierarchy:FolderDelete", E("SyncKey", k3), E("ServerId", "999999")), device=device)))
    dl = ep.request("FolderDelete", E("FolderHierarchy:FolderDelete", E("SyncKey", k3), E("ServerId", sid)), device=device)
    out.append("delete " + view(dl))
    ids = folder_ids(ep, device + "2")
    out.append("delete default folder " + view(ep.request("FolderDelete", E("FolderHierarchy:FolderDelete", E("SyncKey", decode(ep.request("FolderSync", fs(), device=device + "3").content).get("SyncKey")), E("ServerId", ids["Inbox"])), device=device + "3")))
    return "\n      ".join(out)


# --- Sync
def with_ids(fn):
    def run(ep, device):
        ids = folder_ids(ep, device)
        return fn(ep, device, ids)
    return run


def sync_scenario(name, fn, group="sync"):
    scenario(group, name)(with_ids(fn))


def s_keys(ep, device, ids):
    out = []
    inbox = ids["Inbox"]
    r = ep.request("Sync", sync_body("0", inbox), device=device)
    out.append("key0 " + view(r))
    k = decode(r.content).find("Collections").find("Collection").get("SyncKey")
    r2 = ep.request("Sync", sync_body(k, inbox), device=device)
    out.append("key1 " + view(r2))
    k2 = decode(r2.content).find("Collections").find("Collection").get("SyncKey")
    out.append("replay old key " + view(ep.request("Sync", sync_body(k, inbox), device=device)))
    out.append("bad key " + view(ep.request("Sync", sync_body("99999", inbox), device=device)))
    out.append("abc key " + view(ep.request("Sync", sync_body("abc", inbox), device=device)))
    out.append("guid key " + view(ep.request("Sync", sync_body("{abc}5", inbox), device=device)))
    out.append("bad collection " + view(ep.request("Sync", sync_body("0", "999999"), device=device)))
    out.append("commands on key0 " + view(ep.request("Sync", sync_body("0", inbox, E("Commands", E("Delete", E("ServerId", inbox + ":1")))), device=device)))
    out.append("keys differ " + str(k != k2 and k.isdigit() and k2.isdigit()))
    return "\n      ".join(out)


sync_scenario("keys and statuses", s_keys)


def s_validator(ep, device, ids):
    out = []
    inbox = ids["Inbox"]
    S = lambda *c: E("AirSync:Sync", *c)  # noqa: E731
    col = lambda *c: E("AirSync:Collection", *c)  # noqa: E731
    cases = {
        "no collections": S(),
        "empty collections": S(E("Collections")),
        "collection without id": S(E("Collections", col(E("SyncKey", "0")))),
        "collection without key": S(E("Collections", col(E("CollectionId", inbox)))),
        "duplicate collection": S(E("Collections", col(E("SyncKey", "0"), E("CollectionId", inbox)), col(E("SyncKey", "0"), E("CollectionId", inbox)))),
        "wait abc": sync_body("0", inbox, wait="abc"),
        "wait and hbi": sync_body("0", inbox, wait=1, hbi=60),
        "wait 0": sync_body("0", inbox, wait=0),
        "wait 60": sync_body("0", inbox, wait=60),
        "hbi 59": sync_body("0", inbox, hbi=59),
        "hbi 3541": sync_body("0", inbox, hbi=3541),
        "window 0": sync_body("0", inbox, win=0),
        "window abc": sync_body("0", inbox, win="abc"),
        "partial only": S(E("Partial")),
        "unknown child": S(E("Collections", col(E("SyncKey", "0"), E("CollectionId", inbox))), E("Bogus")),
        "collection children out of order": S(E("Collections", col(E("CollectionId", inbox), E("SyncKey", "0")))),
        "options before getchanges": S(E("Collections", col(E("SyncKey", "0"), E("CollectionId", inbox), E("Options", E("FilterType", "0")), E("GetChanges", "1")))),
    }
    for k, b in cases.items():
        out.append(f"{k}: " + view(ep.request("Sync", b, device=device)))
    out.append("wait on 12.1: " + view(ep.request("Sync", sync_body("0", inbox, wait=1), device=device, ver="12.1")))
    out.append("wait on 12.0: " + view(ep.request("Sync", sync_body("0", inbox, wait=1), device=device, ver="12.0")))
    return "\n      ".join(out)


sync_scenario("request validator", s_validator)


def s_special(ep, device, ids):
    out = []
    for name in ["Drafts", "Calendar", "Contacts", "Tasks", "Notes", "Junk Email"]:
        if name in ids:
            out.append(f"{name} 14.1: " + view(ep.request("Sync", sync_body("0", ids[name]), device=device)))
    out.append("Drafts 16.0: " + view(ep.request("Sync", sync_body("0", ids["Drafts"]), device=device, ver="16.0")))
    out.append("RI: " + view(ep.request("Sync", sync_body("0", "RI"), device=device)))
    out.append("RI 12.1: " + view(ep.request("Sync", sync_body("0", "RI"), device=device, ver="12.1")))
    out.append("class on 12.0: " + view(ep.request("Sync", E("AirSync:Sync", E("Collections", E("AirSync:Collection", E("Class", "Email"), E("SyncKey", "0"), E("CollectionId", ids["Inbox"])))), device=device, ver="12.0")))
    out.append("2 collections 12.0: " + view(ep.request("Sync", E("AirSync:Sync", E("Collections", E("AirSync:Collection", E("SyncKey", "0"), E("CollectionId", ids["Inbox"])), E("AirSync:Collection", E("SyncKey", "0"), E("CollectionId", ids["Sent Items"])))), device=device, ver="12.0")))
    return "\n      ".join(out)


sync_scenario("special folders", s_special)


def s_null_sync(ep, device, ids):
    out = []
    inbox = ids["Inbox"]
    k = decode(ep.request("Sync", sync_body("0", inbox), device=device).content).find("Collections").find("Collection").get("SyncKey")
    r = ep.request("Sync", sync_body(k, inbox), device=device)
    out.append("no changes, no options (empty answer) " + view(r) + f" bytes={len(r.content)}")
    r = ep.request("Sync", sync_body(k, inbox, E("Options", E("FilterType", "0"))), device=device)
    out.append("no changes, options (first time) " + view(r))
    r = ep.request("Sync", sync_body(k, inbox, E("GetChanges", "0")), device=device)
    out.append("old key replay " + view(r))
    return "\n      ".join(out)


sync_scenario("null sync", s_null_sync)


@scenario("sync", "sync on a device that never synchronised folders")
def _(ep, device):
    return view(ep.request("Sync", sync_body("0", "5"), device=device)) + " || " + view(ep.request("Sync", sync_body("0", "5"), device=device + "x", ver="12.1"))


def s_empty_sync(ep, device, ids):
    out = []
    r = ep.request("Sync", sync_body("0", ids["Inbox"]), device=device)
    out.append("first " + view(r))
    out.append("empty body repeats the request " + view(ep.request("Sync", None, device=device, ctype=None)))
    return "\n      ".join(out)


sync_scenario("empty sync body", s_empty_sync)


def s_gie(ep, device, ids):
    out = []
    inbox = ids["Inbox"]

    def gie(key, cid, *extra):
        return E("GetItemEstimate:GetItemEstimate", E("Collections", E("Collection", E("AirSync:SyncKey", key), E("GetItemEstimate:CollectionId", cid), *extra)))
    k = decode(ep.request("Sync", sync_body("0", inbox), device=device).content).find("Collections").find("Collection").get("SyncKey")
    out.append("valid " + view(ep.request("GetItemEstimate", gie(k, inbox), device=device), keep=("Estimate",)))
    out.append("key 0 " + view(ep.request("GetItemEstimate", gie("0", inbox), device=device)))
    out.append("key abc " + view(ep.request("GetItemEstimate", gie("abc", inbox), device=device)))
    out.append("bad key " + view(ep.request("GetItemEstimate", gie("12345", inbox), device=device)))
    out.append("bad collection " + view(ep.request("GetItemEstimate", gie("12345", "999999"), device=device)))
    out.append("drafts " + view(ep.request("GetItemEstimate", gie("12345", ids["Drafts"]), device=device)))
    out.append("no collections " + view(ep.request("GetItemEstimate", E("GetItemEstimate:GetItemEstimate"), device=device)))
    out.append("empty collections " + view(ep.request("GetItemEstimate", E("GetItemEstimate:GetItemEstimate", E("Collections")), device=device)))
    out.append("12.1 " + view(ep.request("GetItemEstimate", gie(k, inbox), device=device, ver="12.1")))
    return "\n      ".join(out)


sync_scenario("getitemestimate", s_gie)


def s_ping(ep, device, ids):
    out = []
    inbox = ids["Inbox"]
    F = lambda fid, cls="Email": E("Ping:Folder", E("Id", fid), E("Class", cls) if cls else None)  # noqa: E731
    P = lambda *c: E("Ping:Ping", *c)  # noqa: E731
    cases = {
        "hbi 59": P(E("HeartbeatInterval", "59"), E("Folders", F(inbox))),
        "hbi 3541": P(E("HeartbeatInterval", "3541"), E("Folders", F(inbox))),
        "hbi 0": P(E("HeartbeatInterval", "0"), E("Folders", F(inbox))),
        "hbi -1": P(E("HeartbeatInterval", "-1"), E("Folders", F(inbox))),
        "hbi abc": P(E("HeartbeatInterval", "abc"), E("Folders", F(inbox))),
        "empty folders": P(E("HeartbeatInterval", "60"), E("Folders")),
        "unknown folder": P(E("HeartbeatInterval", "60"), E("Folders", F("999999"))),
        "missing class": P(E("HeartbeatInterval", "60"), E("Folders", F(inbox, None))),
        "duplicate id": P(E("HeartbeatInterval", "60"), E("Folders", F(inbox), F(inbox))),
        "wrong child": P(E("Folders", E("Bogus"))),
        "no children": P(),
        "foreign child": P(E("AirSync:Wait", "1")),
    }
    for k, b in cases.items():
        out.append(f"{k}: " + view(ep.request("Ping", b, device=device)))
    out.append("empty ping, nothing saved: " + view(ep.request("Ping", None, device=device + "N", ctype=None)))
    return "\n      ".join(out)


sync_scenario("ping parsing", s_ping)


# --- Settings / others
@scenario("misc", "settings")
def _(ep, device):
    out = []
    out.append("userinfo " + view(ep.request("Settings", E("Settings:Settings", E("UserInformation", E("Get"))), device=device), keep=("SmtpAddress", "PrimarySmtpAddress")))
    out.append("oof get " + view(ep.request("Settings", E("Settings:Settings", E("Oof", E("Get", E("BodyType", "TEXT")))), device=device), keep=("OofState",)))
    out.append("devinfo " + view(ep.request("Settings", E("Settings:Settings", E("DeviceInformation", E("Set", E("Model", "m")))), device=device)))
    out.append("devpass " + view(ep.request("Settings", E("Settings:Settings", E("DevicePassword", E("Set", E("Password", "x")))), device=device)))
    out.append("rights " + view(ep.request("Settings", E("Settings:Settings", E("RightsManagementInformation", E("Get"))), device=device)))
    out.append("oof without get/set " + view(ep.request("Settings", E("Settings:Settings", E("Oof")), device=device)))
    return "\n      ".join(out)


@scenario("misc", "resolverecipients")
def _(ep, device):
    out = []
    RR = lambda *to: E("ResolveRecipients:ResolveRecipients", *[E("To", t) for t in to])  # noqa: E731
    out.append("self " + view(ep.request("ResolveRecipients", RR(ep.user), device=device), keep=("EmailAddress", "Status")))
    out.append("unknown " + view(ep.request("ResolveRecipients", RR("nobody-here@contoso.com"), device=device)))
    out.append("empty " + view(ep.request("ResolveRecipients", RR(), device=device)))
    return "\n      ".join(out)


@scenario("misc", "search")
def _(ep, device):
    def S(name, q, opts=None):
        return E("Search:Search", E("Store", E("Name", name), E("Query", q), E("Options", *(opts or []))))
    out = []
    keep = ("Range", "Total", "EmailAddress", "DisplayName", "Alias")
    for label, name, q, opts in [("gal", "GAL", "reatest", [E("Range", "0-9")]), ("gal no range", "GAL", "reatest", []),
                                 ("gal none", "GAL", "zzzznone", [E("Range", "0-9")]), ("gal empty query", "GAL", "", [E("Range", "0-9")]),
                                 ("gal bad range", "GAL", "reatest", [E("Range", "abc")]), ("gal first only", "GAL", "reatest", [E("Range", "0-0")]),
                                 ("unknown store", "Foo", "x", [E("Range", "0-9")])]:
        out.append(f"{label}: " + view(ep.request("Search", S(name, q, opts), device=device), keep=keep))
    return "\n      ".join(out)


@scenario("misc", "moveitems validation")
def _(ep, device):
    ids = folder_ids(ep, device)
    M = lambda s, f, d: E("Move:MoveItems", E("Move", E("SrcMsgId", s), E("SrcFldId", f), E("DstFldId", d)))  # noqa: E731
    out = []
    out.append("unknown src " + view(ep.request("MoveItems", M(ids["Inbox"] + ":999", ids["Inbox"], ids["Sent Items"]), device=device)))
    out.append("unknown dst " + view(ep.request("MoveItems", M(ids["Inbox"] + ":999", ids["Inbox"], "999999"), device=device)))
    out.append("same folder " + view(ep.request("MoveItems", M(ids["Inbox"] + ":999", ids["Inbox"], ids["Inbox"]), device=device)))
    out.append("no moves " + view(ep.request("MoveItems", E("Move:MoveItems"), device=device)))
    return "\n      ".join(out)


@scenario("misc", "itemoperations validation")
def _(ep, device):
    ids = folder_ids(ep, device)
    out = []
    fetch = E("ItemOperations:ItemOperations", E("Fetch", E("Store", "Mailbox"), E("AirSync:CollectionId", ids["Inbox"]), E("AirSync:ServerId", ids["Inbox"] + ":999")))
    out.append("fetch unknown " + view(ep.request("ItemOperations", fetch, device=device)))
    out.append("empty " + view(ep.request("ItemOperations", E("ItemOperations:ItemOperations"), device=device)))
    return "\n      ".join(out)


@scenario("misc", "search validation")
def _(ep, device):
    q = E("Search:Search", E("Store", E("Name", "Mailbox"), E("Query", E("And", E("AirSync:Class", "Email"), E("AirSync:CollectionId", "1"), E("FreeText", "x"))), E("Options", E("Range", "0-4"))))
    return view(ep.request("Search", q, device=device))


@scenario("misc", "meetingresponse validation")
def _(ep, device):
    ids = folder_ids(ep, device)
    q = E("MeetingResponse:MeetingResponse", E("Request", E("UserResponse", "1"), E("CollectionId", ids["Inbox"]), E("RequestId", ids["Inbox"] + ":999")))
    return view(ep.request("MeetingResponse", q, device=device))


@scenario("misc", "sendmail validation")
def _(ep, device):
    out = []
    out.append("no mime " + view(ep.request("SendMail", E("ComposeMail:SendMail", E("ClientId", "c" + RUN), E("SaveInSentItems"), E("Mime", "")), device=device)))
    out.append("garbage mime " + view(ep.request("SendMail", E("ComposeMail:SendMail", E("ClientId", "d" + RUN), E("SaveInSentItems"), E("Mime", b"not a message")), device=device)))
    out.append("no recipient " + view(ep.request("SendMail", E("ComposeMail:SendMail", E("ClientId", "e" + RUN), E("SaveInSentItems"), E("Mime", b"From: reatest1@contoso.com\r\nSubject: x\r\n\r\nbody\r\n")), device=device)))
    out.append("raw mime no recipient " + view(ep.request("SendMail", raw=b"From: reatest1@contoso.com\r\nSubject: x\r\n\r\nbody\r\n", ctype="message/rfc822", device=device, query=f"Cmd=SendMail&User={ep.user}&DeviceId={device}&DeviceType=iPhone&SaveInSent=T")))
    return "\n      ".join(out)


# --- meetings: MeetingRequest element and MeetingResponse (reatest2 invites reatest1 through EWS; needs requests_ntlm)

_EWS_SESSIONS = {}


def _ews(ep, user, body):
    """One EWS call as a test account: NTLM against the lab, Basic against exmail."""
    assert user in ALLOWED
    ns = ('xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" '
          'xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"')
    env = (f'<?xml version="1.0" encoding="utf-8"?><s:Envelope {ns}><s:Header><t:RequestServerVersion Version="Exchange2013_SP1"/></s:Header>'
           f'<s:Body>{body}</s:Body></s:Envelope>')
    url = ep.base.replace(PATH, "/EWS/Exchange.asmx")
    if ep.label == "lab":
        from requests_ntlm import HttpNtlmAuth
        auth = HttpNtlmAuth(user, ep.password if user == ep.user else ep.other_password)
    else:
        auth = (user, ep.password if user == ep.user else ep.other_password)
    # One keep-alive session per thread and user: a new connection (and NTLM handshake) for every call overloads the lab
    # (connect timeouts after a few hundred calls).
    key = (threading.get_ident(), url, user)
    sess = _EWS_SESSIONS.get(key)
    if sess is None:
        sess = _EWS_SESSIONS[key] = requests.Session()
        sess.verify = False
    for attempt in range(3):
        try:
            r = sess.post(url, data=env.encode(), headers={"Content-Type": "text/xml; charset=utf-8"}, auth=auth, timeout=90)
            return r.text
        except requests.exceptions.ConnectionError:
            if attempt == 2:
                raise
            sess.close()
            time.sleep(5)


def _invite(ep, token, series=False):
    rec = tz = ""
    start, end = "2027-12-01T10:00:00Z", "2027-12-01T11:00:00Z"
    if series:
        rec = ('<t:Recurrence><t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday Wednesday</t:DaysOfWeek></t:WeeklyRecurrence>'
               '<t:NumberedRecurrence><t:StartDate>2027-11-29</t:StartDate><t:NumberOfOccurrences>6</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence>')
        tz = '<t:StartTimeZone Id="W. Europe Standard Time"/><t:EndTimeZone Id="W. Europe Standard Time"/>'
        start, end = "2027-11-29T09:00:00", "2027-11-29T10:00:00"
    x = _ews(ep, "reatest2@contoso.com", f'''<m:CreateItem SendMeetingInvitations="SendOnlyToAll"><m:Items><t:CalendarItem><t:Subject>{token}</t:Subject>
        <t:Body BodyType="Text">agenda</t:Body><t:Start>{start}</t:Start><t:End>{end}</t:End><t:Location>Room 1</t:Location>{rec}
        <t:RequiredAttendees><t:Attendee><t:Mailbox><t:EmailAddress>reatest1@contoso.com</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees>{tz}
        </t:CalendarItem></m:Items></m:CreateItem>''')
    assert 'ResponseClass="Success"' in x, x[:300]


def _folder_adds(ep, device, cid, token, ver, user=None, wait=60):
    """Items of a collection whose subject contains token (polls up to `wait` seconds for the first)."""
    kw = {"user": user} if user else {}
    r = ep.request("Sync", sync_body("0", cid), device=device, ver=ver, **kw)
    key = decode(r.content).find("Collections").find("Collection").get("SyncKey")
    t0 = time.time()
    while True:
        found = []
        while True:
            r = ep.request("Sync", sync_body(key, cid, E("WindowSize", "512")), device=device, ver=ver, **kw)
            if not r.content:
                break
            c = decode(r.content).find("Collections").find("Collection")
            key = c.get("SyncKey")
            cm = c.find("Commands")
            found += [a for a in (cm.find_all("Add") if cm else []) if token in (a.find("ApplicationData").get("Subject") or "")]
            if not c.find("MoreAvailable"):
                break
        if found or time.time() - t0 > wait:
            return found
        time.sleep(3)


def _mr_norm(add):
    ad = add.find("ApplicationData")
    mr = ad.find("MeetingRequest")
    if mr is None:
        return f"{ad.get('MessageClass')} no MeetingRequest"
    parts = []
    for c in mr.children:
        if not isinstance(c, El):
            continue
        if c.tag in ("DtStamp", "TimeZone", "GlobalObjId", "UID"):
            parts.append(f"{c.tag}=#")
        else:
            parts.append(norm_doc(c))
    return f"{ad.get('MessageClass')} {ad.get('ContentClass')} " + " ".join(parts)


def _results(r):
    return view(r) if r.content else f"{r.status_code} empty"


def _lab_cleanup(ep, token):
    if ep.label != "lab":
        return
    import re
    for who in ("reatest1@contoso.com", "reatest2@contoso.com"):
        for folder in ("calendar", "inbox", "sentitems", "deleteditems", "drafts"):
            x = _ews(ep, who, f'''<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape>
                <m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/>
                <t:Constant Value="{token}"/></t:Contains></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderIds></m:FindItem>''')
            for iid in set(re.findall(r'<t:ItemId Id="([^"]+)"', x)):
                _ews(ep, who, f'<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')


def _meeting_flow(ep, device, ver, series=False, send_response=False):
    token = f"cmpmeet{RUN}{device[-3:]}{ver.replace('.', '')}"
    out = []
    ids = folder_ids(ep, device, ver)
    _invite(ep, token, series)
    try:
        msgs = _folder_adds(ep, device, ids["Inbox"], token, ver)
        if not msgs:
            return "no meeting request arrived in the Inbox"
        msg = msgs[0]
        out.append("request: " + _mr_norm(msg))
        sid = msg.get("ServerId")

        def mr(cid, rid, resp, *extra):
            q = E("MeetingResponse:MeetingResponse", E("Request", E("UserResponse", str(resp)), E("CollectionId", cid), E("RequestId", rid), *extra))
            return ep.request("MeetingResponse", q, device=device, ver=ver)

        sr = [E("SendResponse", E("AirSyncBase:Body", E("Type", "1"), E("Data", "see you")))] if send_response else []
        r = mr(ids["Inbox"], sid, 2, *sr)
        out.append("tentative from inbox: " + _results(r))
        cal_id = None
        if r.content:
            d = decode(r.content).find("Result")
            cal_id = d.get("CalId") if d is not None else None
        out.append("again: " + _results(mr(ids["Inbox"], sid, 1, *sr)))
        if cal_id:
            out.append("accept from calendar: " + _results(mr(ids["Calendar"], cal_id, 1, *sr)))
            if series:
                inst = E("InstanceId", "2027-12-01T08:00:00.000Z")
                out.append("accept occurrence: " + _results(mr(ids["Calendar"], cal_id, 1, inst, *sr)))
                out.append("decline occurrence: " + _results(mr(ids["Calendar"], cal_id, 3, inst, *sr)))
                out.append("not an occurrence: " + _results(mr(ids["Calendar"], cal_id, 1, E("InstanceId", "2027-12-02T08:00:00.000Z"), *sr)))
            else:
                out.append("instance of a single meeting: " + _results(mr(ids["Calendar"], cal_id, 1, E("InstanceId", "2027-12-01T10:00:00.000Z"), *sr)))
            out.append("decline from calendar: " + _results(mr(ids["Calendar"], cal_id, 3, *sr)))
        time.sleep(6)
        for name in ("Sent Items", "Deleted Items"):
            adds = _folder_adds(ep, device, ids[name], token, ver, wait=0)
            out.append(f"{name}: " + str(sorted((a.find("ApplicationData").get("MessageClass"), a.find("ApplicationData").get("Read")) for a in adds)))
        # Messages the organizer received (his own device).
        rr = ep.request("FolderSync", fs(), device=device + "O", ver=ver, user="reatest2@contoso.com")
        oid = {a.get("DisplayName"): a.get("ServerId") for a in decode(rr.content).find("Changes").find_all("Add")}
        got = _folder_adds(ep, device + "O", oid["Inbox"], token, ver, user="reatest2@contoso.com", wait=0)
        out.append("organizer inbox: " + str(sorted(a.find("ApplicationData").get("MessageClass") for a in got)))
    finally:
        _lab_cleanup(ep, token)
    return "\n      ".join(out)


for _ver in ("12.1", "14.1", "16.1"):
    scenario("meeting", f"meeting flow {_ver}")(lambda ep, device, v=_ver: _meeting_flow(ep, device, v))
scenario("meeting", "meeting flow 16.1 with SendResponse")(lambda ep, device: _meeting_flow(ep, device, "16.1", send_response=True))
scenario("meeting", "meeting series flow 14.1")(lambda ep, device: _meeting_flow(ep, device, "14.1", series=True))
scenario("meeting", "meeting series flow 16.1 with SendResponse")(lambda ep, device: _meeting_flow(ep, device, "16.1", series=True, send_response=True))


@scenario("meeting", "meetingresponse request errors")
def _(ep, device):
    out = []
    for ver in ("12.1", "14.0", "14.1", "16.1"):
        dev = device + ver.replace(".", "")
        ids = folder_ids(ep, dev, ver)
        inbox = ids["Inbox"]
        def one(*children, v=ver, dev=dev):
            r = ep.request("MeetingResponse", E("MeetingResponse:MeetingResponse", E("Request", *children)), device=dev, ver=v)
            return _results(r)
        base = [E("CollectionId", inbox), E("RequestId", inbox + ":999999")]
        out.append(f"{ver} user response 4: " + one(E("UserResponse", "4"), *base))
        out.append(f"{ver} no user response: " + one(*base))
        out.append(f"{ver} no collection: " + one(E("UserResponse", "1"), E("RequestId", inbox + ":1")))
        out.append(f"{ver} no request id: " + one(E("UserResponse", "1"), E("CollectionId", inbox)))
        out.append(f"{ver} empty instance: " + one(E("UserResponse", "1"), *base, E("InstanceId", "")))
        out.append(f"{ver} short instance: " + one(E("UserResponse", "1"), *base, E("InstanceId", "20271201")))
        out.append(f"{ver} 24 chars no date: " + one(E("UserResponse", "1"), *base, E("InstanceId", "2027-12-01T10:00:00.00XZ")))
        out.append(f"{ver} valid instance, unknown item: " + one(E("UserResponse", "1"), *base, E("InstanceId", "2027-12-01T10:00:00.000Z")))
        out.append(f"{ver} unknown item: " + one(E("UserResponse", "1"), *base))
        out.append(f"{ver} id of another collection: " + one(E("UserResponse", "1"), E("CollectionId", inbox), E("RequestId", ids["Calendar"] + ":1")))
        out.append(f"{ver} unknown collection: " + one(E("UserResponse", "1"), E("CollectionId", "999999"), E("RequestId", "999999:1")))
        out.append(f"{ver} long id: " + one(E("UserResponse", "1"), E("Search:LongId", "AAAA")))
        out.append(f"{ver} long id with request id: " + one(E("UserResponse", "1"), E("Search:LongId", "AAAA"), E("MeetingResponse:RequestId", "1:1")))
        out.append(f"{ver} long id empty: " + one(E("UserResponse", "1"), E("Search:LongId", "")))
        out.append(f"{ver} send response: " + one(E("UserResponse", "1"), *base, E("SendResponse")))
        out.append(f"{ver} send response importance 3: " + one(E("UserResponse", "1"), *base, E("SendResponse", E("Importance", "3"))))
        out.append(f"{ver} send response body without data: " + one(E("UserResponse", "1"), *base, E("SendResponse", E("AirSyncBase:Body", E("Type", "1")))))
        out.append(f"{ver} send response bad time: " + one(E("UserResponse", "1"), *base, E("SendResponse", E("ProposedStartTime", "2027-12-01T10:00"))))
        out.append(f"{ver} unknown element: " + one(E("UserResponse", "1"), *base, E("Importance", "1")))
        out.append(f"{ver} duplicate user response: " + one(E("UserResponse", "1"), E("UserResponse", "2"), *base))
    out.append("no request: " + _results(ep.request("MeetingResponse", E("MeetingResponse:MeetingResponse"), device=device + "NR", ver="14.1")))
    return "\n      ".join(out)


@scenario("meeting", "itemoperations move conversation")
def _(ep, device):
    """ItemOperations Move: a mail to oneself leaves a copy in Inbox and Sent Items; both go with the conversation."""
    ver = "14.1"
    token = f"cmpconv{RUN}{device[-3:]}"
    out = []
    ids = folder_ids(ep, device, ver)
    mime = (f"From: reatest1@contoso.com\r\nTo: reatest1@contoso.com\r\nSubject: {token}\r\nContent-Type: text/plain\r\n\r\nconversation\r\n").encode()
    r = ep.request("SendMail", E("ComposeMail:SendMail", E("ClientId", "m" + token[-10:]), E("SaveInSentItems"), E("Mime", mime)), device=device, ver=ver)
    out.append("sendmail " + _results(r))
    try:
        msgs = _folder_adds(ep, device, ids["Inbox"], token, ver)
        if not msgs:
            return "mail did not arrive"
        conv = msgs[0].find("ApplicationData").find("ConversationId").text
        def move(*children):
            return _results(ep.request("ItemOperations", E("ItemOperations:ItemOperations", E("Move", *children)), device=device, ver=ver))
        out.append("no conversation id: " + move(E("DstFldId", ids["Deleted Items"])))
        out.append("no destination: " + move(E("ConversationId", conv)))
        out.append("short conversation id: " + move(E("ConversationId", conv[:5]), E("DstFldId", ids["Deleted Items"])))
        out.append("unknown destination: " + move(E("ConversationId", conv), E("DstFldId", "999999")))
        out.append("calendar destination: " + move(E("ConversationId", conv), E("DstFldId", ids["Calendar"])))
        out.append("bad MoveAlways: " + move(E("ConversationId", conv), E("DstFldId", ids["Deleted Items"]), E("Options", E("MoveAlways", "2"))))
        out.append("unknown child: " + move(E("ConversationId", conv), E("DstFldId", ids["Deleted Items"]), E("Status", "1")))
        out.append("move: " + move(E("ConversationId", conv), E("DstFldId", ids["Deleted Items"])))
        time.sleep(3)
        for name in ("Inbox", "Sent Items", "Deleted Items"):
            out.append(f"{name}: {len(_folder_adds(ep, device + name[:1], ids[name], token, ver, wait=0))}" if False else f"{name}: " + str(len(_folder_adds(ep, device, ids[name], token, ver, wait=0))))
    finally:
        _lab_cleanup(ep, token)
    return "\n      ".join(out)


def sendmail_roundtrip(ep, device):
    """Send one message from reatest1 to reatest2 (only with --send)."""
    mime = (f"From: reatest1@contoso.com\r\nTo: reatest2@contoso.com\r\nSubject: eas_compare {RUN}\r\n"
            "Content-Type: text/plain\r\n\r\nthis message was sent by tests/live/eas_compare.py\r\n").encode()
    r = ep.request("SendMail", E("ComposeMail:SendMail", E("ClientId", "s" + RUN), E("SaveInSentItems"), E("Mime", mime)), device=device)
    return view(r)


# ------------------------------------------------------------------------------------------ runner

def run_all(ep, scenarios, workers):
    """Runs the scenarios in parallel.  Scenarios that do not depend on device state share one device (created
    first, so that none of them is "the first request of a new device"); every other one gets its own, because
    the lab keeps at most 100 partnerships per user (status 177 beyond that)."""
    shared = f"{DEVICE_PREFIX}{RUN}S"
    ep.request("FolderSync", fs(), device=shared)
    out = {}

    def one(indexed):
        i, (group, name, fn, opts) = indexed
        device = shared if opts.get("shared") else f"{DEVICE_PREFIX}{RUN}{i:03d}"
        try:
            return (group, name), fn(ep, device)
        except Exception as e:  # noqa: BLE001
            return (group, name), f"ERROR {type(e).__name__}: {str(e)[:120]}"
    indexed = list(enumerate(scenarios))
    with cf.ThreadPoolExecutor(max_workers=workers) as pool:
        for k, v in pool.map(one, [x for x in indexed if not x[1][3].get("serial")]):
            out[k] = v
    for x in indexed:  # scenarios that change the hierarchy run alone, after the others
        if x[1][3].get("serial"):
            k, v = one(x)
            out[k] = v
    return out


def cleanup_lab(base="https://192.0.2.104", user="reatest1@contoso.com", prefix=None):
    """Removes this script's partnerships (DeviceId starting with DEVICE_PREFIX) from the lab test mailbox as the
    user itself: ECP "Remove-MobileDevice?Identity@W:Self" (Troubleshooting/MobileDevices.svc RemoveObjects), no admin
    rights.  Returns (found, left)."""
    import json
    prefix = prefix or DEVICE_PREFIX
    s = requests.Session()
    s.verify = False
    s.headers["User-Agent"] = "Mozilla/5.0"
    s.post(base + "/owa/auth.owa", data={"destination": base + "/ecp/", "flags": "4", "forcedownlevel": "0", "username": user,
                                          "password": lab_password(user), "isUtf8": "1"}, allow_redirects=False)
    s.get(base + "/ecp/")

    def call(method, body):
        canary = s.cookies.get("msExchEcpCanary")
        return s.post(f"{base}/ecp/Troubleshooting/MobileDevices.svc/{method}?msExchEcpCanary={canary}&schema=MobileDeviceRow",
                      data=json.dumps(body), headers={"Content-Type": "application/json; charset=utf-8", "X-Requested-With": "XMLHttpRequest"},
                      timeout=300)

    def mine():
        r = call("GetList", {"filter": {"__type": "MobileDeviceFilter:ECP", "SearchText": ""}, "sort": None})
        return [d for d in r.json()["d"]["Output"] if d["DeviceID"].startswith(prefix)]
    devs = mine()
    for i in range(0, len(devs), 10):
        call("RemoveObjects", {"identities": [d["Identity"] for d in devs[i:i + 10]], "parameters": None})
    left = len(mine())
    print(f"lab devices {prefix}*: {len(devs)} found, {left} left after removal as the user (ECP)")
    return len(devs), left


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--lab", default="https://192.0.2.104")
    ap.add_argument("--exmail", default="https://127.0.0.1:18443")
    ap.add_argument("--only", default="", help="comma separated groups: http,policy,folders,sync,misc,meeting")
    ap.add_argument("--match", default="", help="only scenarios whose name contains this text")
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--exmail-password", default=os.environ.get("EXMAIL_EAS_PASSWORD", "Secret-1"))
    ap.add_argument("--send", action="store_true", help="also send one mail from reatest1 to reatest2 on both servers")
    ap.add_argument("--show-same", action="store_true")
    ap.add_argument("--cleanup-lab", action="store_true", help="afterwards remove the CMP* devices from the lab mailbox")
    ap.add_argument("--fail-on-known", action="store_true")
    ap.add_argument("--cleanup-only", action="store_true", help="only remove the CMP* devices from the lab mailbox; run nothing")
    a = ap.parse_args()
    if a.cleanup_only:
        cleanup_lab()
        return

    scen = [s for s in SCENARIOS if (not a.only or s[0] in a.only.split(",")) and a.match in s[1]]
    if a.send:
        scen.append(("send", "sendmail between the test accounts", lambda ep, device: sendmail_roundtrip(ep, device), {}))
    user = "reatest1@contoso.com"
    lab = Endpoint("lab", a.lab, user, lab_password(user))
    lab.other_password = lab_password("reatest2@contoso.com")
    mine = Endpoint("exmail", a.exmail, user, a.exmail_password)
    mine.other_password = a.exmail_password
    t0 = time.time()
    with cf.ThreadPoolExecutor(max_workers=2) as both:
        f1 = both.submit(run_all, lab, scen, a.workers)
        f2 = both.submit(run_all, mine, scen, a.workers)
        lres, mres = f1.result(), f2.result()
    if a.cleanup_lab:
        cleanup_lab()
    diffs = known = same = 0
    for group, name, _, _ in scen:
        l, m = lres[(group, name)], mres[(group, name)]
        if l == m:
            same += 1
            if a.show_same:
                print(f"SAME  [{group}] {name}")
            continue
        reason = KNOWN.get(name)
        if reason:
            known += 1
            print(f"KNOWN [{group}] {name}: {reason}")
            continue
        diffs += 1
        print(f"DIFF  [{group}] {name}")
        ll, ml = l.split("\n"), m.split("\n")
        for i in range(max(len(ll), len(ml))):
            x = ll[i] if i < len(ll) else ""
            y = ml[i] if i < len(ml) else ""
            if x != y:
                x, y = x.strip(), y.strip()
                at = next((j for j in range(min(len(x), len(y))) if x[j] != y[j]), min(len(x), len(y)))
                lo = max(0, at - 60) if at > 300 else 0
                print(f"   lab:    {'...' if lo else ''}{x[lo:lo + 400]}")
                print(f"   exmail: {'...' if lo else ''}{y[lo:lo + 400]}")
    print(f"\n{len(scen)} scenarios in {time.time() - t0:.0f}s: {same} same, {known} known differences, {diffs} different")
    return 1 if diffs or (known and a.fail_on_known) else 0


if __name__ == "__main__":
    sys.exit(main())
