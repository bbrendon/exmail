#!/usr/bin/env python3
"""Recurring appointments over MAPI: the lab Exchange against exmail, for the same EWS-created series.

For every pattern an EWS CreateItem makes a recurring appointment (no attendees, nothing is sent), then MAPI
(GetPropertiesAll on the message in the Calendar folder) shows what Outlook would read: PidLidAppointmentRecur and the
properties Exchange derives from the recurrence. Series with a deleted and a modified occurrence are included.
Everything created is deleted again.

Usage:
  tests/e2e/.venv/bin/python tests/live/mapi_recur.py --lab [--case NAME ...] [--raw]     (reatest1 only)
  tests/e2e/.venv/bin/python tests/live/mapi_recur.py --local BIN
  both flags: run both and print the diff of the normalized lines.
--raw prints the property values unnormalized (hex of the blobs), for capturing test vectors.
Credentials are read from analysis/raw/lab-credentials.txt by mapi_diff.py and never printed.
"""
import argparse
import datetime
import difflib
import os
import re
import struct
import sys
import time

import requests

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mapi_diff as md  # noqa: E402
from mapi_wire import *  # noqa: E402,F401,F403

NS = ('xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" '
      'xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"')
START = datetime.date.today() + datetime.timedelta(days=(7 - datetime.date.today().weekday()) % 7 + 21)  # a Monday, three weeks out
TZ = "W. Europe Standard Time"

PATTERNS = {
    "daily": ('<t:DailyRecurrence><t:Interval>2</t:Interval></t:DailyRecurrence>', "N5"),
    "weekly": ('<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday Friday</t:DaysOfWeek><t:FirstDayOfWeek>Monday</t:FirstDayOfWeek></t:WeeklyRecurrence>', "N6"),
    "biweekly": ('<t:WeeklyRecurrence><t:Interval>2</t:Interval><t:DaysOfWeek>Tuesday</t:DaysOfWeek></t:WeeklyRecurrence>', "E"),
    "monthly": ('<t:AbsoluteMonthlyRecurrence><t:Interval>1</t:Interval><t:DayOfMonth>15</t:DayOfMonth></t:AbsoluteMonthlyRecurrence>', "N4"),
    "monthly31": ('<t:AbsoluteMonthlyRecurrence><t:Interval>2</t:Interval><t:DayOfMonth>31</t:DayOfMonth></t:AbsoluteMonthlyRecurrence>', "N4"),
    "monthly_nth": ('<t:RelativeMonthlyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Tuesday</t:DaysOfWeek><t:DayOfWeekIndex>Second</t:DayOfWeekIndex></t:RelativeMonthlyRecurrence>', "N4"),
    "monthly_last": ('<t:RelativeMonthlyRecurrence><t:Interval>3</t:Interval><t:DaysOfWeek>Friday</t:DaysOfWeek><t:DayOfWeekIndex>Last</t:DayOfWeekIndex></t:RelativeMonthlyRecurrence>', "N4"),
    "monthly_weekday": ('<t:RelativeMonthlyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Weekday</t:DaysOfWeek><t:DayOfWeekIndex>First</t:DayOfWeekIndex></t:RelativeMonthlyRecurrence>', "N4"),
    "yearly": ('<t:AbsoluteYearlyRecurrence><t:DayOfMonth>20</t:DayOfMonth><t:Month>March</t:Month></t:AbsoluteYearlyRecurrence>', "N3"),
    "yearly_nth": ('<t:RelativeYearlyRecurrence><t:DaysOfWeek>Thursday</t:DaysOfWeek><t:DayOfWeekIndex>Fourth</t:DayOfWeekIndex><t:Month>November</t:Month></t:RelativeYearlyRecurrence>', "N3"),
    "noend": ('<t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence>', "-"),
    "attendees": ('<t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence>', "N3"),
    "exceptions": ('<t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence>', "N6"),
}

PREFIX = "mrc"


