"""Live comparison: the RRULE / EXDATE / DTSTART text the lab Exchange writes for each recurrence pattern.

reatest1 invites reatest2 to one series per pattern (the only mail sent); the iCalendar part of the request in
reatest2's inbox is read and its RRULE printed. The expected strings are pinned in
crates/ex-cal/tests/exchange_ical.rs. Items are removed afterwards.
usage: cal_rrule_export.py
"""
import base64
import datetime
import email
import os
import re
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from cal_lab import Lab, attr, ok, tag  # noqa: E402
import cal_send_series as base  # noqa: E402

START = datetime.date.today() + datetime.timedelta(days=(7 - datetime.date.today().weekday()) % 7 + 21)  # a Monday

PATTERNS = {
    "daily":            ('<t:DailyRecurrence><t:Interval>2</t:Interval></t:DailyRecurrence>', 'N5'),
    "weekly":           ('<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday Friday</t:DaysOfWeek><t:FirstDayOfWeek>Monday</t:FirstDayOfWeek></t:WeeklyRecurrence>', 'N6'),
    "weekly-biweekly":  ('<t:WeeklyRecurrence><t:Interval>2</t:Interval><t:DaysOfWeek>Tuesday</t:DaysOfWeek></t:WeeklyRecurrence>', 'E'),
    "monthly-day":      ('<t:AbsoluteMonthlyRecurrence><t:Interval>1</t:Interval><t:DayOfMonth>15</t:DayOfMonth></t:AbsoluteMonthlyRecurrence>', 'N4'),
    "monthly-day31":    ('<t:AbsoluteMonthlyRecurrence><t:Interval>1</t:Interval><t:DayOfMonth>31</t:DayOfMonth></t:AbsoluteMonthlyRecurrence>', 'N4'),
    "monthly-nth":      ('<t:RelativeMonthlyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Tuesday</t:DaysOfWeek><t:DayOfWeekIndex>Second</t:DayOfWeekIndex></t:RelativeMonthlyRecurrence>', 'N4'),
    "monthly-last":     ('<t:RelativeMonthlyRecurrence><t:Interval>3</t:Interval><t:DaysOfWeek>Friday</t:DaysOfWeek><t:DayOfWeekIndex>Last</t:DayOfWeekIndex></t:RelativeMonthlyRecurrence>', 'N4'),
    "monthly-weekday":  ('<t:RelativeMonthlyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Weekday</t:DaysOfWeek><t:DayOfWeekIndex>First</t:DayOfWeekIndex></t:RelativeMonthlyRecurrence>', 'N4'),
    "yearly":           ('<t:AbsoluteYearlyRecurrence><t:DayOfMonth>20</t:DayOfMonth><t:Month>March</t:Month></t:AbsoluteYearlyRecurrence>', 'N3'),
    "yearly-feb29":     ('<t:AbsoluteYearlyRecurrence><t:DayOfMonth>29</t:DayOfMonth><t:Month>February</t:Month></t:AbsoluteYearlyRecurrence>', 'N3'),
    "yearly-nth":       ('<t:RelativeYearlyRecurrence><t:DaysOfWeek>Thursday</t:DaysOfWeek><t:DayOfWeekIndex>Fourth</t:DayOfWeekIndex><t:Month>November</t:Month></t:RelativeYearlyRecurrence>', 'N3'),
}


def range_xml(code):
    if code == "E":
        return f'<t:EndDateRecurrence><t:StartDate>{START}</t:StartDate><t:EndDate>{START + datetime.timedelta(days=120)}</t:EndDate></t:EndDateRecurrence>'
    if code.startswith("N"):
        return f'<t:NumberedRecurrence><t:StartDate>{START}</t:StartDate><t:NumberOfOccurrences>{code[1:]}</t:NumberOfOccurrences></t:NumberedRecurrence>'
    return f'<t:NoEndRecurrence><t:StartDate>{START}</t:StartDate></t:NoEndRecurrence>'


def main():
    lab, att = Lab("reatest1"), Lab("reatest2")
    made = []
    tagid = time.strftime("%H%M%S")
    for name, (pattern, rng) in PATTERNS.items():
        subj = f"calrrule {tagid} {name}"
        x = lab.call(f'''<m:CreateItem SendMeetingInvitations="SendToAllAndSaveCopy"><m:Items><t:CalendarItem>
          <t:Subject>{subj}</t:Subject><t:Start>{START}T09:00:00</t:Start><t:End>{START}T10:00:00</t:End>
          <t:Recurrence>{pattern}{range_xml(rng)}</t:Recurrence>
          <t:RequiredAttendees><t:Attendee><t:Mailbox><t:EmailAddress>{att.smtp}</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees>
          <t:StartTimeZone Id="W. Europe Standard Time"/><t:EndTimeZone Id="W. Europe Standard Time"/></t:CalendarItem></m:Items></m:CreateItem>''')
        if not ok(x):
            print(f"{name:18} create failed: {tag(x, 'MessageText')}")
            continue
        made.append(subj)
        base.SUBJECT = subj
        got = None
        for _ in range(20):
            time.sleep(3)
            items = base.folder_items(att, "inbox", subj)
            if items:
                got = items[0]
                break
        if not got:
            print(f"{name:18} not delivered")
            continue
        msg = email.message_from_bytes(base.mime_of(att, got[0]))
        ics = ""
        for p in msg.walk():
            if p.get_content_type() == "text/calendar":
                ics = p.get_payload(decode=True).decode("utf-8", "replace")
        ics = re.sub(r"\r?\n ", "", ics)
        lines = [l for l in ics.splitlines() if re.match(r"(RRULE|EXDATE|DTSTART|X-MICROSOFT-CDO-INSTTYPE)", l)]
        print(f"{name:18} " + " | ".join(lines))
    for subj in made:
        for l in (lab, att):
            for folder in ("inbox", "calendar", "sentitems", "deleteditems"):
                for iid, ck, cls, sj in base.folder_items(l, folder, subj):
                    l.call(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')


if __name__ == "__main__":
    main()
