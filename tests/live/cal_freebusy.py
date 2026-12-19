"""Live comparison: GetUserAvailability MergedFreeBusy digits for each busy type and interval handling.

reatest1 gets five one-hour items on one future day (Free, Tentative, Busy, OOF, WorkingElsewhere, no attendees, no
mail); the merged string of that day (30 minute slots from 08:00 UTC) is read back and checked against the digits
ex_cal::busy::merged_free_busy writes (0 free, 1 tentative, 2 busy, 3 OOF, WorkingElsewhere 0). The interval
limits (5..1440) are probed with 4 and 1441 minutes. The items are removed at the end.
"""
import datetime
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from cal_lab import Lab, attr, ok, tag  # noqa: E402

_d = datetime.date.today() + datetime.timedelta(days=30)
DAY = _d + datetime.timedelta(days=(5 - _d.weekday()) % 7)  # a Saturday, away from the lab series of the other scripts
TYPES = ["Free", "Tentative", "Busy", "OOF", "WorkingElsewhere"]
EXPECT = {"Free": "0", "Tentative": "1", "Busy": "2", "OOF": "3", "WorkingElsewhere": "0"}


def availability(lab, interval):
    return lab.call(f'''<m:GetUserAvailabilityRequest><t:TimeZone><t:Bias>0</t:Bias>
      <t:StandardTime><t:Bias>0</t:Bias><t:Time>03:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>10</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:StandardTime>
      <t:DaylightTime><t:Bias>0</t:Bias><t:Time>02:00:00</t:Time><t:DayOrder>1</t:DayOrder><t:Month>3</t:Month><t:DayOfWeek>Sunday</t:DayOfWeek></t:DaylightTime></t:TimeZone>
      <m:MailboxDataArray><t:MailboxData><t:Email><t:Address>{lab.smtp}</t:Address></t:Email><t:AttendeeType>Required</t:AttendeeType><t:ExcludeConflicts>false</t:ExcludeConflicts></t:MailboxData></m:MailboxDataArray>
      <t:FreeBusyViewOptions><t:TimeWindow><t:StartTime>{DAY}T08:00:00</t:StartTime><t:EndTime>{DAY}T18:00:00</t:EndTime></t:TimeWindow>
      <t:MergedFreeBusyIntervalInMinutes>{interval}</t:MergedFreeBusyIntervalInMinutes><t:RequestedView>MergedOnly</t:RequestedView></t:FreeBusyViewOptions>
      </m:GetUserAvailabilityRequest>''')


def main():
    lab = Lab("reatest1")
    ids = []
    for i, t in enumerate(TYPES):
        h = 8 + 2 * i
        x = lab.call(f'''<m:CreateItem SendMeetingInvitations="SendToNone"><m:Items><t:CalendarItem><t:Subject>calfb {t}</t:Subject>
          <t:Start>{DAY}T{h:02d}:00:00Z</t:Start><t:End>{DAY}T{h + 1:02d}:00:00Z</t:End><t:LegacyFreeBusyStatus>{t}</t:LegacyFreeBusyStatus></t:CalendarItem></m:Items></m:CreateItem>''')
        if not ok(x):
            print(t, "create failed", tag(x, "MessageText"))
            continue
        ids.append(attr(x, "ItemId", "Id"))
    try:
        x = availability(lab, 30)
        merged = tag(x, "MergedFreeBusy")
        print("MergedFreeBusy(30) =", merged)
        # each type has the hour [08+2i, 09+2i) = two 30 minute slots, then one free hour (two slots)
        want = "".join(EXPECT[t] * 2 + "00" for t in TYPES)
        print("expected          =", want, "MATCH" if merged == want else "DIFFERENT")
        for iv in (4, 5, 1440, 1441):
            try:
                x = availability(lab, iv)
                print(f"interval {iv}: accepted", (tag(x, "MergedFreeBusy") or "")[:12])
            except RuntimeError as e:
                print(f"interval {iv}: rejected ({e})")
    finally:
        for i in ids:
            lab.call(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')


if __name__ == "__main__":
    main()
