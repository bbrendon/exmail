"""Live comparison: what the lab Exchange sends for a recurring meeting with an exception and a deleted occurrence.

reatest1 organizes a weekly series (Mon/Wed, 6 occurrences, W. Europe Standard Time) with reatest2 as required
attendee, changes one occurrence (subject and time), deletes another, then updates the series and finally cancels
it. The messages reatest2 receives are saved (MIME incl. the text/calendar part) to the output directory so that
cal_compare_ics.py can compare them with ex-cal's own export. Only the two lab test accounts are mailed.

usage: cal_send_series.py [outdir]   (default: tests/live/out/cal)
"""
import datetime
import os
import re
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from cal_lab import Lab, attr, ok, tag, tags  # noqa: E402

TAG = time.strftime("%H%M%S")
SUBJECT = f"calaudit {TAG}"


def folder_items(lab, folder, subject):
    x = lab.call(f'''<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape>
      <t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/><t:FieldURI FieldURI="item:ItemClass"/></t:AdditionalProperties></m:ItemShape>
      <m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/>
      <t:Constant Value="{subject}"/></t:Contains></m:Restriction>
      <m:ParentFolderIds><t:DistinguishedFolderId Id="{folder}"/></m:ParentFolderIds></m:FindItem>''')
    out = []
    for blk in re.findall(r"<t:(?:Message|MeetingRequest|MeetingResponse|MeetingCancellation|CalendarItem)\b.*?</t:(?:Message|MeetingRequest|MeetingResponse|MeetingCancellation|CalendarItem)>", x, re.S):
        out.append((attr(blk, "ItemId", "Id"), attr(blk, "ItemId", "ChangeKey"), tag(blk, "ItemClass"), tag(blk, "Subject")))
    return out


EXT = [("Meeting", 38, "Integer", "MeetingType"), ("Meeting", 1, "SystemTime", "AttendeeCriticalChange"),
       ("Meeting", 26, "SystemTime", "OwnerCriticalChange"), ("Appointment", 33281, "Integer", "AppointmentSequence"),
       ("Appointment", 33284, "Integer", "ChangeHighlight"), ("Meeting", 10, "Boolean", "IsException"),
       ("Meeting", 3, "Binary", "GlobalObjectId"), ("Meeting", 35, "Binary", "CleanGlobalObjectId"),
       ("Appointment", 33282, "SystemTime", "AppointmentSequenceTime")]


def ext_props(lab, item_id):
    """Meeting-related named properties of a message, as {name: value}."""
    fields = "".join(f'<t:ExtendedFieldURI DistinguishedPropertySetId="{ps}" PropertyId="{pid}" PropertyType="{ty}"/>' for ps, pid, ty, _ in EXT)
    x = lab.call(f'''<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{fields}</t:AdditionalProperties></m:ItemShape>
      <m:ItemIds><t:ItemId Id="{item_id}"/></m:ItemIds></m:GetItem>''')
    out = {}
    for blk in re.findall(r"<t:ExtendedProperty>.*?</t:ExtendedProperty>", x, re.S):
        pid = attr(blk, "ExtendedFieldURI", "PropertyId")
        for ps, i, ty, name in EXT:
            if str(i) == pid:
                out[name] = tag(blk, "Value")
    return out


def mime_of(lab, item_id):
    x = lab.call(f'''<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:IncludeMimeContent>true</t:IncludeMimeContent></m:ItemShape>
      <m:ItemIds><t:ItemId Id="{item_id}"/></m:ItemIds></m:GetItem>''')
    import base64
    return base64.b64decode(tag(x, "MimeContent"))


SEEN = set()
SAVED = []