def range_xml(code):
    if code == "E":
        return "<t:EndDateRecurrence><t:StartDate>%s</t:StartDate><t:EndDate>%s</t:EndDate></t:EndDateRecurrence>" % (START, START + datetime.timedelta(days=120))
    if code.startswith("N"):
        return "<t:NumberedRecurrence><t:StartDate>%s</t:StartDate><t:NumberOfOccurrences>%s</t:NumberOfOccurrences></t:NumberedRecurrence>" % (START, code[1:])
    return "<t:NoEndRecurrence><t:StartDate>%s</t:StartDate></t:NoEndRecurrence>" % START


class Ews:
    def __init__(self, url, auth):
        self.url = url
        self.s = requests.Session()
        self.s.verify = False
        self.s.auth = auth

    def call(self, body):
        env = ('<?xml version="1.0" encoding="utf-8"?><s:Envelope %s><s:Header><t:RequestServerVersion Version="Exchange2013_SP1"/></s:Header><s:Body>%s</s:Body></s:Envelope>' % (NS, body))
        r = self.s.post(self.url, data=env.encode(), headers={"Content-Type": "text/xml; charset=utf-8"}, timeout=60)
        if r.status_code != 200:
            raise RuntimeError("EWS HTTP %d %s" % (r.status_code, r.text[:200]))
        return r.text

    @staticmethod
    def ok(x):
        codes = re.findall(r'ResponseClass="(\w+)"', x)
        return bool(codes) and all(c == "Success" for c in codes)


def ews_for(target):
    if target.mode == "ntlm":
        from requests_ntlm import HttpNtlmAuth
        e = Ews(target.base + "/EWS/Exchange.asmx", HttpNtlmAuth(target.user, target.pw))
        e.other = "reatest2@contoso.com"
        return e
    e = Ews(target.base + "/EWS/Exchange.asmx", (target.user, target.pw))
    e.other = "bob@example.com"
    return e


def attendees_xml(name, ews):
    if name != "attendees":
        return ""
    other = ews.other
    return ('<t:RequiredAttendees><t:Attendee><t:Mailbox><t:EmailAddress>%s</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees>'
            '<t:OptionalAttendees><t:Attendee><t:Mailbox><t:EmailAddress>optional.person@example.org</t:EmailAddress></t:Mailbox></t:Attendee></t:OptionalAttendees>' % other)


def create_case(ews, name, subject, all_day=False):
    pattern, rng = PATTERNS[name]
    if all_day:
        times = "<t:Start>%sT00:00:00</t:Start><t:End>%sT00:00:00</t:End><t:IsAllDayEvent>true</t:IsAllDayEvent>" % (START, START + datetime.timedelta(days=1))
    else:
        times = "<t:Start>%sT08:00:00Z</t:Start><t:End>%sT09:30:00Z</t:End>" % (START, START)
    x = ews.call('<m:CreateItem SendMeetingInvitations="SendToNone"><m:Items><t:CalendarItem><t:Subject>%s</t:Subject>%s'
                 '<t:Location>room one</t:Location><t:Recurrence>%s%s</t:Recurrence>%s'
                 '<t:StartTimeZone Id="%s"/><t:EndTimeZone Id="%s"/></t:CalendarItem></m:Items></m:CreateItem>' % (subject, times, pattern, range_xml(rng), attendees_xml(name, ews), TZ, TZ))
    if not ews.ok(x):
        raise RuntimeError("create %s: %s" % (name, re.sub(r"<[^>]+>", " ", x)[:300]))
    return re.search(r'<t:ItemId Id="([^"]+)"', x).group(1)


def occurrences(ews, subject):
    x = ews.call('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="calendar:OriginalStart"/></t:AdditionalProperties></m:ItemShape>'
                 '<m:CalendarView StartDate="%sT00:00:00Z" EndDate="%sT00:00:00Z"/><m:ParentFolderIds><t:DistinguishedFolderId Id="calendar"/></m:ParentFolderIds></m:FindItem>' % (START - datetime.timedelta(days=1), START + datetime.timedelta(days=30)))
    out = []
    for item in re.findall(r"<t:CalendarItem>.*?</t:CalendarItem>", x, re.S):
        out.append(re.search(r'<t:ItemId Id="([^"]+)"', item).group(1))
    return out


