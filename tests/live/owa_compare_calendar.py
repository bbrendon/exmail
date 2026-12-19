#!/usr/bin/env python3
"""Differential OWA check of the calendar module: identical `service.svc` JSON requests to the lab Exchange SE (account reatest1)
and to a local exmail with equivalent seeded appointments, diffed after normalising.

Usage: tests/e2e/.venv/bin/python -I tests/live/owa_compare_calendar.py [--bin target/debug/exmail] [--only substr] [--save out.txt] [--show]

What it does (modelled on owa_compare_list.py): starts exmail with a throwaway store (mailboxes reatest1/reatest2@example.com),
seeds both mailboxes through EWS with appointments whose subject starts with "ZZOwaCal" (plain, all-day single and multi-day,
recurring daily/weekly/monthly/yearly with a modified and a deleted occurrence, a series that ended in the past, private,
tentative/free/OOF, with reminder, meeting as organizer and as attendee, cancelled, with attachment, in a second calendar folder,
across a DST change, in a zone other than the request zone), signs in to both OWAs with the forms logon and sends what the
client's calendar module sends: GetCalendarFolders, GetCalendarView for day/week/work week/month ranges in several request zones,
GetReminders, GetItem with the shapes FullCalendarItem / PartialCalendarItem, GetCalendarEvent and the calls of the module's load
(GetCalendarFolderConfiguration, GetCalendarSharingRecipientInfo, ...). Ids, change keys, instance keys, dates of creation and
the mailbox domain are normalised; only rows of the seeded appointments are compared (the lab calendar holds other items).
Lab credentials come from analysis/raw/lab-credentials.txt and are never printed. Everything seeded is deleted again at the end
(both sides, calendar items, the second folder, the meeting mail in reatest2's mailbox).
"""
import argparse
import difflib
import json
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
import ews_compare as ec  # noqa: E402
import owa_compare_list as ol  # noqa: E402

PREFIX = "ZZOwaCal"
SECOND = PREFIX + " Second"
FOLDER_XML = {"cal": '<t:DistinguishedFolderId Id="calendar"/>'}
TZ = {"utc": "UTC", "pst": "Pacific Standard Time", "cet": "W. Europe Standard Time", "jst": "Tokyo Standard Time"}


