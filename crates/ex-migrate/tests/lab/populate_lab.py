#!/usr/bin/env python3
"""Populates the lab Exchange mailbox reatest1 through EWS (as that user) with a varied data set for migration tests.

    tests/e2e/.venv/bin/python crates/ex-migrate/tests/lab/populate_lab.py [--force]

Reads the passwords from analysis/raw/lab-credentials.txt (never prints them). Mail is only ever exchanged between
reatest1 and reatest2. Idempotent: skips when the seed marker mail exists (use --force to add everything again).
"""
import base64
from decimal import Decimal
import datetime as dt
import os
import sys
import traceback
from email.message import EmailMessage
from email.utils import format_datetime

import urllib3
from exchangelib import (DELEGATE, NTLM, Account, Attendee, Body, CalendarItem, Configuration, Contact, Credentials, EWSDate, EWSDateTime,
                         EWSTimeZone, ExtendedProperty, FileAttachment, HTMLBody, Mailbox, Message, Task)
from exchangelib.folders import Folder, Notes
from exchangelib.items import SEND_ONLY_TO_ALL, SEND_TO_NONE, DistributionList
from exchangelib.properties import Member
from exchangelib.protocol import BaseProtocol, NoVerifyHTTPAdapter
from exchangelib.recurrence import NumberedPattern, DailyPattern, Recurrence, TaskRecurrence, WeeklyPattern

urllib3.disable_warnings()
BaseProtocol.HTTP_ADAPTER_CLS = NoVerifyHTTPAdapter

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))))
URL = os.environ.get("LAB_EWS", "https://192.0.2.104/EWS/Exchange.asmx")
USER1, USER2 = "reatest1@contoso.com", "reatest2@contoso.com"
FORCE = "--force" in sys.argv
ONLY = next((a.split("=", 1)[1].split(",") for a in sys.argv if a.startswith("--only=")), None)


def password(addr):
    with open(os.path.join(ROOT, "analysis/raw/lab-credentials.txt")) as f:
        for line in f:
            parts = line.rstrip("\r\n").split("\t")
            if parts[0].lower() == addr:
                return parts[1]
    raise SystemExit(f"no password for {addr}")


class MsgFlags(ExtendedProperty):
    property_tag = 0x0E07
    property_type = "Integer"


class DeliveryTime(ExtendedProperty):
    property_tag = 0x0E06
    property_type = "SystemTime"


class FlagStatus(ExtendedProperty):
    property_tag = 0x1090
    property_type = "Integer"


Message.register("msg_flags", MsgFlags)
Message.register("delivery_time", DeliveryTime)
Message.register("flag_status", FlagStatus)

TZ = EWSTimeZone("Europe/Berlin")
steps = []


def step(name):
    def wrap(fn):
        def run(*a, **k):
            if ONLY is not None and not any(name.startswith(o) for o in ONLY) and not name.startswith("folders"):
                return None
            try:
                r = fn(*a, **k)
                steps.append((name, True))
                print(f"ok    {name}")
                return r
            except Exception as e:  # noqa: BLE001
                steps.append((name, False))
                print(f"FAIL  {name}: {e!r}")
                traceback.print_exc(limit=3)
        return run
    return wrap


def account(addr):
    cfg = Configuration(service_endpoint=URL, credentials=Credentials(f"CONTOSO\\{addr.split('@')[0]}", password(addr)), auth_type=NTLM)
    return Account(primary_smtp_address=addr, config=cfg, autodiscover=False, access_type=DELEGATE)


def mime(subject, body, html=None, frm="Reatest Two <reatest2@contoso.com>", to="reatest1@contoso.com", date=None, attachments=(), extra_headers=None):
    m = EmailMessage()
    m["From"], m["To"], m["Subject"] = frm, to, subject
    m["Date"] = format_datetime(date or dt.datetime.now(dt.timezone.utc))
    for k, v in (extra_headers or {}).items():
        m[k] = v
    m.set_content(body)
    if html:
        m.add_alternative(html, subtype="html")
    for name, data, ctype in attachments:
        maintype, subtype = ctype.split("/")
        m.add_attachment(data, maintype=maintype, subtype=subtype, filename=name)
    return m.as_bytes()


def put(acct, folder, raw, read=True, flagged=False, categories=None, importance=None, received=None):
    msg = Message(account=acct, folder=folder, mime_content=raw, is_read=read, categories=categories, importance=importance)
    msg.msg_flags = 1 if read else 0
    if received:
        msg.delivery_time = EWSDateTime.from_datetime(received)
    if flagged:
        msg.flag_status = 2
    msg.save()
    return msg


