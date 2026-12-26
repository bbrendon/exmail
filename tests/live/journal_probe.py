#!/usr/bin/env python3
"""Captures the journal reports of the lab (Exchange: JournalAgent, JournalReport.CreateMessage) for the same cases the
exmail tests cover: To/Cc/Bcc typing, a distribution group (Expanded), a rule scope, the failed report of an unreachable
journal address (the DSN goes to JournalingReportNdrTo).

Lab only (reatest1, reatest2, zzfoldertest). Rules, group and subjects are named ZZjr...; everything is removed and
JournalingReportNdrTo goes back to its old value at the end. Every lab shell command runs under the lab lock.
Usage: tests/e2e/.venv/bin/python tests/live/journal_probe.py [out.txt]
"""
import base64
import email
import email.policy
import os
import re
import subprocess
import sys
import time

sys.path.insert(0, os.environ.get("EWS_LIVE_DIR", os.path.dirname(os.path.abspath(__file__))))
import ews_compare as E  # noqa: E402

LAB = os.environ.get("LAB_SH", "/srv/exchange/scripts/lab-exch.sh")
OUT = []


def say(*a):
    s = " ".join(str(x) for x in a)
    print(s)
    OUT.append(s)


def ps(script):
    r = subprocess.run(["flock", "/srv/scratch/lab.lock", LAB], input=script, capture_output=True, text=True, timeout=240)
    return (r.stdout + r.stderr).strip()


def find(side, folder, text):
    r = side.post('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape>'
                  '<m:IndexedPageItemView MaxEntriesReturned="200" Offset="0" BasePoint="Beginning"/><m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase">'
                  f'<t:FieldURI FieldURI="item:Subject"/><t:Constant Value="{text}"/></t:Contains></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderIds></m:FindItem>')
    return re.findall(r'<t:ItemId Id="([^"]+)"[^>]*/><t:Subject>([^<]*)<', r.text)


def send(side, to, cc, bcc, subject, body="journal probe"):
    def box(tag, lst):
        return f"<t:{tag}>" + "".join(f"<t:Mailbox><t:EmailAddress>{x}</t:EmailAddress></t:Mailbox>" for x in lst) + f"</t:{tag}>" if lst else ""
    r = side.post(f'<m:CreateItem MessageDisposition="SendOnly"><m:Items><t:Message><t:Subject>{subject}</t:Subject><t:Body BodyType="Text">{body}</t:Body>'
                  f'{box("ToRecipients", to)}{box("CcRecipients", cc)}{box("BccRecipients", bcc)}</t:Message></m:Items></m:CreateItem>')
    say("sent", subject, re.findall(r"ResponseCode>([^<]*)", r.text))