def esc(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def appt(title, start, end, tz="utc", body="", all_day=False, sens=None, busy=None, remind=None, loc=None, attendees=(), recur=None,
         attach=False, cats=(), end_tz=None):
    """The XML of a t:CalendarItem (children in schema order)."""
    x = f"<t:Subject>{PREFIX} {esc(title)}</t:Subject>"
    if sens:
        x += f"<t:Sensitivity>{sens}</t:Sensitivity>"
    if body:
        x += f'<t:Body BodyType="Text">{esc(body)}</t:Body>'
    if attach:
        x += '<t:Attachments><t:FileAttachment><t:Name>note.txt</t:Name><t:ContentType>text/plain</t:ContentType><t:Content>aGVsbG8=</t:Content></t:FileAttachment></t:Attachments>'
    if cats:
        x += "<t:Categories>" + "".join(f"<t:String>{c}</t:String>" for c in cats) + "</t:Categories>"
    if remind is not None:
        x += f"<t:ReminderIsSet>true</t:ReminderIsSet><t:ReminderMinutesBeforeStart>{remind}</t:ReminderMinutesBeforeStart>"
    else:
        x += "<t:ReminderIsSet>false</t:ReminderIsSet>"
    x += f"<t:Start>{start}</t:Start><t:End>{end}</t:End><t:IsAllDayEvent>{'true' if all_day else 'false'}</t:IsAllDayEvent>"
    if busy:
        x += f"<t:LegacyFreeBusyStatus>{busy}</t:LegacyFreeBusyStatus>"
    if loc:
        x += f"<t:Location>{esc(loc)}</t:Location>"
    if attendees:
        x += "<t:RequiredAttendees>" + "".join(f"<t:Attendee><t:Mailbox><t:EmailAddress>{a}</t:EmailAddress></t:Mailbox></t:Attendee>" for a in attendees) + "</t:RequiredAttendees>"
    if recur:
        x += f"<t:Recurrence>{recur}</t:Recurrence>"
    x += f'<t:StartTimeZone Id="{TZ[tz]}"/><t:EndTimeZone Id="{TZ[end_tz or tz]}"/>'
    return f"<t:CalendarItem>{x}</t:CalendarItem>"


def numbered(pattern, start_date, n):
    return f"{pattern}<t:NumberedRecurrence><t:StartDate>{start_date}</t:StartDate><t:NumberOfOccurrences>{n}</t:NumberOfOccurrences></t:NumberedRecurrence>"


DAILY = lambda d, n: numbered("<t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence>", d, n)  # noqa: E731
WEEKLY = lambda d, n, days: numbered(f"<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>{days}</t:DaysOfWeek><t:FirstDayOfWeek>Monday</t:FirstDayOfWeek></t:WeeklyRecurrence>", d, n)  # noqa: E731
MONTHLY = lambda d, n, day: numbered(f"<t:AbsoluteMonthlyRecurrence><t:Interval>1</t:Interval><t:DayOfMonth>{day}</t:DayOfMonth></t:AbsoluteMonthlyRecurrence>", d, n)  # noqa: E731
YEARLY = lambda d, month, day: (f"<t:AbsoluteYearlyRecurrence><t:DayOfMonth>{day}</t:DayOfMonth><t:Month>{month}</t:Month></t:AbsoluteYearlyRecurrence>"  # noqa: E731
                                f"<t:NoEndRecurrence><t:StartDate>{d}</t:StartDate></t:NoEndRecurrence>")
ENDED = lambda d, e, days: (f"<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>{days}</t:DaysOfWeek><t:FirstDayOfWeek>Monday</t:FirstDayOfWeek></t:WeeklyRecurrence>"  # noqa: E731
                            f"<t:EndDateRecurrence><t:StartDate>{d}</t:StartDate><t:EndDate>{e}</t:EndDate></t:EndDateRecurrence>")

# (key, folder, xml builder(me, you), meeting) - dates are March 2027, far from the other seed data of the lab calendar.
SPECS = [
    ("plain", "cal", lambda me, you: appt("plain", "2027-03-03T10:00:00Z", "2027-03-03T11:00:00Z", body="plain body", loc="Room 1")),
    ("allday", "cal", lambda me, you: appt("allday", "2027-03-04T00:00:00Z", "2027-03-05T00:00:00Z", all_day=True, busy="Free")),
    ("allday_cet", "cal", lambda me, you: appt("allday cet", "2027-03-08T23:00:00Z", "2027-03-09T23:00:00Z", all_day=True, tz="cet")),
    ("multiday", "cal", lambda me, you: appt("multiday", "2027-03-08T00:00:00Z", "2027-03-11T00:00:00Z", all_day=True)),
    ("daily", "cal", lambda me, you: appt("daily", "2027-03-15T09:00:00Z", "2027-03-15T09:30:00Z", recur=DAILY("2027-03-15Z", 6), remind=10, loc="Standing room")),
    ("weekly", "cal", lambda me, you: appt("weekly", "2027-03-01T14:00:00Z", "2027-03-01T15:00:00Z", recur=WEEKLY("2027-03-01Z", 6, "Monday Wednesday"))),
    ("monthly", "cal", lambda me, you: appt("monthly", "2027-02-10T08:00:00Z", "2027-02-10T09:00:00Z", recur=MONTHLY("2027-02-10Z", 4, 10))),
    ("yearly", "cal", lambda me, you: appt("yearly", "2025-03-25T12:00:00Z", "2025-03-25T13:00:00Z", recur=YEARLY("2025-03-25Z", "March", 25))),
    ("ended", "cal", lambda me, you: appt("ended series", "2020-03-02T10:00:00Z", "2020-03-02T11:00:00Z", recur=ENDED("2020-03-02Z", "2020-06-01Z", "Monday"))),
    ("private", "cal", lambda me, you: appt("private", "2027-03-05T10:00:00Z", "2027-03-05T11:00:00Z", sens="Private")),
    ("tentative", "cal", lambda me, you: appt("tentative", "2027-03-05T12:00:00Z", "2027-03-05T13:00:00Z", busy="Tentative")),
    ("free", "cal", lambda me, you: appt("free", "2027-03-05T13:00:00Z", "2027-03-05T14:00:00Z", busy="Free")),
    ("oof", "cal", lambda me, you: appt("oof", "2027-03-05T14:00:00Z", "2027-03-05T15:00:00Z", busy="OOF")),
    ("reminder", "cal", lambda me, you: appt("reminder", "2027-03-06T09:00:00Z", "2027-03-06T10:00:00Z", remind=15, cats=("Red category",))),
    ("organizer", "cal", lambda me, you: appt("organizer", "2027-03-09T10:00:00Z", "2027-03-09T11:00:00Z", attendees=(you,), remind=5)),
    ("attach", "cal", lambda me, you: appt("attachment", "2027-03-10T10:00:00Z", "2027-03-10T11:00:00Z", attach=True)),
    ("second", "second", lambda me, you: appt("second folder", "2027-03-03T12:00:00Z", "2027-03-03T13:00:00Z")),
    ("dst", "cal", lambda me, you: appt("dst daily pst", "2027-03-11T17:00:00Z", "2027-03-11T18:00:00Z", tz="pst", recur=DAILY("2027-03-11Z", 7))),
    ("dst_single", "cal", lambda me, you: appt("dst single pst", "2027-03-14T16:00:00Z", "2027-03-14T17:00:00Z", tz="pst")),
    ("tokyo", "cal", lambda me, you: appt("tokyo", "2027-03-22T08:00:00Z", "2027-03-22T09:00:00Z", tz="jst")),
    ("cross", "cal", lambda me, you: appt("crosses month start", "2027-02-28T22:00:00Z", "2027-03-01T02:00:00Z")),
    ("endtz", "cal", lambda me, you: appt("start cet end pst", "2027-03-23T08:00:00Z", "2027-03-23T18:00:00Z", tz="cet", end_tz="pst")),
]

# ---------------------------------------------------------------- helpers


def ok(r):
    return 'ResponseClass="Success"' in r.text


def flat_text(r):
    return re.sub("<[^>]+>", " ", r.text)[:240]


def create(side, folder_xml, xml, invitations="SendToNone"):
    r = side.post(f'<m:CreateItem SendMeetingInvitations="{invitations}"><m:SavedItemFolderId>{folder_xml}</m:SavedItemFolderId><m:Items>{xml}</m:Items></m:CreateItem>')
    m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]*)"', r.text)
    return (m.group(1), m.group(2)) if m and ok(r) else (None, flat_text(r))