def modify_exceptions(ews, subject):
    ids = occurrences(ews, subject)
    # CalendarView also returns other items; keep those that belong to this series (subject match through GetItem)
    mine = []
    for i in ids:
        x = ews.call('<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/><t:FieldURI FieldURI="calendar:Start"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="%s"/></m:ItemIds></m:GetItem>' % i)
        if "<t:Subject>%s</t:Subject>" % subject in x:
            mine.append((re.search(r"<t:Start>([^<]+)", x).group(1), i))
    mine.sort()
    if len(mine) < 5:
        raise RuntimeError("expected a series of occurrences, got %d" % len(mine))
    # delete the second occurrence, change the fourth (subject, location, time, busy)
    x = ews.call('<m:DeleteItem DeleteType="MoveToDeletedItems" SendMeetingCancellations="SendToNone"><m:ItemIds><t:ItemId Id="%s"/></m:ItemIds></m:DeleteItem>' % mine[1][1])
    if not ews.ok(x):
        raise RuntimeError("delete occurrence failed")
    day4 = mine[3][0][:10]
    x = ews.call('<m:UpdateItem ConflictResolution="AlwaysOverwrite" SendMeetingInvitationsOrCancellations="SendToNone"><m:ItemChanges><t:ItemChange><t:ItemId Id="%s"/><t:Updates>'
                 '<t:SetItemField><t:FieldURI FieldURI="item:Subject"/><t:CalendarItem><t:Subject>%s changed</t:Subject></t:CalendarItem></t:SetItemField>'
                 '<t:SetItemField><t:FieldURI FieldURI="calendar:Location"/><t:CalendarItem><t:Location>room two</t:Location></t:CalendarItem></t:SetItemField>'
                 '<t:SetItemField><t:FieldURI FieldURI="calendar:Start"/><t:CalendarItem><t:Start>%sT12:00:00Z</t:Start></t:CalendarItem></t:SetItemField>'
                 '<t:SetItemField><t:FieldURI FieldURI="calendar:End"/><t:CalendarItem><t:End>%sT13:00:00Z</t:End></t:CalendarItem></t:SetItemField>'
                 '<t:SetItemField><t:FieldURI FieldURI="calendar:LegacyFreeBusyStatus"/><t:CalendarItem><t:LegacyFreeBusyStatus>Tentative</t:LegacyFreeBusyStatus></t:CalendarItem></t:SetItemField>'
                 '</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>' % (mine[3][1], subject, day4, day4))
    if not ews.ok(x):
        raise RuntimeError("modify occurrence failed: " + re.sub(r"<[^>]+>", " ", x)[:300])


def delete_all(ews, subjects):
    for subj in subjects:
        x = ews.call('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape>'
                     '<m:RestrictionContains xmlns:m2="x"/></m:FindItem>') if False else None
    # find by subject prefix in the calendar folder (no CalendarView: masters only)
    x = ews.call('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/></t:AdditionalProperties></m:ItemShape>'
                 '<m:IndexedPageItemView MaxEntriesReturned="500" Offset="0" BasePoint="Beginning"/><m:ParentFolderIds><t:DistinguishedFolderId Id="calendar"/></m:ParentFolderIds></m:FindItem>')
    for item in re.findall(r"<t:CalendarItem>.*?</t:CalendarItem>", x, re.S):
        m = re.search(r"<t:Subject>([^<]*)</t:Subject>", item)
        if m and m.group(1).startswith(PREFIX + " "):
            i = re.search(r'<t:ItemId Id="([^"]+)"', item).group(1)
            ews.call('<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone"><m:ItemIds><t:ItemId Id="%s"/></m:ItemIds></m:DeleteItem>' % i)