def mime_of(side, item_id):
    g = side.post(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:MimeContent"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{item_id}"/></m:ItemIds></m:GetItem>').text
    m = re.search(r"<t:MimeContent[^>]*>([^<]*)<", g)
    return base64.b64decode(m.group(1)) if m else b""


def wait(side, subject, folder="inbox", n=1, tries=30):
    for _ in range(tries):
        hits = [i for i, s in find(side, folder, subject)]
        if len(hits) >= n:
            return hits
        time.sleep(2)
    return []


def dump(label, raw):
    say(f"## {label}")
    msg = email.message_from_bytes(raw, policy=email.policy.compat32)
    for k, v in msg.items():
        say(f"   {k}: {' '.join(str(v).split())[:200]}")
    def walk(m, depth=1):
        for part in m.walk():
            if part is m:
                continue
            say("  " * depth + f"part: {part.get_content_type()} charset={part.get_content_charset()} cte={part.get('Content-Transfer-Encoding')} disp={part.get('Content-Disposition')}")
    walk(msg)
    if not msg.is_multipart():
        say("   body:")
        for line in msg.get_payload(decode=True).decode("utf-8", "replace").splitlines():
            say("      | " + line)
    else:
        for part in msg.walk():
            if part.get_content_type() == "text/plain":
                say("   text/plain body:")
                for line in part.get_payload(decode=True).decode("utf-8", "replace").splitlines():
                    say("      | " + line)
                break
        for part in msg.walk():
            if part.get_content_type() == "message/rfc822":
                inner = part.get_payload()[0]
                say("   attached message headers:")
                for k, v in inner.items():
                    say(f"      {k}: {' '.join(str(v).split())[:160]}")
                break


def main():
    a, b = E.lab_side(), E.lab_other_side()
    old = ps("(Get-TransportConfig).JournalingReportNdrTo.ToString()").splitlines()[-1].strip()
    say("old JournalingReportNdrTo:", old)
    try:
        say(ps("Set-TransportConfig -JournalingReportNdrTo zzfoldertest@contoso.com 3>&1 2>&1 | Out-String"))
        say(ps("""
Get-DistributionGroup ZZjrgroup -ErrorAction SilentlyContinue | Remove-DistributionGroup -Confirm:$false
New-DistributionGroup -Name ZZjrgroup -Alias ZZjrgroup -Members reatest2 | Out-Null
New-JournalRule -Name ZZjr1 -JournalEmailAddress reatest2@contoso.com -Recipient reatest1@contoso.com -Scope Global -Enabled $true | ft Name,Enabled | Out-String
"""))
        time.sleep(30)  # the transport reloads the rules (an AD notification)
        sub = "ZZjr plain " + str(int(time.time()))
        send(a, [b.smtp], [a.smtp], ["zzfoldertest@contoso.com"], sub)
        ids = wait(b, sub, n=2, tries=20)
        say("items in reatest2 inbox with the subject:", len(ids))
        for n, i in enumerate(ids):
            raw = mime_of(b, i)
            dump(f"inbox item {n} ({len(raw)} bytes)", raw)
        sub2 = "ZZjr group " + str(int(time.time()))
        send(a, ["ZZjrgroup@contoso.com"], [], [], sub2)
        ids = wait(b, sub2, n=2, tries=20)
        for n, i in enumerate(ids):
            raw = mime_of(b, i)
            dump(f"group case, inbox item {n} ({len(raw)} bytes)", raw)
        # Unreachable journal address: the DSN goes to JournalingReportNdrTo (reatest1 here).
        say(ps("""
Set-TransportConfig -JournalingReportNdrTo reatest1@contoso.com 3>&1 2>&1 | Out-Null
Get-JournalRule ZZjr1 | Remove-JournalRule -Confirm:$false
New-JournalRule -Name ZZjr2 -JournalEmailAddress zzjrnobody@contoso.com -Recipient reatest2@contoso.com -Enabled $true | Out-Null
"""))
        time.sleep(30)
        sub3 = "ZZjr unreachable " + str(int(time.time()))
        send(a, [b.smtp], [], [], sub3)
        for _ in range(30):
            dsn = [i for i, s in find(a, "inbox", "Undeliverable")]
            if dsn:
                break
            time.sleep(2)
        for n, i in enumerate(dsn[:2]):
            dump(f"NDR {n} in the inbox of JournalingReportNdrTo", mime_of(a, i))
    finally:
        say(ps(f"""
Get-JournalRule | ? {{ $_.Name -like 'ZZ*' }} | Remove-JournalRule -Confirm:$false
Get-DistributionGroup ZZjrgroup -ErrorAction SilentlyContinue | Remove-DistributionGroup -Confirm:$false
Set-TransportConfig -JournalingReportNdrTo '{old}' 3>&1 2>&1 | Out-Null
(Get-TransportConfig).JournalingReportNdrTo.ToString()
Get-JournalRule | measure | % Count
"""))
        for side in (a, b):
            for f in ("inbox", "drafts", "sentitems", "deleteditems"):
                for i, _ in find(side, f, "ZZjr"):
                    side.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
        for side in (a, b):
            for f in ("inbox", "sentitems", "deleteditems"):
                for i, _ in find(side, f, "Undeliverable"):
                    pass
    if len(sys.argv) > 1:
        open(sys.argv[1], "w").write("\n".join(OUT) + "\n")


if __name__ == "__main__":
    main()
