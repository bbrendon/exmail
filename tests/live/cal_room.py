"""Live comparison: what a room mailbox (AutoAccept) answers to a booking.

Needs a room `rearoom1` on the lab (scripts/lab-exch.sh 'New-Mailbox -Room -Name rearoom1', then
Set-CalendarProcessing rearoom1 -AutomateProcessing AutoAccept). reatest1 books it twice for the same hour
(accepted, then declined because of the conflict); the responses in reatest1's inbox are printed: subject, class,
text body, ICS METHOD / PARTSTAT. Mail goes only between the test account and the room. Expected texts are pinned
in crates/ex-cal/tests (booking responses) and crates/ex-assist.
"""
import datetime
import email
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from cal_lab import Lab, ok  # noqa: E402
import cal_send_series as base  # noqa: E402

ROOM = os.environ.get("LAB_ROOM", "rearoom1@contoso.com")
DAY = datetime.date.today() + datetime.timedelta(days=45)


def book(org, subj, hour):
    return org.call(f'''<m:CreateItem SendMeetingInvitations="SendToAllAndSaveCopy"><m:Items><t:CalendarItem><t:Subject>{subj}</t:Subject>
      <t:Body BodyType="Text">agenda text</t:Body>
      <t:Start>{DAY}T{hour:02d}:00:00Z</t:Start><t:End>{DAY}T{hour + 1:02d}:00:00Z</t:End>
      <t:Resources><t:Attendee><t:Mailbox><t:EmailAddress>{ROOM}</t:EmailAddress></t:Mailbox></t:Attendee></t:Resources>
      </t:CalendarItem></m:Items></m:CreateItem>''')


def wait_for(lab, subj, n=45):
    for _ in range(n):
        time.sleep(2)
        for it in base.folder_items(lab, "inbox", subj):
            if "Resp" in (it[2] or ""):
                return it
    return None


def main():
    org = Lab("reatest1")
    tagid = time.strftime("%H%M%S")
    subjects = []
    for label, hour in (("first", int(os.environ.get("ROOM_HOUR", "9"))), ("clash", int(os.environ.get("ROOM_HOUR", "9")))):
        subj = f"roomtest {tagid} {label}"
        subjects.append(subj)
        if not ok(book(org, subj, hour)):
            print(label, "create failed")
            continue
        resp = wait_for(org, subj)
        if not resp:
            print(label, "no response arrived")
            continue
        raw = base.mime_of(org, resp[0])
        msg = email.message_from_bytes(raw)
        print("====", label, "| subject:", msg["Subject"], "| class:", resp[2])
        print("   headers:", [(k, v[:60]) for k, v in msg.items() if k.lower() in ("from", "to", "cc", "content-type")])
        for p in msg.walk():
            ct = p.get_content_type()
            if ct in ("text/plain", "text/html", "text/calendar"):
                body = p.get_payload(decode=True).decode("utf-8", "replace")
                print(f"   --- {ct}")
                print("\n".join("   " + l for l in body.splitlines()[:40]))
        print("   props:", base.ext_props(org, resp[0]))
    for subj in subjects:
        for folder in ("inbox", "calendar", "sentitems", "deleteditems"):
            for iid, ck, cls, sj in base.folder_items(org, folder, subj):
                org.call(f'<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')


if __name__ == "__main__":
    main()