def find_all(side, folder_xml, prefix=PREFIX):
    """[(subject, id, changekey)] of the calendar items whose subject starts with prefix (the series masters, not occurrences)."""
    r = side.post(f'<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape>'
                  f'<m:IndexedPageItemView MaxEntriesReturned="500" Offset="0" BasePoint="Beginning"/>'
                  f'<m:Restriction><t:Contains ContainmentMode="Prefixed" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/><t:Constant Value="{prefix}"/></t:Contains></m:Restriction>'
                  f'<m:ParentFolderIds>{folder_xml}</m:ParentFolderIds></m:FindItem>')
    return [(m.group(3), m.group(1), m.group(2)) for m in re.finditer(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]*)"/>.*?<t:Subject>([^<]*)</t:Subject>', r.text, re.S)]


def occurrences(side, folder_xml, subject, start, end):
    r = side.post(f'<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/><t:FieldURI FieldURI="calendar:Start"/></t:AdditionalProperties></m:ItemShape>'
                  f'<m:CalendarView StartDate="{start}" EndDate="{end}"/><m:ParentFolderIds>{folder_xml}</m:ParentFolderIds></m:FindItem>')
    out = []
    for blk in re.findall(r"<t:CalendarItem>.*?</t:CalendarItem>", r.text, re.S):
        if f"<t:Subject>{subject}</t:Subject>" in blk:
            m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]*)"', blk)
            s = re.search(r"<t:Start>([^<]+)</t:Start>", blk)
            out.append((s.group(1), m.group(1), m.group(2)))
    return sorted(out)


def seed(side, other, me, you, log):
    """Seeds reatest1's calendar. `other` is reatest2's session. Returns {key: item id} (masters / single items)."""
    ids = {}
    r = side.post(f'<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderId><m:Folders><t:CalendarFolder><t:DisplayName>{SECOND}</t:DisplayName></t:CalendarFolder></m:Folders></m:CreateFolder>')
    m = re.search(r'<t:FolderId Id="([^"]+)"', r.text)
    if not m:
        log(f"{side.name}: second calendar folder not created: {flat_text(r)}")
    FOLDER_XML["second"] = f'<t:FolderId Id="{m.group(1)}"/>' if m else FOLDER_XML["cal"]
    side.vars["second"] = FOLDER_XML["second"]
    for key, folder, build in SPECS:
        inv = "SendToAllAndSaveCopy" if key == "organizer" else "SendToNone"
        iid, info = create(side, FOLDER_XML[folder], build(me, you), inv)
        if iid:
            ids[key] = iid
        else:
            log(f"{side.name}/{key}: create failed: {info}")
        time.sleep(0.3)
    # a modified and a deleted occurrence of the daily series (the 17th is moved and renamed, the 18th is deleted)
    occ = occurrences(side, FOLDER_XML["cal"], f"{PREFIX} daily", "2027-03-15T00:00:00Z", "2027-03-22T00:00:00Z")
    if len(occ) >= 4:
        iid, ck = occ[2][1], occ[2][2]
        u = side.post(f'<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly" SendMeetingInvitationsOrCancellations="SendToNone"><m:ItemChanges><t:ItemChange><t:ItemId Id="{iid}" ChangeKey="{ck}"/><t:Updates>'
                      f'<t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:CalendarItem><t:Subject>{PREFIX} daily moved</t:Subject></t:CalendarItem></t:SetItemField>'
                      f'<t:SetItemField><t:FieldURI FieldURI="calendar:Start"/><t:CalendarItem><t:Start>2027-03-17T13:00:00Z</t:Start></t:CalendarItem></t:SetItemField>'
                      f'<t:SetItemField><t:FieldURI FieldURI="calendar:End"/><t:CalendarItem><t:End>2027-03-17T14:00:00Z</t:End></t:CalendarItem></t:SetItemField>'
                      f'</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
        if not ok(u):
            log(f"{side.name}/daily exception: {flat_text(u)}")
        d = side.post(f'<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone"><m:ItemIds><t:ItemId Id="{occ[3][1]}"/></m:ItemIds></m:DeleteItem>')
        if not ok(d):
            log(f"{side.name}/daily deleted occurrence: {flat_text(d)}")
    else:
        log(f"{side.name}: the daily series has {len(occ)} occurrences in the week, no exception made")
    # a meeting the other mailbox organizes (reatest1 is the attendee), then one that is cancelled afterwards
    for key, title in (("attendee", "attendee"), ("cancelled", "cancelled")):
        r = other.post(f'<m:CreateItem SendMeetingInvitations="SendToAllAndSaveCopy"><m:SavedItemFolderId><t:DistinguishedFolderId Id="calendar"/></m:SavedItemFolderId><m:Items>'
                       + appt(title, "2027-03-12T10:00:00Z" if key == "attendee" else "2027-03-12T12:00:00Z", "2027-03-12T11:00:00Z" if key == "attendee" else "2027-03-12T13:00:00Z", attendees=(me,), remind=10)
                       + "</m:Items></m:CreateItem>")
        m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]*)"', r.text)
        if not (ok(r) and m):
            log(f"{side.name}/{key}: send from other failed: {flat_text(r)}")
            continue
        end = time.time() + 90
        while time.time() < end:
            got = [x for x in find_all(side, FOLDER_XML["cal"], f"{PREFIX} {title}") if x[0] == f"{PREFIX} {title}"]
            if got:
                ids[key] = got[0][1]
                break
            time.sleep(2)
        else:
            log(f"{side.name}/{key}: the meeting did not reach the calendar in 90 s")
        if key == "cancelled" and key in ids:
            c = other.post(f'<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:CancelCalendarItem><t:ReferenceItemId Id="{m.group(1)}" ChangeKey="{m.group(2)}"/></t:CancelCalendarItem></m:Items></m:CreateItem>')
            if not ok(c):
                log(f"{side.name}/cancelled: cancel failed: {flat_text(c)}")
            time.sleep(20)
    return ids


