"""Live comparison: what the lab sends back for Accept / Tentative / Decline of a meeting request.

reatest1 invites reatest2 to a single meeting; reatest2 answers through EWS (AcceptItem, TentativelyAcceptItem,
DeclineItem) in three separate meetings; the responses in reatest1's inbox are printed: subject, item class,
the ICS REPLY header, the ATTENDEE line and the PidLidMeetingType (Meeting 38). The expected text is pinned in
crates/ex-cal/tests/exchange_ical.rs (reply_is_the_text_exchange_writes). Mail goes only between the two test accounts.
"""
import datetime
import email
import os
import re
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from cal_lab import Lab, attr, ok, tag  # noqa: E402
import cal_send_series as base  # noqa: E402

DAY = datetime.date.today() + datetime.timedelta(days=40)
ACTIONS = [("Accept", "AcceptItem"), ("Tentative", "TentativelyAcceptItem"), ("Decline", "DeclineItem"), ("AcceptSeries", "AcceptItem")]
SERIES = ('<t:Recurrence><t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday Wednesday</t:DaysOfWeek></t:WeeklyRecurrence>'
          f'<t:NumberedRecurrence><t:StartDate>{DAY}</t:StartDate><t:NumberOfOccurrences>4</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence>')


def wait_for(lab, folder, subj, cls_part=None, n=45):
    for _ in range(n):
        time.sleep(2)
        for it in base.folder_items(lab, folder, subj):
            if cls_part is None or cls_part in (it[2] or ""):
                return it
    return None


def main():
    org, att = Lab("reatest1"), Lab("reatest2")
    tagid = time.strftime("%H%M%S")
    cleanup = []
    for label, op in ACTIONS:
        subj = f"calreply {tagid} {label}"
        cleanup.append(subj)
        x = org.call(f'''<m:CreateItem SendMeetingInvitations="SendToAllAndSaveCopy"><m:Items><t:CalendarItem><t:Subject>{subj}</t:Subject>
          <t:Start>{DAY}T09:00:00Z</t:Start><t:End>{DAY}T10:00:00Z</t:End>
          {SERIES if "Series" in label else ""}
          <t:RequiredAttendees><t:Attendee><t:Mailbox><t:EmailAddress>{att.smtp}</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees>
          </t:CalendarItem></m:Items></m:CreateItem>''')
        if not ok(x):
            print(label, "create failed")
            continue
        req = wait_for(att, "inbox", subj, "Meeting.Request")
        if not req:
            print(label, "request not delivered")
            continue
        r = att.call(f'''<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:{op}><t:ReferenceItemId Id="{req[0]}" ChangeKey="{req[1]}"/>
          <t:Body BodyType="Text">comment text</t:Body></t:{op}></m:Items></m:CreateItem>''')
        resp = wait_for(org, "inbox", subj, "Resp")
        if not resp:
            print(label, "no response arrived", (tag(r, "MessageText") or "")[:100])
            continue
        msg = email.message_from_bytes(base.mime_of(org, resp[0]))
        print("====", label, "| subject:", msg["Subject"], "| class:", resp[2])
        for p in msg.walk():
            if p.get_content_type() == "text/calendar":
                ics = re.sub(r"\\r?\\n ", "", p.get_payload(decode=True).decode("utf-8", "replace"))
                os.makedirs(os.path.join(os.path.dirname(os.path.abspath(__file__)), "out", "cal"), exist_ok=True)
                open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "out", "cal", f"reply_{label}.ics"), "wb").write(p.get_payload(decode=True))
                keep = ("METHOD", "PRODID", "ORGANIZER", "ATTENDEE", "COMMENT", "SEQUENCE", "X-MICROSOFT-CDO-APPT", "X-MICROSOFT-CDO-BUSY", "X-MICROSOFT-CDO-INTENDED", "STATUS", "TRANSP", "DESCRIPTION", "SUMMARY")
                for l in ics.splitlines():
                    if l.startswith(keep):
                        print("  ", l)
        print("   props:", base.ext_props(org, resp[0]))
    for subj in cleanup:
        for l in (org, att):
            for folder in ("inbox", "calendar", "sentitems", "deleteditems"):
                for iid, ck, cls, sj in base.folder_items(l, folder, subj):
                    l.call(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')


if __name__ == "__main__":
    main()