def collect(att, label, out, timeout=45):
    """Saves the messages that arrived since the last call (the Calendar Attendant deletes superseded ones, so
    every step is collected right away)."""
    end = time.time() + timeout
    got = 0
    while time.time() < end and not got:
        time.sleep(3)
        for iid, ck, cls, subj in folder_items(att, "inbox", SUBJECT):
            if iid in SEEN:
                continue
            SEEN.add(iid)
            name = f"{len(SAVED):02d}_{label}_{(cls or 'x').replace('.', '_')}.eml"
            open(os.path.join(out, name), "wb").write(mime_of(att, iid))
            import json
            json.dump(ext_props(att, iid), open(os.path.join(out, name[:-4] + ".props.json"), "w"), indent=1)
            SAVED.append(name)
            got += 1
            print("  saved", name, "|", subj)
    time.sleep(2)


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "out", "cal")
    os.makedirs(out, exist_ok=True)
    org, att = Lab("reatest1"), Lab("reatest2")
    start = datetime.date.today() + datetime.timedelta(days=(7 - datetime.date.today().weekday()) % 7 + 7)  # a Monday
    x = org.call(f'''<m:CreateItem SendMeetingInvitations="SendToAllAndSaveCopy"><m:Items><t:CalendarItem>
      <t:Subject>{SUBJECT}</t:Subject><t:Body BodyType="Text">series body</t:Body>
      <t:ReminderIsSet>true</t:ReminderIsSet><t:ReminderMinutesBeforeStart>15</t:ReminderMinutesBeforeStart>
      <t:Start>{start}T09:00:00</t:Start><t:End>{start}T10:00:00</t:End><t:IsAllDayEvent>false</t:IsAllDayEvent>
      <t:LegacyFreeBusyStatus>Busy</t:LegacyFreeBusyStatus><t:Location>Room A</t:Location>
      <t:Recurrence><t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday Wednesday</t:DaysOfWeek></t:WeeklyRecurrence>
      <t:NumberedRecurrence><t:StartDate>{start}</t:StartDate><t:NumberOfOccurrences>6</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence>
      <t:RequiredAttendees><t:Attendee><t:Mailbox><t:EmailAddress>{att.smtp}</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees>
      <t:StartTimeZone Id="W. Europe Standard Time"/><t:EndTimeZone Id="W. Europe Standard Time"/>
      </t:CalendarItem></m:Items></m:CreateItem>''')
    print("create:", "ok" if ok(x) else x[:600])
    if not ok(x):
        return 1
    master = (attr(x, "ItemId", "Id"), attr(x, "ItemId", "ChangeKey"))
    collect(att, "request", out)

    def refresh():
        g = org.call(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{master[0]}"/></m:ItemIds></m:GetItem>')
        return attr(g, "ItemId", "Id"), attr(g, "ItemId", "ChangeKey")

    # One occurrence: new subject and time.
    master = refresh()
    x = org.call(f'''<m:UpdateItem ConflictResolution="AlwaysOverwrite" SendMeetingInvitationsOrCancellations="SendToAllAndSaveCopy"><m:ItemChanges><t:ItemChange>
      <t:OccurrenceItemId RecurringMasterId="{master[0]}" ChangeKey="{master[1]}" InstanceIndex="3"/>
      <t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:CalendarItem><t:Subject>{SUBJECT} moved</t:Subject></t:CalendarItem></t:SetItemField>
      <t:SetItemField><t:FieldURI FieldURI="calendar:Start"/><t:CalendarItem><t:Start>{start + datetime.timedelta(days=7)}T14:00:00</t:Start></t:CalendarItem></t:SetItemField>
      <t:SetItemField><t:FieldURI FieldURI="calendar:End"/><t:CalendarItem><t:End>{start + datetime.timedelta(days=7)}T15:00:00</t:End></t:CalendarItem></t:SetItemField>
      </t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>''')
    print("exception:", "ok" if ok(x) else x[:800])
    collect(att, "exception", out)
    # One occurrence deleted.
    master = refresh()
    x = org.call(f'''<m:DeleteItem DeleteType="MoveToDeletedItems" SendMeetingCancellations="SendToAllAndSaveCopy"><m:ItemIds>
      <t:OccurrenceItemId RecurringMasterId="{master[0]}" ChangeKey="{master[1]}" InstanceIndex="5"/></m:ItemIds></m:DeleteItem>''')
    print("delete occurrence:", "ok" if ok(x) else x[:800])
    collect(att, "delocc", out)
    # Series update: location.
    master = refresh()
    x = org.call(f'''<m:UpdateItem ConflictResolution="AlwaysOverwrite" SendMeetingInvitationsOrCancellations="SendToAllAndSaveCopy"><m:ItemChanges><t:ItemChange>
      <t:ItemId Id="{master[0]}" ChangeKey="{master[1]}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="calendar:Location"/>
      <t:CalendarItem><t:Location>Room B</t:Location></t:CalendarItem></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>''')
    print("series update:", "ok" if ok(x) else x[:800])
    collect(att, "update", out)
    master = refresh()
    x = org.call(f'''<m:DeleteItem DeleteType="MoveToDeletedItems" SendMeetingCancellations="SendToAllAndSaveCopy"><m:ItemIds>
      <t:ItemId Id="{master[0]}" ChangeKey="{master[1]}"/></m:ItemIds></m:DeleteItem>''')
    print("cancel series:", "ok" if ok(x) else x[:800])
    collect(att, "cancel", out)
    # Clean up (hard delete) in both mailboxes.
    for lab in (org, att):
        for folder in ("inbox", "calendar", "sentitems", "deleteditems"):
            for iid, ck, cls, subj in folder_items(lab, folder, SUBJECT):
                lab.call(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')
    return 0


if __name__ == "__main__":
    sys.exit(main())