def sweep(side):
    """Deletes what this tool seeded: calendar items with the subject prefix (all calendar folders it made), the second
    folder, the meeting mail. Other tools may use the lab concurrently, so nothing else is touched."""
    folders = [FOLDER_XML["cal"]]
    r = side.post('<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="folder:DisplayName"/></t:AdditionalProperties></m:FolderShape>'
                  '<m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>')
    mine = [m.group(1) for m in re.finditer(r'<t:FolderId Id="([^"]+)"[^>]*/>\s*<t:DisplayName>' + re.escape(SECOND) + "</t:DisplayName>", r.text)]
    for fid in mine:
        folders.append(f'<t:FolderId Id="{fid}"/>')
    for fx in folders + [f'<t:DistinguishedFolderId Id="{n}"/>' for n in ("inbox", "sentitems", "deleteditems", "drafts")]:
        for subject, iid, ck in find_all(side, fx, PREFIX) + find_all(side, fx, "Canceled: " + PREFIX) + find_all(side, fx, "Canceled:" + PREFIX):
            d = side.post(f'<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')
            if not ok(d):
                print(f"WARN {side.name}: delete of a seeded item failed: {flat_text(d)}", file=sys.stderr)
    for fid in mine:
        side.post(f'<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{fid}"/></m:FolderIds></m:DeleteFolder>')


def left_over(side):
    """Counts of seeded items still in the calendar folders / inbox of a side (the final check)."""
    n = 0
    for fx in (FOLDER_XML["cal"], '<t:DistinguishedFolderId Id="inbox"/>', '<t:DistinguishedFolderId Id="deleteditems"/>', '<t:DistinguishedFolderId Id="sentitems"/>'):
        n += len(find_all(side, fx, PREFIX))
    r = side.post('<m:FindFolder Traversal="Shallow"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="folder:DisplayName"/></t:AdditionalProperties></m:FolderShape>'
                  '<m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>')
    return n + r.text.count(SECOND)


# ---------------------------------------------------------------- normalisation
# Rows are keyed by their subject; items the lab calendar holds for other reasons are dropped.
DROP_KEYS = {"InstanceKey", "EntityExtractionResult"}


def is_seeded(subject):
    """A subject this tool made; an attendee's copy of a cancelled meeting is `Canceled: <subject>`."""
    subject = str(subject)
    return subject.startswith(PREFIX) or subject.startswith("Canceled: " + PREFIX)


def seeded_only(o):
    if isinstance(o, dict):
        for k, x in list(o.items()):
            if k in ("Items", "Reminders") and isinstance(x, list) and x and all(isinstance(i, dict) and "Subject" in i for i in x):
                o[k] = [i for i in x if is_seeded(i.get("Subject", ""))]
            else:
                seeded_only(x)
    elif isinstance(o, list):
        for x in o:
            seeded_only(x)
    return o


def flat(v, path, out):
    if isinstance(v, dict):
        for k, x in sorted(v.items()):
            if k in ol.ID_KEYS and isinstance(x, str):
                out.append((f"{path}/{k}", "<id>"))
            elif k in ol.OPAQUE_KEYS | DROP_KEYS and isinstance(x, str):
                out.append((f"{path}/{k}", "<opaque>" if x else "''"))
            elif k in ("UID", "SeriesId", "CleanGlobalObjectId") and isinstance(x, str):
                out.append((f"{path}/{k}", "<uid>" if x else "''"))
            elif k in ("DateTimeCreated", "LastModifiedTime", "DateTimeReceived") and isinstance(x, str):
                out.append((f"{path}/{k}", "<date>"))
            elif k in ("SharedOwnerEmailAddress",) and isinstance(x, str):
                out.append((f"{path}/{k}", re.sub(r"@(contoso\.com|example\.com)\b", "@<dom>", x, flags=re.I)))
            elif k == "EmailAddress" and isinstance(x, str) and x.startswith("/O="):
                out.append((f"{path}/{k}", "<legacyDN>"))
            else:
                flat(x, f"{path}/{k}", out)
    elif isinstance(v, list):
        keyed = bool(v) and all(isinstance(x, dict) and is_seeded(x.get("Subject", "")) for x in v)
        if keyed:
            subjects = [f"{x['Subject']}@{x.get('Start', '')}" for x in v]
            out.append((f"{path}/<order>", json.dumps(subjects)))
            for i, x in enumerate(v):
                flat(x, f"{path}[{subjects[i]}]", out)
        else:
            named = bool(v) and all(isinstance(x, dict) and ("CalendarName" in x or "DisplayName" in x) for x in v)
            for i, x in enumerate(v):
                label = x.get("CalendarName") or x.get("DisplayName") if named else i
                flat(x, f"{path}[{label}]", out)
    else:
        if isinstance(v, str):
            v = re.sub(r"@(contoso\.com|example\.com)\b", "@<dom>", v, flags=re.I)
            v = v.replace("REA Test reatest1", "<owner>")
            v = re.sub(r"[0-9A-Fa-f]{24,}", "<hex>", v)
        out.append((path, json.dumps(v, ensure_ascii=False)))


# ---------------------------------------------------------------- the client's calls
def view_body(folder, start, end, folder_ck=None):
    base = {"__type": "FolderId:#Exchange", "Id": folder}
    if folder_ck:
        base["ChangeKey"] = folder_ck
    return {"CalendarId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": base}, "RangeStart": start, "RangeEnd": end}


