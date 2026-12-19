#!/usr/bin/env python3
"""Changes, deletes and adds source items in the lab mailbox reatest1 (for the incremental-pass test).

    tests/e2e/.venv/bin/python crates/ex-migrate/tests/lab/change_lab.py
"""
import datetime as dt
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
os.environ.setdefault("POPULATE_AS_LIB", "1")
import urllib3
from exchangelib import Account, Configuration, Credentials, DELEGATE, NTLM, Message, Mailbox, CalendarItem
from exchangelib.protocol import BaseProtocol, NoVerifyHTTPAdapter

urllib3.disable_warnings()
BaseProtocol.HTTP_ADAPTER_CLS = NoVerifyHTTPAdapter
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))))
URL = os.environ.get("LAB_EWS", "https://192.0.2.104/EWS/Exchange.asmx")


def pw(addr):
    for line in open(os.path.join(ROOT, "analysis/raw/lab-credentials.txt")):
        p = line.rstrip("\r\n").split("\t")
        if p[0].lower() == addr:
            return p[1]


a = Account("reatest1@contoso.com", config=Configuration(service_endpoint=URL, credentials=Credentials("CONTOSO\\reatest1", pw("reatest1@contoso.com")), auth_type=NTLM),
            autodiscover=False, access_type=DELEGATE)
# change: mark an unread mail read, flag another, retitle a meeting
m = a.inbox.get(subject__startswith="Seed mail 03")
m.is_read = True
m.save(update_fields=["is_read"])
m = a.inbox.get(subject__startswith="Seed mail 06")
m.categories = ["Green category"]
m.save(update_fields=["categories"])
c = a.calendar.get(subject="Seed: Planning meeting")
c.location = "Room 7 (changed)"
c.subject = "Seed: Planning meeting (updated)"
c.save(update_fields=["location", "subject"])
# delete: one mail, one contact
a.inbox.get(subject__startswith="Seed mail 10").delete()
for x in a.contacts.filter(display_name="Bob Builder"):
    x.delete()
# add: a new mail and a new task
Message(account=a, folder=a.inbox, subject="Seed mail 33: added after the first pass", body="new", to_recipients=[Mailbox(email_address="reatest1@contoso.com")]).save()
print("changes applied")
