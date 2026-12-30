#!/usr/bin/env python3
"""What a quarantined ActiveSync device is answered: the same requests against the lab or an exmail, one line each.

    tests/e2e/.venv/bin/python tests/live/eas_quarantine.py --base https://192.0.2.104 --user reatest1@contoso.com \\
        --password-file analysis/raw/lab-credentials.txt --rule-on 'cmd' --rule-off 'cmd'

`--rule-on` / `--rule-off` are shell commands that add and remove a device access rule for this script's own device type
(`ZZQuar`, no real device has it): New-ActiveSyncDeviceAccessRule -QueryString ZZQuar -Characteristic DeviceType
-AccessLevel Quarantine. Everything else happens in a folder the script creates and deletes. Only the statuses are
printed, no mailbox content and no password.
"""
import argparse
import subprocess
import time

import eas_client as ec
from eas_wbxml import E

DTYPE = "ZZQuar"
NAME = f"ZZquar{ec.RUN}"


def main():
    ap = argparse.ArgumentParser()
    for a in ("--base", "--user", "--password-file", "--rule-on", "--rule-off"):
        ap.add_argument(a, required=True)
    ap.add_argument("--ver", default="14.1")
    a = ap.parse_args()
    c = ec.Client(a.base, a.user, ec.read_password(a.password_file, a.user), None, a.ver, device=NAME, dtype=DTYPE)

    def pol(*x):
        return E("Provision:Policies", E("Provision:Policy", E("Provision:PolicyType", "MS-EAS-Provisioning-WBXML"), *x))

    def col(r):
        d = ec.doc(r)
        return d.find("Collections").find("Collection") if d is not None and d.find("Collections") is not None else None

    def sync(key, cid, *extra):
        return c.cmd("Sync", E("AirSync:Sync", E("Collections", E("AirSync:Collection", E("SyncKey", key), E("CollectionId", cid), *extra))))

    def show(label, r):
        d = ec.doc(r)
        text = " ".join(s.strip() for s in ec.render(d)) if d is not None else f"{len(r.content)} bytes"
        for v, n in names.items():
            text = ec.re.sub(rf"((?:CollectionId|ServerId|DstFldId)>){ec.re.escape(v)}<", rf"\g<1>{n}<", text)
        text = ec.re.sub(r"<SyncKey>[^<]*</SyncKey>", "<SyncKey>*</SyncKey>", text)
        text = ec.re.sub(r"<(Properties|ApplicationData)>.*?</\1>", r"<\1>...</\1>", text)
        print(f"{label}: HTTP {r.status_code} {text}")

    names = {}
    info = E("Settings:DeviceInformation", E("Settings:Set", E("Settings:Model", "ZZModel"), E("Settings:OS", "ZZOS")))
    d = ec.doc(c.cmd("Provision", E("Provision:Provision", info, pol())))
    key = d.find("Policies").find("Policy").get("PolicyKey")
    d = ec.doc(c.cmd("Provision", E("Provision:Provision", pol(E("Provision:PolicyKey", key), E("Provision:Status", "1")))))
    c.policy = d.find("Policies").find("Policy").get("PolicyKey")
    d = ec.doc(c.cmd("FolderSync", E("FolderHierarchy:FolderSync", E("SyncKey", "0"))))
    folders = {x.get("DisplayName"): x.get("ServerId") for x in d.find("Changes").find_all("Add")}
    inbox, contacts = folders["Inbox"], folders["Contacts"]
    d = ec.doc(c.cmd("FolderCreate", E("FolderHierarchy:FolderCreate", E("SyncKey", d.get("SyncKey")), E("ParentId", "0"), E("DisplayName", NAME), E("Type", "12"))))
    own = d.get("ServerId")
    names.update({own: "OWN", contacts: "CONTACTS"})

    # one message, moved from the Inbox into the script's folder
    c.mail("SendMail", "s" + ec.RUN, f"From: {a.user}\r\nTo: {a.user}\r\nSubject: {NAME}\r\nContent-Type: text/plain\r\n\r\nx\r\n".encode())
    opt = E("Options", E("FilterType", "1"), E("AirSyncBase:BodyPreference", E("AirSyncBase:Type", "1")))
    key, new = col(sync("0", inbox)).get("SyncKey"), None
    for _ in range(20):
        k = col(sync(key, inbox, E("GetChanges"), E("WindowSize", "100"), opt))
        if k is not None:
            key, new = k.get("SyncKey"), next(ec.adds(k, NAME), None)
        if new:
            break
        time.sleep(1)
    c.cmd("MoveItems", E("Move:MoveItems", E("Move:Move", E("SrcMsgId", new), E("SrcFldId", inbox), E("DstFldId", own))))
    key = col(sync("0", own)).get("SyncKey")
    k = col(sync(key, own, E("GetChanges"), opt))
    key, item = k.get("SyncKey"), next(ec.adds(k), None)
    names[item] = "ITEM"
    ckey = col(sync("0", contacts)).get("SyncKey")

    oof = E("Settings:Settings", E("Settings:Oof", E("Settings:Get", E("Settings:BodyType", "Text"))))
    fetch = lambda *x: E("ItemOperations:ItemOperations", E("ItemOperations:Fetch", *x))  # noqa: E731
    subprocess.run(a.rule_on, shell=True, check=True, stdout=subprocess.DEVNULL)
    try:
        start = time.time()
        while True:  # the server caches the organization's device rules
            r = c.cmd("Settings", oof)
            o = ec.doc(r).find("Oof")
            if (o is not None and o.get("Status") != "1") or time.time() - start > 900:
                break
            time.sleep(10)
        show("Settings Oof Get", r)
        show("Settings Oof Set", c.cmd("Settings", E("Settings:Settings", E("Settings:Oof", E("Settings:Set", E("Settings:OofState", "0"))))))
        show("Settings DevicePassword", c.cmd("Settings", E("Settings:Settings", E("Settings:DevicePassword", E("Settings:Set", E("Settings:Password", "1"))))))
        show("Settings UserInformation", c.cmd("Settings", E("Settings:Settings", E("Settings:UserInformation", E("Settings:Get")))))
        box = E("ItemOperations:Store", "Mailbox")
        show("Fetch item", c.cmd("ItemOperations", fetch(box, E("AirSync:CollectionId", own), E("AirSync:ServerId", item))))
        show("Fetch missing item", c.cmd("ItemOperations", fetch(box, E("AirSync:CollectionId", own), E("AirSync:ServerId", own + ":999"))))
        show("Fetch attachment", c.cmd("ItemOperations", fetch(box, E("AirSyncBase:FileReference", f"{own}%3a1%3a0"))))
        show("Fetch attachment, bad child", c.cmd("ItemOperations", fetch(box, E("AirSyncBase:FileReference", f"{own}%3a1%3a0"), E("AirSync:ServerId", item))))
        show("Fetch document", c.cmd("ItemOperations", fetch(E("ItemOperations:Store", "DocumentLibrary"), E("DocumentLibrary:LinkId", "\\\\zz\\zz"))))
        empty = lambda *x: E("ItemOperations:ItemOperations", E("ItemOperations:EmptyFolderContents", *x))  # noqa: E731
        show("EmptyFolderContents", c.cmd("ItemOperations", empty(E("AirSync:CollectionId", own))))
        show("Move conversation", c.cmd("ItemOperations", E("ItemOperations:ItemOperations", E("ItemOperations:Move", E("ItemOperations:ConversationId", b"0123456789abcdef"), E("ItemOperations:DstFldId", own)))))
        r = sync(key, own, E("DeletesAsMoves", "0"), E("GetChanges", "0"), E("Commands", E("Change", E("ServerId", item), E("ApplicationData", E("Email:Read", "1"))),
                 E("Fetch", E("ServerId", item)), E("Delete", E("ServerId", item)), E("Delete", E("ServerId", own + ":999")), E("Fetch", E("ServerId", own + ":999"))))
        show("Sync commands", r)
        r = sync(ckey, contacts, E("GetChanges", "0"), E("Commands", E("Add", E("ClientId", "c1"), E("ApplicationData", E("Contacts:FileAs", NAME)))))
        show("Sync Add", r)
    finally:
        subprocess.run(a.rule_off, shell=True, check=True, stdout=subprocess.DEVNULL)
    print("cleaning up")
    start = time.time()
    while time.time() - start < 900:
        d = ec.doc(c.cmd("FolderSync", E("FolderHierarchy:FolderSync", E("SyncKey", "0"))))
        r = ec.doc(c.cmd("FolderDelete", E("FolderHierarchy:FolderDelete", E("SyncKey", d.get("SyncKey")), E("ServerId", own))))
        if r.get("Status") == "1":
            print("folder removed")
            return
        time.sleep(10)
    print(f"the folder {NAME} is still there")


main()