def ztc(zone):
    return {"__type": "TimeZoneContext:#Exchange", "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": zone}}


VIEWS = [  # (label, RangeStart, RangeEnd): the ranges the client sends for day / week / work week / month (6-week grid)
    ("day 2027-03-03", "2027-03-03T00:00:00.001", "2027-03-04T00:00:00.000"),
    ("day 2027-03-05", "2027-03-05T00:00:00.001", "2027-03-06T00:00:00.000"),
    ("week 2027-02-28", "2027-02-28T00:00:00.001", "2027-03-07T00:00:00.000"),
    ("week 2027-03-07", "2027-03-07T00:00:00.001", "2027-03-14T00:00:00.000"),
    ("week 2027-03-14", "2027-03-14T00:00:00.001", "2027-03-21T00:00:00.000"),
    ("workweek 2027-03-15", "2027-03-15T00:00:00.001", "2027-03-20T00:00:00.000"),
    ("month 2027-03", "2027-02-28T00:00:00.001", "2027-04-11T00:00:00.000"),
    ("month 2027-03 Z", "2027-02-28T00:00:00.001Z", "2027-04-11T00:00:00.000Z"),
    ("ended series 2020-04", "2020-03-29T00:00:00.001", "2020-05-10T00:00:00.000"),
    ("year before the series 2019", "2019-01-01T00:00:00.001", "2019-12-31T00:00:00.000"),
    ("far future 2035", "2035-01-01T00:00:00.001", "2035-02-01T00:00:00.000"),
    ("yearly 2028", "2028-03-19T00:00:00.001", "2028-04-01T00:00:00.000"),
]
ZONES = [("UTC", "utc"), ("Pacific Standard Time", "pst"), ("W. Europe Standard Time", "cet")]


def build_cases(cal, second):
    """cal / second: {'Id','ChangeKey'} of the calendars of the side (from its own GetCalendarFolders)."""
    cs = [("GetCalendarFolders", "GetCalendarFolders", None, {})]
    for zone, zl in ZONES:
        for label, a, b in VIEWS:
            if zone != "UTC" and not label.startswith(("month 2027-03", "week 2027-03-07", "week 2027-03-14", "day 2027-03-03")):
                continue
            cs.append((f"GetCalendarView {label} [{zl}]", "GetCalendarView", zone, view_body(cal["Id"], a, b, cal["ChangeKey"])))
    cs.append(("GetCalendarView month second folder [utc]", "GetCalendarView", "UTC", view_body(second["Id"], "2027-02-28T00:00:00.001", "2027-04-11T00:00:00.000", second["ChangeKey"])))
    cs.append(("GetCalendarView month no ChangeKey [utc]", "GetCalendarView", "UTC", view_body(cal["Id"], "2027-02-28T00:00:00.001", "2027-04-11T00:00:00.000")))
    cs.append(("GetCalendarView month distinguished calendar [utc]", "GetCalendarView", "UTC",
               {"CalendarId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"}},
                "RangeStart": "2027-02-28T00:00:00.001", "RangeEnd": "2027-04-11T00:00:00.000"}))
    cs.append(("GetCalendarView end before start [utc]", "GetCalendarView", "UTC", view_body(cal["Id"], "2027-04-11T00:00:00.000", "2027-02-28T00:00:00.001", cal["ChangeKey"])))
    cs.append(("GetCalendarView bad folder id [utc]", "GetCalendarView", "UTC", view_body("AAAA", "2027-02-28T00:00:00.001", "2027-04-11T00:00:00.000")))
    for label, end in (("reminders week", "2027-03-08T00:00:00"), ("reminders to 2027-03-31", "2027-03-31T00:00:00")):
        cs.append((f"GetReminders {label}", "GetReminders", "UTC", {"EndTime": end, "MaxItems": 0}))
    cs.append(("GetReminders All begin", "GetReminders", "UTC", {"BeginTime": "2027-03-01T00:00:00", "EndTime": "2027-03-31T00:00:00", "MaxItems": 100, "ReminderType": 0}))
    # the module's load calls and the form's (the wrapper actions take `request` at the top of the JSON, not Header / Body)
    fid = {"__type": "FolderId:#Exchange", "Id": cal["Id"]}
    cs += [
        ("GetCalendarFolderConfiguration", "GetCalendarFolderConfiguration", "UTC", {"__raw": {"request": {"__type": "GetCalendarFolderConfigurationRequest:#Exchange", "FolderId": fid}}}),
        ("GetCalendarSharingRecipientInfo", "GetCalendarSharingRecipientInfo", "UTC", {"__raw": {"request": {"__type": "GetCalendarSharingRecipientInfoRequest:#Exchange",
            "EmailAddresses": ["reatest2@{DOMAIN}"], "CalendarId": {"Id": cal["Id"], "ChangeKey": cal["ChangeKey"]}}}}),
        ("GetCalendarSharingPermissions", "GetCalendarSharingPermissions", "UTC", {"__raw": {"request": {"__type": "GetCalendarSharingPermissionsRequest:#Exchange",
            "CalendarId": {"Id": cal["Id"], "ChangeKey": cal["ChangeKey"]}}}}),
        ("GetCalendarSharingRecipientInfo external and unknown", "GetCalendarSharingRecipientInfo", "UTC", {"__raw": {"request": {"EmailAddresses": ["someone@gmail.com", "nobody@{DOMAIN}"]}}}),
        ("GetCalendarSharingRecipientInfo self without calendar", "GetCalendarSharingRecipientInfo", "UTC", {"__raw": {"request": {"EmailAddresses": ["reatest1@{DOMAIN}"]}}}),
        ("GetCalendarSharingRecipientInfo bad address", "GetCalendarSharingRecipientInfo", "UTC", {"__raw": {"request": {"EmailAddresses": ["notanaddress"]}}}),
        ("GetCalendarSharingPermissions second calendar", "GetCalendarSharingPermissions", "UTC", {"__raw": {"request": {"CalendarId": {"Id": second["Id"], "ChangeKey": second["ChangeKey"]}}}}),
        ("GetCalendarFolderConfiguration second calendar", "GetCalendarFolderConfiguration", "UTC", {"__raw": {"request": {"__type": "GetCalendarFolderConfigurationRequest:#Exchange", "FolderId": {"__type": "FolderId:#Exchange", "Id": second["Id"]}}}}),
        ("GetCalendarFolderConfiguration bad id", "GetCalendarFolderConfiguration", "UTC", {"__raw": {"request": {"__type": "GetCalendarFolderConfigurationRequest:#Exchange", "FolderId": {"__type": "FolderId:#Exchange", "Id": "AAAA"}}}}),
        ("GetCalendarProcessing", "GetCalendarProcessing", "UTC", {}),
        ("GetMailboxCalendarConfiguration", "GetMailboxCalendarConfiguration", "UTC", {}),
        ("GetCalendarNotification", "GetCalendarNotification", "UTC", {}),
        ("GetBirthdayCalendarView", "GetBirthdayCalendarView", "UTC", {"StartRange": "2027-02-28T00:00:00.001", "EndRange": "2027-04-11T00:00:00.000"}),
        ("GetCalendarFeeds", "GetCalendarFeeds", "UTC", {"PageId": 0, "Locale": "en-US"}),
        ("GetCalendarFeedsLanguagesAndRegions", "GetCalendarFeedsLanguagesAndRegions", "UTC", {"Locale": "en-US"}),
        ("GetHolidayCalendars", "GetHolidayCalendars", "UTC", {}),
        ("GetRoomLists", "GetRoomLists", "UTC", {}),
        ("PerformReminderAction (none)", "PerformReminderAction", "UTC", {"ReminderItemActions": []}),
    ]
    return cs