# ---- MAPI reading ------------------------------------------------------------------------------------------------
def calendar_fid(s):
    j, c = s.open_folder(s.ipm)
    t = s.slot()
    code, _ = s.run(rop_get_hierarchy(j, t)).table_count(0x04)
    s.run(rop_set_columns(t, [T["PR_DISPLAY_NAME"], T["PR_FID"]])).skip_status(0x12)
    code, d = s.run(rop_query_rows(t, 100, 1)).query_rows([T["PR_DISPLAY_NAME"], T["PR_FID"]])
    s.free(t)
    s.free(j)
    for row in d["rows"]:
        if dict(row)[T["PR_DISPLAY_NAME"]] == "Calendar":
            return dict(row)[T["PR_FID"]]
    raise RuntimeError("no Calendar folder")


def names_of(s, slot, ids):
    rsp = s.run(rop_get_names_from_ids(slot, ids))
    idx, code = rsp.head(0x55)
    if code:
        return {}
    cnt = rsp.r.u16()
    res = {}
    for i in range(cnt):
        k = rsp.r.u8()
        if k == 0xFF:
            continue
        g = rsp.r.take(16)
        if k == 0:
            res[ids[i]] = "lid(%s:0x%04X)" % (g[:4][::-1].hex(), rsp.r.u32())
        else:
            ln = rsp.r.u8()
            res[ids[i]] = "name(%s)" % rsp.r.take(ln).decode("utf-16-le").rstrip("\0")
    return res


def open_recipients(s, fid, mid):
    """The recipient table OpenMessage returns: [(type, columns, [(tag, value)])]."""
    m = s.slot()
    rsp = s.run(rop_open_message(0, m, fid, mid))
    idx, code = rsp.head(0x03)
    if code:
        s.used.discard(m)
        return []
    r = rsp.r
    if os.environ.get('DBG'):
        print('OPEN', bytes(r.b).hex())
    r.u8()
    for _ in range(2):  # subject prefix and normalized subject (typed strings)
        k = r.u8()
        if k == 4:
            r.cstr16()
        elif k == 3:
            r.cstr8()
    r.u16()
    ncol = r.u16()
    cols = [r.u32() for _ in range(ncol)]
    rows = []
    for _ in range(r.u8()):
        rtype = r.u8()
        r.u16()
        r.u16()
        size = r.u16()
        sub = R(bytes(r.take(size)))
        flags = sub.u16()
        kind = flags & 7
        if kind == 1:
            sub.u8()
            sub.u8()
            sub.cstr8()
        uni = flags & 0x200
        for bit in (0x8, 0x10, 0x20):
            if flags & bit:
                (sub.cstr16 if uni else sub.cstr8)()
        sub.u16()
        rows.append((rtype, flags, read_row(sub, cols)))
    s.free(m)
    return rows


def read_items(s, fid, prefix):
    """{subject: [(tag, value) ...]} for the messages whose subject starts with the prefix."""
    f, c = s.open_folder(fid & 0xFFFFFFFFFFFFFFFF)
    if c:
        raise RuntimeError("cannot open the Calendar")
    t = s.slot()
    s.run(rop_get_contents(f, t, 0)).table_count(0x05)
    cols = [T["PR_SUBJECT"], T["PR_MID"]]
    s.run(rop_set_columns(t, cols)).skip_status(0x12)
    code, d = s.run(rop_query_rows(t, 200, 1)).query_rows(cols)
    s.free(t)
    out = {}
    for row in d["rows"]:
        r = dict(row)
        subj = r.get(T["PR_SUBJECT"])
        if not isinstance(subj, str) or not subj.startswith(prefix + " "):
            continue
        m, c = md.open_msg(s, fid & 0xFFFFFFFFFFFFFFFF, r[T["PR_MID"]] & 0xFFFFFFFFFFFFFFFF)
        if c:
            continue
        code, props = s.run(rop_get_props_all(m)).get_props_all()
        recips = open_recipients(s, fid, r[T["PR_MID"]] & 0xFFFFFFFFFFFFFFFF)
        ids = sorted({t >> 16 for t, _ in props if (t >> 16) >= 0x8000})
        nm = names_of(s, m, ids) if ids else {}
        out[subj] = [(t, v, nm.get(t >> 16)) for t, v in props]
        for n, (rtype, flags, row) in enumerate(recips):
            out[subj].append((0x7000_0000 | n, "type=%d flags=0x%04X %s" % (rtype, flags, "; ".join("0x%04X=%s" % (t >> 16, fmt_value(v, True)) for t, v in row)), "recipient%d" % n))
        s.free(m)
    s.free(f)
    return out