def run():
    a1 = account(USER1)
    a2 = account(USER2)
    inbox = a1.inbox
    if not FORCE and ONLY is None and inbox.filter(subject__startswith="Seed mail 01").exists():
        print("seed data already present (use --force to add it again)")
        return
    now = dt.datetime.now(dt.timezone.utc).replace(microsecond=0)

    @step("folders")
    def folders():
        out = {}
        root = a1.root.tois
        def mk(parent, name, **kw):
            ex = [x for x in parent.children if x.name == name]
            if ex:
                return ex[0]
            fo = Folder(parent=parent, name=name, **kw); fo.save()
            return fo
        projects = mk(root, "Projects")
        y = mk(projects, "2026")
        q4 = mk(y, "Q4")
        kunden = mk(root, "Ärger & Übung")
        team = mk(root, "Team calendar", folder_class="IPF.Appointment")
        out.update(projects=projects, y2026=y, q4=q4, kunden=kunden, team=team)
        return out
    f = folders() or {}

    @step("mail: plain, html, non-ascii, attachments, flags, categories")
    def mails():
        n = 0
        for i in range(1, 11):
            put(a1, inbox, mime(f"Seed mail {i:02d}: plain text", f"Hello {i}\nThis is a plain mail.\n", date=now - dt.timedelta(days=i, hours=i)),
                read=(i % 3 != 0), received=now - dt.timedelta(days=i, hours=i)); n += 1
        for i in range(11, 16):
            html = f"<html><body><h1>Newsletter {i}</h1><p>Some <b>bold</b> and <a href='https://example.org/{i}'>a link</a>.</p><img src='cid:logo{i}'></body></html>"
            put(a1, inbox, mime(f"Seed mail {i:02d}: html", f"Newsletter {i} (text part)", html=html, date=now - dt.timedelta(days=i)), read=(i % 2 == 0)); n += 1
        subjects = ["Grüße aus Köln – Übergrößen & Ärger", "日本語のメール: テスト", "Emoji 🎉 party 🍕", "=?utf-8?q?Gr=C3=BC=C3=9Fe?= encoded subject", "Привет, мир"]
        for j, s in enumerate(subjects):
            put(a1, inbox, mime(f"Seed mail {16 + j:02d}: {s}", "Körper mit Umlauten: äöüß € – “Anführungszeichen”\n日本語\n", date=now - dt.timedelta(days=20 + j)), read=False); n += 1
        data = os.urandom(200 * 1024)
        big = os.urandom(3 * 1024 * 1024)
        inner = mime("Forwarded inner mail", "inner body")
        put(a1, inbox, mime("Seed mail 21: with attachments", "see attached", attachments=[("notes.txt", b"hello attachment\n", "text/plain"), ("data.bin", data, "application/octet-stream")]), read=True); n += 1
        put(a1, inbox, mime("Seed mail 22: big attachment", "3 MB attached", attachments=[("big.bin", big, "application/octet-stream")]), read=False); n += 1
        put(a1, inbox, mime("Seed mail 23: attached message", "a message is attached", attachments=[("inner.eml", inner, "message/rfc822")]), read=True); n += 1
        put(a1, inbox, mime("Seed mail 24: flagged", "follow up please"), read=False, flagged=True); n += 1
        put(a1, inbox, mime("Seed mail 25: categories + high importance", "important", extra_headers={"Importance": "high", "X-Priority": "1"}), read=False,
            categories=["Red category", "Projekt Ä"], importance="High"); n += 1
        put(a1, inbox, mime("Seed mail 26: low importance", "whenever", extra_headers={"Importance": "low"}), importance="Low", categories=["Blue category"]); n += 1
        if f:
            put(a1, f["projects"], mime("Seed mail 27: in Projects", "projects"), read=True); n += 1
            put(a1, f["y2026"], mime("Seed mail 28: in Projects/2026", "year"), read=False); n += 1
            put(a1, f["q4"], mime("Seed mail 29: in Projects/2026/Q4", "quarter"), read=True); n += 1
            put(a1, f["kunden"], mime("Seed mail 30: Ärger", "umlaut folder"), read=False); n += 1
        put(a1, a1.sent, mime("Seed mail 31: sent item", "I sent this", frm=USER1, to=USER2), read=True); n += 1
        put(a1, a1.trash, mime("Seed mail 32: deleted item", "gone", date=now - dt.timedelta(days=40)), read=True); n += 1
        print("      created", n, "messages")
    mails()

    @step("draft")
    def draft():
        Message(account=a1, folder=a1.drafts, subject="Seed draft: unfinished reply", body="Dear reatest2, I still need to", to_recipients=[Mailbox(email_address=USER2)]).save()
    draft()

    @step("calendar: single meeting with attendee, all-day, private")
    def cal_single():
        start = EWSDateTime(2026, 12, 8, 10, 0, tzinfo=TZ)
        m = CalendarItem(account=a1, folder=a1.calendar, subject="Seed: Planning meeting", start=start, end=start + dt.timedelta(hours=1), location="Room 4 / Teams",
                         body=HTMLBody("<html><body><p><b>Agenda</b></p><ul><li>Budget</li><li>Ärger</li></ul></body></html>"), reminder_minutes_before_start=30, categories=["Blue category"],
                         required_attendees=[Attendee(mailbox=Mailbox(email_address=USER2), response_type="Unknown")], legacy_free_busy_status="Busy")
        m.save(send_meeting_invitations=SEND_ONLY_TO_ALL)
        d = EWSDate(2026, 12, 24)
        CalendarItem(account=a1, folder=a1.calendar, subject="Seed: Company holiday (all day)", start=d, end=EWSDate(2026, 12, 25), is_all_day=True, legacy_free_busy_status="Free").save(send_meeting_invitations=SEND_TO_NONE)
        s2 = EWSDateTime(2026, 12, 11, 15, 0, tzinfo=TZ)
        CalendarItem(account=a1, folder=a1.calendar, subject="Seed: Doctor (private)", start=s2, end=s2 + dt.timedelta(minutes=45), sensitivity="Private", location="Praxis",
                     legacy_free_busy_status="OOF", reminder_minutes_before_start=60).save(send_meeting_invitations=SEND_TO_NONE)
        if f:
            s3 = EWSDateTime(2026, 12, 15, 9, 0, tzinfo=TZ)
            CalendarItem(account=a1, folder=f["team"], subject="Seed: Team offsite", start=s3, end=s3 + dt.timedelta(hours=8)).save(send_meeting_invitations=SEND_TO_NONE)
    cal_single()

    def series(subject, recurrence, start, modify_index, delete_index, attendee=True):
        item = CalendarItem(account=a1, folder=a1.calendar, subject=subject, start=start, end=start + dt.timedelta(minutes=30), location="Standing room", recurrence=recurrence,
                            body=Body("recurring body"), reminder_minutes_before_start=10, reminder_is_set=True,
                            required_attendees=[Attendee(mailbox=Mailbox(email_address=USER2), response_type="Unknown")] if attendee else None)
        ex = list(a1.calendar.filter(subject=subject))
        if ex:
            item = ex[0]
        else:
            item.save(send_meeting_invitations=SEND_ONLY_TO_ALL if attendee else SEND_TO_NONE)
        master = a1.calendar.get(id=item.id)
        occ = master.occurrence(index=modify_index)
        occ = a1.fetch([occ])
        occ = list(occ)[0]
        occ.subject = subject + " (moved)"
        occ.start = occ.start + dt.timedelta(hours=2)
        occ.end = occ.end + dt.timedelta(hours=2)
        occ.location = "Another room"
        occ.save(send_meeting_invitations=SEND_ONLY_TO_ALL if attendee else SEND_TO_NONE)
        master = a1.calendar.get(id=item.id)
        dele = list(a1.fetch([master.occurrence(index=delete_index)]))[0]
        dele.delete(send_meeting_cancellations=SEND_ONLY_TO_ALL if attendee else SEND_TO_NONE)

    @step("calendar: daily recurring meeting + modified + deleted occurrence (Europe/Berlin)")
    def cal_daily():
        s = EWSDateTime(2026, 12, 7, 8, 30, tzinfo=TZ)
        series("Seed: Daily standup", Recurrence(pattern=DailyPattern(interval=1), start=EWSDate(2026, 12, 7), number=10), s, 3, 5)
    cal_daily()

    @step("calendar: weekly recurring meeting + modified + deleted occurrence (Europe/Berlin)")
    def cal_weekly():
        s = EWSDateTime(2026, 12, 7, 14, 0, tzinfo=TZ)
        series("Seed: Weekly review", Recurrence(pattern=WeeklyPattern(interval=1, weekdays=[1, 3], first_day_of_week=1), start=EWSDate(2026, 12, 7), number=8), s, 2, 4)
    cal_weekly()

    @step("contacts (with photo)")
    def contacts():
        for old in a1.contacts.filter(display_name__in=["Anna Müller", "Bob Builder"]):
            old.delete()
        jpeg = base64.b64decode("/9j/4AAQSkZJRgABAQEASABIAAD/2wBDAP//////////////////////////////////////////////////////////////////////////////////////wgALCAABAAEBAREA/8QAFBABAAAAAAAAAAAAAAAAAAAAAP/aAAgBAQABPxA=")
        c = Contact(account=a1, folder=a1.contacts, given_name="Anna", surname="Müller", display_name="Anna Müller", company_name="ACME GmbH", job_title="CTO", department="Technik",
                    email_addresses=[], categories=["Business"])
        from exchangelib.indexed_properties import EmailAddress, PhoneNumber, PhysicalAddress
        c.email_addresses = [EmailAddress(email="anna@acme.example", label="EmailAddress1"), EmailAddress(email="anna.private@example.org", label="EmailAddress2")]
        c.phone_numbers = [PhoneNumber(label="MobilePhone", phone_number="+49 170 1234567"), PhoneNumber(label="BusinessPhone", phone_number="+49 30 555 0100")]
        c.physical_addresses = [PhysicalAddress(label="Business", street="Hauptstraße 1", city="Berlin", state="BE", zipcode="10115", country="Deutschland")]
        c.birthday = EWSDate(1985, 5, 17)
        c.body = "Notes about Anna\nsecond line"
        c.save()
        try:
            c.attach(FileAttachment(name="ContactPicture.jpg", content=jpeg, is_contact_photo=True, content_type="image/jpeg"))
        except Exception as e:  # noqa: BLE001
            print("      photo not attached:", e)
        for g, s, co in [("Bob", "Builder", "Construction Ltd"), ("Chloé", "Dupont", "Société Générale"), ("山田", "太郎", "株式会社")]:
            x = Contact(account=a1, folder=a1.contacts, given_name=g, surname=s, company_name=co, display_name=f"{g} {s}")
            x.email_addresses = [EmailAddress(email=f"{g.lower() if g.isascii() else 'x'}@example.org", label="EmailAddress1")]
            x.save()
    contacts()

    @step("distribution list")
    def dlist():
        DistributionList(account=a1, folder=a1.contacts, display_name="Seed: Test team", members=[Member(mailbox=Mailbox(email_address=USER2, name="reatest2", mailbox_type="OneOff")), Member(mailbox=Mailbox(email_address="extern@example.org", name="Extern", mailbox_type="OneOff"))]).save()
    dlist()

    @step("tasks (one recurring)")
    def tasks():
        if list(a1.tasks.filter(subject__startswith="Seed:")):
            for t in a1.tasks.filter(subject__startswith="Seed:"):
                t.delete()
        Task(account=a1, folder=a1.tasks, subject="Seed: Pay invoice", body="Invoice 4711", due_date=EWSDate(2026, 12, 20), importance="High",
             start_date=EWSDate(2026, 12, 10), percent_complete=Decimal(30), status="InProgress", categories=["Red category"]).save()
        Task(account=a1, folder=a1.tasks, subject="Seed: Done task", status="Completed", percent_complete=Decimal(100)).save()
        Task(account=a1, folder=a1.tasks, subject="Seed: Weekly report (recurring)", due_date=EWSDate(2026, 12, 11),
             start_date=EWSDate(2026, 12, 7),
             recurrence=TaskRecurrence(pattern=WeeklyPattern(interval=1, weekdays=[5], first_day_of_week=1), boundary=NumberedPattern(start=EWSDate(2026, 12, 11), number=6))).save()
    tasks()

    @step("note")
    def note():
        nf = a1.root.get_default_folder(Notes)
        Message(account=a1, folder=nf, item_class="IPM.StickyNote", subject="Seed: Buy milk", body="2 liters of milk\nand bread").save()
    note()

    @step("OOF settings")
    def oof():
        from exchangelib.settings import OofSettings
        a1.oof_settings = OofSettings(state=OofSettings.SCHEDULED, external_audience="Known", internal_reply="<html><body>Away until the new year (internal)</body></html>",
                                      external_reply="<html><body>Away (external)</body></html>", start=EWSDateTime(2026, 12, 23, 0, 0, tzinfo=EWSTimeZone("UTC")),
                                      end=EWSDateTime(2027, 1, 4, 0, 0, tzinfo=EWSTimeZone("UTC")))
    oof()
    ok = sum(1 for _, g in steps if g)
    print(f"{ok}/{len(steps)} steps ok")
    sys.exit(0 if ok == len(steps) else 1)


run()