KEYS_OPEN = ["plain", "allday", "daily", "weekly", "organizer", "attendee", "private", "attach", "reminder", "yearly"]
OPEN_SHAPES = ["FullCalendarItem", "PartialCalendarItem"]


def open_cases(ids_for, occ_for):
    cs = []
    for key in KEYS_OPEN:
        for sh in OPEN_SHAPES:
            cs.append((f"GetItem {sh} {key}", "GetItem", "UTC", ("item", key, sh)))
        cs.append((f"GetCalendarEvent {key}", "GetCalendarEvent", "UTC", ("event", key, None)))
    for key in ("daily", "weekly"):   # an occurrence is opened by its occurrence id, the master by the master id
        cs.append((f"GetItem FullCalendarItem occurrence of {key}", "GetItem", "UTC", ("occ", key, "FullCalendarItem")))
        cs.append((f"GetCalendarEvent occurrence of {key}", "GetCalendarEvent", "UTC", ("occevent", key, None)))
    # the reminder pop-up's actions on seeded items (they change the reminders of the seeded items only), then what the reminders look like
    cs.append(("PerformReminderAction dismiss single", "PerformReminderAction", "UTC", ("remact", "reminder", "Dismiss")))
    cs.append(("PerformReminderAction snooze single", "PerformReminderAction", "UTC", ("remact", "organizer", "Snooze")))
    cs.append(("PerformReminderAction dismiss occurrence", "PerformReminderAction", "UTC", ("remocc", "daily", "Dismiss")))
    cs.append(("PerformReminderAction snooze occurrence", "PerformReminderAction", "UTC", ("remocc", "daily", "Snooze")))
    cs.append(("PerformReminderAction without a change key", "PerformReminderAction", "UTC", ("remnock", "attendee", "Dismiss")))
    cs.append(("GetReminders after the actions", "GetReminders", "UTC", {"EndTime": "2027-03-31T00:00:00", "MaxItems": 0}))
    cs.append(("GetItem FullCalendarItem reminder after the actions", "GetItem", "UTC", ("item", "reminder", "FullCalendarItem")))
    cs.append(("GetItem FullCalendarItem organizer after the actions", "GetItem", "UTC", ("item", "organizer", "FullCalendarItem")))
    return cs