SKIP = {0x0E07, 0x6748, 0x6749, 0x674A, 0x67A4, 0x0FF9, 0x0FF6, 0x0FFF, 0x0E09, 0x65E0, 0x65E1, 0x65E2, 0x65E3, 0x3007, 0x3008, 0x0E06, 0x0E08, 0x0FFB, 0x300B, 0x3FF8, 0x3FF9, 0x3FFA, 0x3FFB, 0x3FFC, 0x3FFD, 0x0039, 0x0E12, 0x0E13}


def fmt_value(v, raw):
    if isinstance(v, str) and v.startswith("type="):
        return v
    if isinstance(v, tuple):
        if v[0] == "time":
            if raw:
                return "time(%s)" % datetime.datetime(1601, 1, 1).__add__(datetime.timedelta(microseconds=v[1] // 10)).isoformat()
            return "<time>"
        return v[0]
    if isinstance(v, (bytes, bytearray)):
        return "bin[%d %s]" % (len(v), bytes(v).hex()) if raw or len(v) <= 40 else "bin[%d]" % len(v)
    return repr(v)


def dump(items, raw):
    lines = []
    for subj in sorted(items):
        case = subj.split(" ")[1]
        lines.append("== " + case)
        rows = items[subj]
        for t, v, name in sorted(rows, key=lambda x: (x[2] or "", x[0])):
            if (t >> 16) in SKIP:
                continue
            label = name if name else "0x%04X/0x%04X" % (t >> 16, t & 0xFFFF)
            if name:
                label += "/0x%04X" % (t & 0xFFFF)
            lines.append("  %s = %s" % (label, fmt_value(v, raw)))
    return lines


def run(target, cases, raw, keep):
    ews = ews_for(target)
    subjects = {}
    delete_all(ews, [])
    try:
        for name in cases:
            subj = "%s %s" % (PREFIX, name)
            create_case(ews, name, subj)
            if name == "exceptions":
                modify_exceptions(ews, subj)
            subjects[name] = subj
        subj = "%s allday" % PREFIX
        create_case(ews, "weekly", subj, all_day=True)
        c = target.client()
        try:
            s = md.Sess(c, target.essdn)
            fid = calendar_fid(s)
            items = read_items(s, fid, PREFIX)
        finally:
            c.disconnect()
        return dump(items, raw)
    finally:
        if not keep:
            delete_all(ews, [])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lab", action="store_true")
    ap.add_argument("--local", metavar="BIN")
    ap.add_argument("--case", action="append")
    ap.add_argument("--lab-user", type=int, default=0, help="index of the lab account in lab-credentials.txt (0: reatest1, 1: reatest2)")
    ap.add_argument("--raw", action="store_true")
    ap.add_argument("--keep", action="store_true")
    ap.add_argument("--port", type=int, default=19443)
    a = ap.parse_args()
    cases = a.case or list(PATTERNS)
    res = {}
    if a.lab:
        res["lab"] = run(md.lab_target(a.lab_user), cases, a.raw, a.keep)
    if a.local:
        with md.LocalServer(a.local, a.port) as t:
            res["local"] = run(t, cases, a.raw, a.keep)
    if len(res) == 1:
        print("\n".join(next(iter(res.values()))))
    elif len(res) == 2:
        d = list(difflib.unified_diff(res["lab"], res["local"], "lab", "local", lineterm="", n=1))
        print("\n".join(d) if d else "SAME (%d lines)" % len(res["lab"]))
        sys.exit(1 if d else 0)


if __name__ == "__main__":
    main()
