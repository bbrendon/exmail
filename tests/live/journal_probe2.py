#!/usr/bin/env python3
"""Second lab capture for the journal agent (see journal_probe.py): the failed report's DSN, an anonymous SMTP message with a
Sender different from From and a non-ASCII subject, the Internal and External scopes, and a message whose only recipient is
JournalingReportNdrTo (never journaled). Lab only, ZZjr names, removed at the end, NdrTo restored.
Usage: tests/e2e/.venv/bin/python tests/live/journal_probe2.py [out.txt]
"""
import os
import re
import smtplib
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import journal_probe as J  # noqa: E402
from journal_probe import E, dump, find, mime_of, ps, say, send, wait  # noqa: E402


def smtp(sender, rcpts, headers, body="journal probe"):
    raw = "".join(f"{k}: {v}\r\n" for k, v in headers) + "MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n" + body + "\r\n"
    s = smtplib.SMTP("192.0.2.104", 25, timeout=30)
    s.ehlo("zzjr.example.org")
    s.sendmail(sender, rcpts, raw.encode("utf-8"))
    s.quit()
    say("smtp sent", dict(headers).get("Subject"))


def count(side, subject, wait_s=45):
    time.sleep(wait_s)
    return len(find(side, "inbox", subject))


def main():
    a, b = E.lab_side(), E.lab_other_side()
    old = ps("(Get-TransportConfig).JournalingReportNdrTo.ToString()").splitlines()[-1].strip()
    say("old JournalingReportNdrTo:", old)
    ts = str(int(time.time()))
    try:
        # A: the failed report
        ps("Set-TransportConfig -JournalingReportNdrTo reatest1@contoso.com 3>&1 2>&1 | Out-Null\n"
           "New-JournalRule -Name ZZjrA -JournalEmailAddress zzjrnobody@contoso.com -Recipient reatest2@contoso.com -Enabled $true | Out-Null")
        time.sleep(30)
        sub = f"ZZjr unreachable {ts}"
        send(a, [b.smtp], [], [], sub)
        hits = wait(a, "Undeliverable: " + sub, tries=30)
        for n, i in enumerate(hits[:1]):
            dump("failed journal report: the DSN in the inbox of JournalingReportNdrTo", mime_of(a, i))
        say("report copies reaching reatest2 (must be 0 besides the original):", len(find(b, "inbox", sub)))
        # B: anonymous SMTP, Sender != From, non-ASCII subject, a blind recipient
        ps("Get-JournalRule | ? { $_.Name -like 'ZZjr*' } | Remove-JournalRule -Confirm:$false\n"
           "Set-TransportConfig -JournalingReportNdrTo zzfoldertest@contoso.com 3>&1 2>&1 | Out-Null\n"
           "New-JournalRule -Name ZZjrB -JournalEmailAddress reatest2@contoso.com -Recipient reatest2@contoso.com -Enabled $true | Out-Null")
        time.sleep(30)
        sub = f"ZZjr ext \u00fcn\u00ef {ts}"
        smtp("zzext@example.org", ["reatest2@contoso.com", "reatest1@contoso.com", "zzfoldertest@contoso.com"],
             [("From", "Ext Person <zzext@example.org>"), ("Sender", "Other Person <zzother@example.org>"), ("To", "reatest2@contoso.com"), ("Cc", "reatest1@contoso.com"),
              ("Subject", "=?utf-8?B?" + __import__("base64").b64encode(sub.encode()).decode() + "?="), ("Message-ID", f"<zzjr{ts}@example.org>"), ("Date", "Tue, 22 Dec 2026 05:30:00 +0000")])
        ids = wait(b, "ZZjr ext", n=2, tries=25)
        for n, i in enumerate(ids):
            dump(f"anonymous SMTP case, item {n}", mime_of(b, i))
        # C: scopes. Internal -> reatest1, External -> reatest2, both for recipient reatest2.
        ps("Get-JournalRule | ? { $_.Name -like 'ZZjr*' } | Remove-JournalRule -Confirm:$false\n"
           "New-JournalRule -Name ZZjrI -JournalEmailAddress reatest1@contoso.com -Recipient reatest2@contoso.com -Scope Internal -Enabled $true | Out-Null\n"
           "New-JournalRule -Name ZZjrE -JournalEmailAddress reatest2@contoso.com -Recipient reatest2@contoso.com -Scope External -Enabled $true | Out-Null")
        time.sleep(30)
        base = f"ZZjr scope {ts}"
        send(a, [b.smtp], [], [], base + " internal")
        smtp("zzext@example.org", ["reatest2@contoso.com"], [("From", "zzext@example.org"), ("To", "reatest2@contoso.com"), ("Subject", base + " external")])
        time.sleep(45)
        say("scope internal message: copies in reatest1 inbox (the Internal rule's report):", len(find(a, "inbox", base + " internal")),
            "in reatest2 inbox (original; an External report would add one):", len(find(b, "inbox", base + " internal")))
        say("scope external message: copies in reatest1 inbox (Internal rule must not fire):", len(find(a, "inbox", base + " external")),
            "in reatest2 inbox (original + External report):", len(find(b, "inbox", base + " external")))
        # D: the only recipient is the NdrTo mailbox
        ps("Get-JournalRule | ? { $_.Name -like 'ZZjr*' } | Remove-JournalRule -Confirm:$false\n"
           "New-JournalRule -Name ZZjrD -JournalEmailAddress reatest2@contoso.com -Enabled $true | Out-Null")
        time.sleep(30)
        send(a, ["zzfoldertest@contoso.com"], [], [], f"ZZjr toNdr {ts}")
        send(a, ["zzfoldertest@contoso.com", b.smtp], [], [], f"ZZjr toNdrAndB {ts}")
        time.sleep(45)
        say("only recipient = NdrTo: items in reatest2 (0 = not journaled):", len(find(b, "inbox", f"ZZjr toNdr {ts}")))
        say("NdrTo and reatest2: items in reatest2 (original + report = 2):", len(find(b, "inbox", f"ZZjr toNdrAndB {ts}")))
    finally:
        say(ps(f"""
Get-JournalRule | ? {{ $_.Name -like 'ZZ*' }} | Remove-JournalRule -Confirm:$false
Set-TransportConfig -JournalingReportNdrTo '{old}' 3>&1 2>&1 | Out-Null
(Get-TransportConfig).JournalingReportNdrTo.ToString()
Get-JournalRule | measure | % Count
"""))
        for side in (a, b):
            for f in ("inbox", "drafts", "sentitems", "deleteditems"):
                for i, _ in find(side, f, "ZZjr"):
                    side.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
    if len(sys.argv) > 1:
        open(sys.argv[1], "w").write("\n".join(J.OUT) + "\n")


if __name__ == "__main__":
    main()
