"""Live comparison: which meeting type (PidLidMeetingType), change highlight and SEQUENCE the lab Exchange gives
to the messages of different organizer edits. reatest1 organizes, reatest2 receives (only the two test accounts).

Prints one line per edit: edit | message class | MeetingType | ChangeHighlight | AppointmentSequence | SUBJECT prefix.
usage: cal_update_kinds.py
"""
import datetime
import os
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cal_send_series as base  # noqa: E402
from cal_lab import Lab, attr, ok  # noqa: E402

TYPES = {"0": "none", "1": "Request", "65536": "Full", "131072": "Informational", "262144": "Silent", "524288": "Outdated"}


def run():
    org, att = Lab("reatest1"), Lab("reatest2")
    out = tempfile.mkdtemp(prefix="calkinds")
    base.SUBJECT = f"calkinds {time.strftime('%H%M%S')}"
    monday = datetime.date.today() + datetime.timedelta(days=(7 - datetime.date.today().weekday()) % 7 + 14)

    def create(recurring):
        rec = (f'<t:Recurrence><t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday</t:DaysOfWeek></t:WeeklyRecurrence>'
               f'<t:NumberedRecurrence><t:StartDate>{monday}</t:StartDate><t:NumberOfOccurrences>4</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence>') if recurring else ""
        x = org.call(f'''<m:CreateItem SendMeetingInvitations="SendToAllAndSaveCopy"><m:Items><t:CalendarItem>
          <t:Subject>{base.SUBJECT}</t:Subject><t:Body BodyType="Text">b</t:Body><t:Start>{monday}T09:00:00</t:Start><t:End>{monday}T10:00:00</t:End>
          <t:Location>L1</t:Location>{rec}
          <t:RequiredAttendees><t:Attendee><t:Mailbox><t:EmailAddress>{att.smtp}</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees>
          <t:StartTimeZone Id="W. Europe Standard Time"/><t:EndTimeZone Id="W. Europe Standard Time"/></t:CalendarItem></m:Items></m:CreateItem>''')
        assert ok(x), x[:500]
        return attr(x, "ItemId", "Id")

    def ident(iid):
        g = org.call(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:GetItem>')
        return attr(g, "ItemId", "Id"), attr(g, "ItemId", "ChangeKey")

    def edit(iid, label, field_uri, element, value, more=()):
        i, ck = ident(iid)
        sets = "".join(f'<t:SetItemField><t:FieldURI FieldURI="{f}"/><t:CalendarItem>{e.format(v)}</t:CalendarItem></t:SetItemField>'
                       for f, e, v in ((field_uri, element, value),) + tuple(more))
        x = org.call(f'''<m:UpdateItem ConflictResolution="AlwaysOverwrite" SendMeetingInvitationsOrCancellations="SendToAllAndSaveCopy"><m:ItemChanges><t:ItemChange>
          <t:ItemId Id="{i}" ChangeKey="{ck}"/><t:Updates>{sets}</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>''')
        assert ok(x), x[:500]
        report(label)

    def report(label):
        before = len(base.SAVED)
        base.collect(att, label, out)
        for name in base.SAVED[before:]:
            import json
            p = json.load(open(os.path.join(out, name[:-4] + ".props.json")))
            mt = p.get("MeetingType")
            print(f"{label:34} {name.split('_', 2)[2][:-4]:34} type={TYPES.get(mt, mt)} highlight={p.get('ChangeHighlight')} seq={p.get('AppointmentSequence')}")

    for recurring in (False, True):
        kind = "series" if recurring else "single"
        iid = create(recurring)
        report(f"{kind}: create")
        edit(iid, f"{kind}: location", "calendar:Location", "<t:Location>{}</t:Location>", "L2")
        edit(iid, f"{kind}: body", "item:Body", '<t:Body BodyType="Text">{}</t:Body>', "new body")
        edit(iid, f"{kind}: subject", "item:Subject", "<t:Subject>{}</t:Subject>", base.SUBJECT + " v2")
        edit(iid, f"{kind}: start+end", "calendar:Start", "<t:Start>{}</t:Start>", f"{monday}T11:00:00",
             more=(("calendar:End", "<t:End>{}</t:End>", f"{monday}T12:00:00"),))
        edit(iid, f"{kind}: end only", "calendar:End", "<t:End>{}</t:End>", f"{monday}T12:30:00")
        edit(iid, f"{kind}: reminder", "item:ReminderMinutesBeforeStart", "<t:ReminderMinutesBeforeStart>{}</t:ReminderMinutesBeforeStart>", "30")
        i, ck = ident(iid)
        org.call(f'<m:DeleteItem DeleteType="MoveToDeletedItems" SendMeetingCancellations="SendToAllAndSaveCopy"><m:ItemIds><t:ItemId Id="{i}" ChangeKey="{ck}"/></m:ItemIds></m:DeleteItem>')
        report(f"{kind}: cancel")
    for lab in (org, att):
        for folder in ("inbox", "calendar", "sentitems", "deleteditems"):
            for iid, ck, cls, subj in base.folder_items(lab, folder, "calkinds"):
                lab.call(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')


if __name__ == "__main__":
    run()