def change_key(owa, iid):
    """ChangeKey of an item as the client has it from the last read."""
    st, js = owa.call("GetItem", {"ItemShape": {"BaseShape": "IdOnly"}, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": iid}]})
    try:
        return js["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ItemId"]["ChangeKey"]
    except (KeyError, IndexError, TypeError):
        return ""


def item_body(spec, ids, occs, owa=None):
    kind, key, shape = spec
    if kind in ("remact", "remocc", "remnock"):
        iid = ids.get(key) if kind in ("remact", "remnock") else occs.get(key)
        if not iid:
            return None
        ck = "" if kind == "remnock" else change_key(owa, iid)
        act = {"__type": "ReminderItemAction:#Exchange", "ActionType": 1 if shape == "Snooze" else 0, "ItemId": {"__type": "ItemId:#Exchange", "Id": iid, "ChangeKey": ck}}
        if shape == "Snooze":
            act["NewReminderTime"] = "2027-03-09T09:58:00" if key == "organizer" else "2027-03-16T08:55:00"
        return {"ReminderItemActions": [act]}
    if kind in ("item", "occ"):
        iid = ids.get(key) if kind == "item" else occs.get(key)
        if not iid:
            return None
        return {"ItemShape": dict(ol.ITEM_SHAPE, BodyType="HTML", FilterHtmlContent=True, BlockExternalImagesIfSenderUntrusted=True, AddBlankTargetToLinks=True,
                                  ClientSupportsIrm=True, InlineImageUrlTemplate="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAEALAAAAAABAAEAAAIBTAA7",
                                  FilterInlineSafetyTips=True, MaximumBodySize=2097152, MaximumRecipientsToReturn=20, CssScopeClassName="rps_x"),
                "ShapeName": shape, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": iid}]}
    iid = ids.get(key) if kind == "event" else occs.get(key)
    if not iid:
        return None
    return {"EventIds": [{"__type": "ItemId:#Exchange", "Id": iid}], "ItemShape": dict(ol.ITEM_SHAPE, BaseShape="Default")}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(ROOT, "target", "debug", "exmail"))
    ap.add_argument("--only", default=None)
    ap.add_argument("--save", default=None)
    ap.add_argument("--show", action="store_true", help="print both normalised answers of the selected cases")
    ap.add_argument("--raw", default=None, help="write the raw (un-normalised) JSON answers of the selected cases to this file")
    ap.add_argument("--check-lab", action="store_true", help="delete anything this tool seeded in the lab, list what is left, and exit")
    ap.add_argument("--local-only", action="store_true", help="do not touch the lab (no diff; prints the local answers with --show)")
    a = ap.parse_args()
    import warnings
    warnings.filterwarnings("ignore")
    lab = lab2 = None
    lowa = None
    if a.check_lab:
        from requests_ntlm import HttpNtlmAuth
        lab = ec.lab_side()
        u2, p2 = ol.lab_credentials("reatest2")
        lab2 = ec.Side("lab2", ec.LAB_EWS, HttpNtlmAuth(u2, p2), u2)
        for sd in (lab, lab2):
            sweep(sd)
            print(f"{sd.name}: seeded items left after the sweep: {left_over(sd)}")
        return
    if not a.local_only:
        upn, pw = ol.lab_credentials()
        lab = ec.lab_side()
        from requests_ntlm import HttpNtlmAuth
        u2, p2 = ol.lab_credentials("reatest2")
        lab2 = ec.Side("lab2", ec.LAB_EWS, HttpNtlmAuth(u2, p2), u2)
    srv = None
    problems, out = [], []
    raw_out = {}
    total = 0
    tmp = None
    try:
        srv, ports = ol.start_local(a.bin)
        loc = ec.Side("local", f"https://127.0.0.1:{ports['https']}/EWS/Exchange.asmx", ("reatest1@example.com", "Secret-1"), "reatest1@example.com")
        loc2 = ec.Side("local2", loc.url, ("reatest2@example.com", "Secret-1"), "reatest2@example.com")
        sides = {}
        if lab:
            sweep(lab)
            sweep(lab2)
            lab_ids = seed(lab, lab2, lab.smtp, lab2.smtp, problems.append)
            lab_second = FOLDER_XML["second"]
            lowa = ol.Owa("lab", ol.LAB_BASE, upn, pw)
            sides["lab"] = dict(owa=lowa, ids=lab_ids, side=lab, second=lab_second)
        loc_ids = seed(loc, loc2, loc.smtp, loc2.smtp, problems.append)
        loc_second = FOLDER_XML["second"]
        xowa = ol.Owa("local", f"https://127.0.0.1:{ports['https']}", loc.smtp, "Secret-1")
        sides["local"] = dict(owa=xowa, ids=loc_ids, side=loc, second=loc_second)
        # per side: its own calendar folder ids (what the client reads from GetCalendarFolders), occurrence ids of the series
        for name, s in sides.items():
            st, js = s["owa"].call("GetCalendarFolders", {})
            s["folders"] = js
            ents = [e for g in js.get("CalendarGroups", []) for e in g.get("Calendars", [])]
            dflt = [e for e in ents if e.get("IsDefaultCalendar")]
            sec = [e for e in ents if str(e.get("CalendarName", "")).startswith(PREFIX)]
            if not dflt:
                problems.append(f"{name}: GetCalendarFolders has no default calendar")
                dflt = ents[:1] or [{"CalendarFolderId": {"Id": "", "ChangeKey": ""}}]
            s["cal"] = dflt[0]["CalendarFolderId"]
            s["sec"] = sec[0]["CalendarFolderId"] if sec else {"Id": "", "ChangeKey": ""}
            s["occ"] = {}
            for key in ("daily", "weekly"):
                oc = occurrences(s["side"], FOLDER_XML["cal"], f"{PREFIX} {key}", "2027-03-01T00:00:00Z", "2027-03-31T00:00:00Z")
                if oc:
                    s["occ"][key] = oc[1][1] if len(oc) > 1 else oc[0][1]
        cases = build_cases(sides["local"]["cal"], sides["local"]["sec"])
        cases += open_cases(None, None)
        for name, action, zone, body in cases:
            if a.only and a.only.lower() not in name.lower():
                continue
            res = []
            for sd in ("lab", "local"):
                if sd == "lab" and a.local_only:
                    continue
                s = sides[sd]
                if isinstance(body, tuple):
                    b = item_body(body, s["ids"], s["occ"], s["owa"])
                    if b is None:
                        break
                elif action in ("GetCalendarView", "GetCalendarFolderConfiguration", "GetCalendarSharingRecipientInfo", "GetCalendarSharingPermissions") and body:
                    b = json.loads(json.dumps(body))
                    ids_to_fix = {sides["local"]["cal"]["Id"]: s["cal"]["Id"], sides["local"]["sec"]["Id"]: s["sec"]["Id"]}
                    txt = json.dumps(b)
                    for k, v in ids_to_fix.items():
                        txt = txt.replace(k, v)
                    for k, v in ((sides["local"]["cal"]["ChangeKey"], s["cal"]["ChangeKey"]), (sides["local"]["sec"]["ChangeKey"], s["sec"]["ChangeKey"])):
                        if k:
                            txt = txt.replace(k, v)
                    b = json.loads(txt)
                else:
                    b = body
                if "{DOMAIN}" in json.dumps(b):
                    b = json.loads(json.dumps(b).replace("{DOMAIN}", "contoso.com" if sd == "lab" else "example.com"))
                st, js = safe_call(s["owa"], action, b, zone)
                if a.raw:
                    raw_out.setdefault(name, {})[sd] = {"status": st, "body": json.loads(json.dumps(js))}
                js = seeded_only(js)
                lines = []
                flat(js, "", lines)
                lines = [(p, v) for p, v in lines if "/Header/ServerVersionInfo" not in p]
                res.append((st, lines))
            if a.local_only and res:
                res.insert(0, (0, []))
            if len(res) < 2:
                continue
            la = [f"{p} = {v}" for p, v in res[0][1]]
            lb = [f"{p} = {v}" for p, v in res[1][1]]
            if a.show:
                print(f"=== {name} (lab {res[0][0]} / local {res[1][0]})")
                for tag, ls in (("LAB", la), ("LOCAL", lb)):
                    print("--- " + tag)
                    for l in ls:
                        print("  " + l[:220])
            d = [l for l in difflib.unified_diff(la, lb, "lab", "local", lineterm="", n=0) if not l.startswith(("---", "+++", "@@"))]
            if res[0][0] != res[1][0]:
                d.insert(0, f"HTTP status lab={res[0][0]} local={res[1][0]}")
            if d:
                total += len(d)
                out.append(f"### {name}  ({len(d)} differing lines)\n" + "\n".join("  " + x[:300] for x in d[:60]))
            else:
                out.append(f"### {name}  identical ({len(la)} lines)")
        # the actions of the module that exmail answers with 404 (read from the local server's log)
        missing = sorted(set(re.findall(r"OWA service action not implemented \(404\) action=(\w+)", open(ol_log_path(srv), errors="replace").read()))) if ol_log_path(srv) else []
        out.append("\nActions answered 404 \"OWA service action not implemented\" by exmail during this run: " + (", ".join(missing) or "none"))
    finally:
        left = {}
        for side in (lab, lab2):
            if side is None:
                continue
            try:
                sweep(side)
                if side is lab:
                    left[side.name] = left_over(side)
            except Exception as e:  # noqa: BLE001
                print(f"WARN cleanup {side.name}: {e}", file=sys.stderr)
        if left:
            out.append(f"\nSeeded items left in the lab after the cleanup: {left}")
        if srv:
            srv.terminate()
            srv.wait()
    if a.raw:
        with open(a.raw, "w", encoding="utf-8") as fh:
            json.dump(raw_out, fh, indent=1, sort_keys=True)
    text = "\n".join(out) + f"\n\nTotal differing lines: {total}\n" + ("\nSeed problems:\n" + "\n".join(problems) + "\n" if problems else "")
    if a.save:
        open(a.save, "w", encoding="utf-8").write(text)
    print(text)


def ol_log_path(srv):
    """exmail.log of the local server started by owa_compare_list.start_local (its scratch dir is the cwd-independent one of the process args)."""
    try:
        cfg = srv.args[srv.args.index("-c") + 1]
    except (ValueError, IndexError, AttributeError):
        return None
    return os.path.join(os.path.dirname(cfg), "exmail.log")


def call_with_zone(owa, action, body, zone):
    """OWA call with the request's TimeZoneContext (the calendar calls are body-header services)."""
    req = {"__type": f"{action}JsonRequest:#Exchange",
           "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013", "TimeZoneContext": ztc(zone or "UTC")},
           "Body": dict({"__type": f"{action}Request:#Exchange"}, **(body or {}))}
    if body and "__raw" in body:
        req = body["__raw"]
    if action == "GetCalendarFolders":
        req = {}
    r = owa.s.post(f"{owa.base}/owa/service.svc?action={action}&EP=1", data=json.dumps(req).encode(),
                   headers={"X-OWA-CANARY": owa.canary, "Action": action, "Content-Type": "application/json; charset=utf-8",
                            "X-OWA-ActionName": action + "Rec", "X-OWA-ActionId": "1", "X-Requested-With": "XMLHttpRequest"}, timeout=90)
    try:
        return r.status_code, r.json()
    except ValueError:
        return r.status_code, {"_text": r.text[:200]}


def safe_call(owa, action, body, zone):
    """call_with_zone that turns a dropped connection into an answer of its own (the comparison goes on, the cleanup still runs)."""
    try:
        return call_with_zone(owa, action, body, zone)
    except Exception as e:  # noqa: BLE001
        return -1, {"_error": type(e).__name__}


if __name__ == "__main__":
    main()
