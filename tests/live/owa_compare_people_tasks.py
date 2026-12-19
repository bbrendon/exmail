#!/usr/bin/env python3
"""Differential OWA check of the People and Tasks modules: identical `service.svc` JSON requests to the lab Exchange SE
(account reatest2) and to a local exmail with equivalent seeded contacts and tasks, diffed after normalising.

Usage: tests/e2e/.venv/bin/python -I tests/live/owa_compare_people_tasks.py [--bin target/debug/exmail] [--only substr] [--save out.txt]
           [--show] [--raw out.json] [--local-only] [--check-lab] [--scale N]

What it does (modelled on owa_compare_calendar.py): starts exmail with a throwaway store (mailboxes reatest1/reatest2@example.com),
seeds reatest2 on both sides through EWS (the lab's reatest1 is never written: another tool uses it; it is only the target of
directory searches and mail). Seeds carry the prefix "XPT" (contacts: display name / company / list name; tasks: subject; mail:
subject): name only, company only, e-mail only, several e-mails/phones/addresses, birthday, notes, photo, categories, an internal
(EX) address, duplicates, unicode names, a contact list (distribution list), a second contact folder, and tasks (not started,
in progress, overdue, completed, high importance, reminder, categories, recurring daily/weekly, body) plus a flagged message
for the To-Do view. It signs in to both OWAs with the forms logon and sends what the client's People module sends on opening and
using it (GetPeopleFilters, GetFavorites, GetFolder, FindPeople for the contact folders / mycontacts / directory / address lists
with sort, paging, seek and query strings, GetPersona, GetPersonaNotes/GetNotesForPersona, GetPersonaPhoto, the organization
hierarchy and group calls, link/unlink, favorites, contact folders, CreatePersona/UpdatePersona/DeletePersona) and what the Tasks
module sends (GetTaskFolders, FindItem with the TaskListItem shape and view filters TaskActive/TaskOverdue/TaskCompleted on
todosearch and the Tasks folder, GetItem with the task reading shape, CreateItem/UpdateItem/DeleteItem, completion of recurring
tasks, GetReminders). Ids, change keys, dates of creation and the mailbox domain are normalised; only rows of the seeded
items are compared. Lab credentials come from analysis/raw/lab-credentials.txt and are never printed. Everything seeded is deleted
at the end (both sides) and the tool reports the number of seeded items left (must be 0).
--scale N seeds N extra contacts in the local server only and times FindPeople (first page, search) in it.
"""
import argparse
import base64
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

PREFIX = "XPT"
SECOND = PREFIX + " Second Contacts"
SECOND_TASKS = PREFIX + " Second Tasks"
PNG = ol.PNG
ME = "reatest2"
OTHER = "reatest1"


def esc(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def ok(r):
    return 'ResponseClass="Success"' in r.text


def flat_text(r):
    return re.sub("<[^>]+>", " ", r.text)[:240]


# ---------------------------------------------------------------- seeds
def contact(given=None, sur=None, company=None, emails=(), phones=(), addresses=(), birthday=None, notes=None, cats=(), middle=None, nick=None,
             title=None, dept=None, office=None, fileas=None, display=None, im=None, spouse=None, web=None, sens=None):
    """The XML of a t:Contact (children in schema order: item level first, then the contact elements)."""
    x = ""
    if sens:
        x += f"<t:Sensitivity>{sens}</t:Sensitivity>"
    if notes is not None:
        x += f'<t:Body BodyType="Text">{esc(notes)}</t:Body>'
    if cats:
        x += "<t:Categories>" + "".join(f"<t:String>{esc(c)}</t:String>" for c in cats) + "</t:Categories>"
    if fileas:
        x += f"<t:FileAs>{esc(fileas)}</t:FileAs>"
    if display:
        x += f"<t:DisplayName>{esc(display)}</t:DisplayName>"
    if given:
        x += f"<t:GivenName>{esc(given)}</t:GivenName>"
    if middle:
        x += f"<t:MiddleName>{esc(middle)}</t:MiddleName>"
    if nick:
        x += f"<t:Nickname>{esc(nick)}</t:Nickname>"
    if company:
        x += f"<t:CompanyName>{esc(company)}</t:CompanyName>"
    if emails:
        ents = ""
        for i, e in enumerate(emails):
            addr, attrs = e if isinstance(e, tuple) else (e, "")
            ents += f'<t:Entry Key="EmailAddress{i + 1}"{(" " + attrs) if attrs else ""}>{esc(addr)}</t:Entry>'
        x += f"<t:EmailAddresses>{ents}</t:EmailAddresses>"
    if addresses:
        x += "<t:PhysicalAddresses>" + "".join(f'<t:Entry Key="{k}"><t:Street>{esc(s)}</t:Street><t:City>{esc(c)}</t:City><t:State>{esc(st)}</t:State><t:CountryOrRegion>{esc(co)}</t:CountryOrRegion><t:PostalCode>{esc(pc)}</t:PostalCode></t:Entry>'
                                                for k, s, c, st, co, pc in addresses) + "</t:PhysicalAddresses>"
    if phones:
        x += "<t:PhoneNumbers>" + "".join(f'<t:Entry Key="{k}">{esc(v)}</t:Entry>' for k, v in phones) + "</t:PhoneNumbers>"
    if birthday:
        x += f"<t:Birthday>{birthday}</t:Birthday>"
    if web:
        x += f"<t:BusinessHomePage>{esc(web)}</t:BusinessHomePage>"
    if dept:
        x += f"<t:Department>{esc(dept)}</t:Department>"
    if im:
        x += f'<t:ImAddresses><t:Entry Key="ImAddress1">{esc(im)}</t:Entry></t:ImAddresses>'
    if title:
        x += f"<t:JobTitle>{esc(title)}</t:JobTitle>"
    if office:
        x += f"<t:OfficeLocation>{esc(office)}</t:OfficeLocation>"
    if spouse:
        x += f"<t:SpouseName>{esc(spouse)}</t:SpouseName>"
    if sur:
        x += f"<t:Surname>{esc(sur)}</t:Surname>"
    return f"<t:Contact>{x}</t:Contact>"


def dlist(name, members):
    ms = "".join(f"<t:Member><t:Mailbox><t:Name>{esc(n)}</t:Name><t:EmailAddress>{a}</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:Member>" for n, a in members)
    return f"<t:DistributionList><t:DisplayName>{esc(name)}</t:DisplayName><t:Members>{ms}</t:Members></t:DistributionList>"


def task(subject, status=None, due=None, start=None, done=None, pct=None, imp=None, body=None, cats=(), remind=None, recur=None, sens=None,
         work=None, owner=None):
    x = f"<t:Subject>{PREFIX} {esc(subject)}</t:Subject>"
    if imp:
        x += f"<t:Importance>{imp}</t:Importance>"
    if sens:
        x += f"<t:Sensitivity>{sens}</t:Sensitivity>"
    if body:
        x += f'<t:Body BodyType="Text">{esc(body)}</t:Body>'
    if cats:
        x += "<t:Categories>" + "".join(f"<t:String>{esc(c)}</t:String>" for c in cats) + "</t:Categories>"
    if remind:
        x += f"<t:ReminderDueBy>{remind}</t:ReminderDueBy><t:ReminderIsSet>true</t:ReminderIsSet>"
    if work is not None:
        x += f"<t:ActualWork>{work[0]}</t:ActualWork><t:TotalWork>{work[1]}</t:TotalWork>"
    if done:
        x += f"<t:CompleteDate>{done}</t:CompleteDate>"
    if due:
        x += f"<t:DueDate>{due}</t:DueDate>"
    if pct is not None:
        x += f"<t:PercentComplete>{pct}</t:PercentComplete>"
    if start:
        x += f"<t:StartDate>{start}</t:StartDate>"
    if status:
        x += f"<t:Status>{status}</t:Status>"
    if recur:
        x += f"<t:Recurrence>{recur}</t:Recurrence>"
    return f"<t:Task>{x}</t:Task>"


def numbered(pattern, start_date, n):
    return f"{pattern}<t:NumberedRecurrence><t:StartDate>{start_date}</t:StartDate><t:NumberOfOccurrences>{n}</t:NumberOfOccurrences></t:NumberedRecurrence>"


TASK_DAILY = numbered("<t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence>", "2027-03-01Z", 5)
TASK_WEEKLY = ("<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday</t:DaysOfWeek><t:FirstDayOfWeek>Monday</t:FirstDayOfWeek></t:WeeklyRecurrence>"
               "<t:NoEndRecurrence><t:StartDate>2027-03-01Z</t:StartDate></t:NoEndRecurrence>")
TASK_DAILY_REGEN = ("<t:DailyRegeneration><t:Interval>2</t:Interval></t:DailyRegeneration>"
                    "<t:NoEndRecurrence><t:StartDate>2027-03-01Z</t:StartDate></t:NoEndRecurrence>")

# (key, folder key, xml builder(domain, other address))
CONTACTS = [
    ("nameonly", "contacts", lambda d, o: contact(given=PREFIX, sur="Nameonly")),
    ("companyonly", "contacts", lambda d, o: contact(company=PREFIX + " Company Only")),
    ("emailonly", "contacts", lambda d, o: contact(emails=(f"{PREFIX.lower()}.emailonly@example.test",))),
    ("multi", "contacts", lambda d, o: contact(given=PREFIX, middle="Mid", sur="Multi", nick="Mu", company=PREFIX + " Corp", title="Engineer", dept="R&D", office="Room 12",
                                               emails=(f"{PREFIX.lower()}.multi@example.test", f"{PREFIX.lower()}.multi2@example.test", f"{PREFIX.lower()}.multi3@example.test"),
                                               phones=(("BusinessPhone", "+1 555 0101"), ("HomePhone", "+1 555 0102"), ("MobilePhone", "+1 555 0103"), ("BusinessFax", "+1 555 0104"), ("BusinessPhone2", "+1 555 0105")),
                                               addresses=(("Business", "1 Main St", "Springfield", "IL", "USA", "62701"), ("Home", "2 Oak Ave", "Shelbyville", "IL", "USA", "62565"), ("Other", "3 Elm Rd", "Capital City", "IL", "USA", "62702")),
                                               web="http://example.test/multi", im="multi@example.test", spouse="Spouse Multi")),
    ("birthday", "contacts", lambda d, o: contact(given=PREFIX, sur="Birthday", birthday="1980-05-17T00:00:00Z", notes="Line one\r\nLine two\r\n\r\nLine four é ü 山")),
    ("photo", "contacts", lambda d, o: contact(given=PREFIX, sur="Photo", emails=(f"{PREFIX.lower()}.photo@example.test",))),
    ("cats", "contacts", lambda d, o: contact(given=PREFIX, sur="Cats", cats=("Red category", "Blue category"), emails=(f"{PREFIX.lower()}.cats@example.test",))),
    ("internal", "contacts", lambda d, o: contact(given=PREFIX, sur="Internal", emails=((o, 'RoutingType="SMTP" MailboxType="Mailbox"'),))),
    ("dup1", "contacts", lambda d, o: contact(given=PREFIX, sur="Dup", emails=(f"{PREFIX.lower()}.dup@example.test",), phones=(("MobilePhone", "+1 555 0111"),))),
    ("dup2", "contacts", lambda d, o: contact(given=PREFIX, sur="Dup", emails=(f"{PREFIX.lower()}.dup@example.test",), company=PREFIX + " DupCo", title="Boss")),
    ("unicode", "contacts", lambda d, o: contact(given=PREFIX + " Zoë", sur="Müller-Łukasz", company="Ünïcode GmbH", emails=(f"{PREFIX.lower()}.zoe@example.test",))),
    ("cjk", "contacts", lambda d, o: contact(given="太郎" + PREFIX, sur="山田", company="株式会社" + PREFIX)),
    ("fileas", "contacts", lambda d, o: contact(given=PREFIX, sur="Fileas", company=PREFIX + " FileAsCo", fileas=PREFIX + " Custom FileAs", emails=(f"{PREFIX.lower()}.fileas@example.test",))),
    ("private", "contacts", lambda d, o: contact(given=PREFIX, sur="Private", sens="Private")),
    ("bravo", "contacts", lambda d, o: contact(given=PREFIX + " Bravo", sur="Zulu", company=PREFIX + " Alpha Co")),
    ("charlie", "contacts", lambda d, o: contact(given=PREFIX + " Charlie", sur="Alfa", company=PREFIX + " Zeta Co")),
    ("second1", "second", lambda d, o: contact(given=PREFIX, sur="SecondFolder", emails=(f"{PREFIX.lower()}.second@example.test",))),
    ("list", "contacts", lambda d, o: dlist(PREFIX + " List", [("XPT Member One", f"{PREFIX.lower()}.m1@example.test"), ("XPT Member Two", f"{PREFIX.lower()}.m2@example.test"), ("REA Test " + OTHER, o)])),
]

TASKS = [
    ("notstarted", "tasks", lambda: task("not started", status="NotStarted", due="2027-04-01T00:00:00Z", start="2027-03-01T00:00:00Z", body="plain body")),
    ("inprogress", "tasks", lambda: task("in progress", status="InProgress", pct=40, start="2027-03-02T00:00:00Z", due="2027-04-05T00:00:00Z", work=(2, 8))),
    ("overdue", "tasks", lambda: task("overdue", status="NotStarted", due="2020-01-15T00:00:00Z", imp="High")),
    ("done", "tasks", lambda: task("completed", status="Completed", pct=100, due="2026-01-10T00:00:00Z", done="2026-01-09T00:00:00Z")),
    ("waiting", "tasks", lambda: task("waiting", status="WaitingOnOthers", due="2027-05-01T00:00:00Z", imp="Low")),
    ("deferred", "tasks", lambda: task("deferred", status="Deferred")),
    ("nodates", "tasks", lambda: task("no dates")),
    ("reminder", "tasks", lambda: task("reminder", status="NotStarted", due="2027-06-01T00:00:00Z", remind="2027-05-31T09:00:00Z", cats=("Red category", "Green category"))),
    ("daily", "tasks", lambda: task("recurring daily", status="NotStarted", due="2027-03-01T00:00:00Z", start="2027-03-01T00:00:00Z", recur=TASK_DAILY)),
    ("weekly", "tasks", lambda: task("recurring weekly", status="NotStarted", due="2027-03-01T00:00:00Z", start="2027-03-01T00:00:00Z", recur=TASK_WEEKLY)),
    ("regen", "tasks", lambda: task("regenerating", status="NotStarted", due="2027-03-01T00:00:00Z", start="2027-03-01T00:00:00Z", recur=TASK_DAILY_REGEN)),
    ("private", "tasks", lambda: task("private", status="NotStarted", sens="Private", due="2027-07-01T00:00:00Z")),
    ("unicode", "tasks", lambda: task("Zoë 山田 task", status="NotStarted", due="2027-07-02T00:00:00Z", body="Zoë\r\nline two")),
    ("second", "second_tasks", lambda: task("in second folder", status="NotStarted", due="2027-08-01T00:00:00Z")),
]


def create(side, folder_xml, xml):
    r = side.post(f'<m:CreateItem><m:SavedItemFolderId>{folder_xml}</m:SavedItemFolderId><m:Items>{xml}</m:Items></m:CreateItem>')
    m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]*)"', r.text)
    return (m.group(1), m.group(2)) if m and ok(r) else (None, flat_text(r))


def own_folders(side, display):
    r = side.post('<m:FindFolder Traversal="Deep"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="folder:DisplayName"/></t:AdditionalProperties></m:FolderShape>'
                  '<m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds></m:FindFolder>')
    return [m.group(1) for m in re.finditer(r'<t:FolderId Id="([^"]+)"[^>]*/>\s*<t:DisplayName>' + re.escape(display) + "</t:DisplayName>", r.text)]


def find_ids(side, folder_xml):
    """[(id, changekey, display text)] of the seeded items of a folder (contacts: DisplayName / CompanyName, others: Subject)."""
    r = side.post(f'<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/>'
                  f'<t:FieldURI FieldURI="contacts:DisplayName"/><t:FieldURI FieldURI="contacts:CompanyName"/><t:FieldURI FieldURI="contacts:EmailAddress1"/></t:AdditionalProperties></m:ItemShape>'
                  f'<m:IndexedPageItemView MaxEntriesReturned="1000" Offset="0" BasePoint="Beginning"/><m:ParentFolderIds>{folder_xml}</m:ParentFolderIds></m:FindItem>')
    out = []
    for blk in re.findall(r"<t:(?:Contact|Task|Message|DistributionList|Item|PostItem)>.*?</t:(?:Contact|Task|Message|DistributionList|Item|PostItem)>", r.text, re.S):
        m = re.search(r'<t:ItemId Id="([^"]+)" ChangeKey="([^"]*)"', blk)
        txt = " ".join(re.findall(r"<t:(?:Subject|DisplayName|CompanyName|EmailAddress1|Entry)[^>]*>([^<]*)<", blk))
        if m and (PREFIX in txt or PREFIX.lower() in txt):
            out.append((m.group(1), m.group(2), txt))
    return out


FOLDER = {}


def seed(side, other, me, you, log):
    """Seeds reatest2's contacts and tasks. `other` is unused (reatest1 is not written). Returns {key: item id}."""
    ids = {}
    FOLDER["contacts"] = '<t:DistinguishedFolderId Id="contacts"/>'
    FOLDER["tasks"] = '<t:DistinguishedFolderId Id="tasks"/>'
    for kind, name, xml_kind, store in (("contacts", SECOND, "ContactsFolder", "second"), ("tasks", SECOND_TASKS, "TasksFolder", "second_tasks")):
        r = side.post(f'<m:CreateFolder><m:ParentFolderId><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderId><m:Folders><t:{xml_kind}><t:DisplayName>{name}</t:DisplayName></t:{xml_kind}></m:Folders></m:CreateFolder>')
        m = re.search(r'<t:FolderId Id="([^"]+)"', r.text)
        if not m:
            log(f"{side.name}: folder {name} not created: {flat_text(r)}")
        side.vars[store] = f'<t:FolderId Id="{m.group(1)}"/>' if m else FOLDER[kind]
    domain = me.split("@", 1)[1]
    for key, folder, build in CONTACTS:
        fx = side.vars.get(folder, FOLDER.get(folder))
        iid, info = create(side, fx, build(domain, you))
        if iid:
            ids[key] = iid
        else:
            log(f"{side.name}/{key}: create failed: {info}")
        time.sleep(0.2)
    if "photo" in ids:
        r = side.post(f'<m:CreateAttachment><m:ParentItemId Id="{ids["photo"]}"/><m:Attachments><t:FileAttachment><t:Name>ContactPicture.png</t:Name><t:ContentType>image/png</t:ContentType>'
                      f'<t:IsContactPhoto>true</t:IsContactPhoto><t:Content>{PNG}</t:Content></t:FileAttachment></m:Attachments></m:CreateAttachment>')
        if not ok(r):
            log(f"{side.name}/photo attachment: {flat_text(r)}")
    for key, folder, build in TASKS:
        fx = side.vars.get(folder, FOLDER.get(folder))
        iid, info = create(side, fx, build())
        if iid:
            ids["t_" + key] = iid
        else:
            log(f"{side.name}/task {key}: create failed: {info}")
        time.sleep(0.2)
    # a flagged message (To-Do view) and an unflagged one: sent to the mailbox itself
    for key, flag in (("flagged", True), ("unflagged", False)):
        r = side.post(f'<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:SavedItemFolderId><t:DistinguishedFolderId Id="sentitems"/></m:SavedItemFolderId><m:Items><t:Message><t:Subject>{PREFIX} {key} mail</t:Subject>'
                      f'<t:Body BodyType="Text">to-do mail</t:Body><t:ToRecipients><t:Mailbox><t:EmailAddress>{me}</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>')
        if not ok(r):
            log(f"{side.name}/{key} mail: {flat_text(r)}")
    end = time.time() + 60
    while time.time() < end:
        got = {t: i for i, _c, t in find_ids(side, '<t:DistinguishedFolderId Id="inbox"/>')}
        if len([t for t in got if "mail" in t]) >= 2:
            break
        time.sleep(2)
    for iid, ck, txt in find_ids(side, '<t:DistinguishedFolderId Id="inbox"/>'):
        if "flagged mail" in txt and "unflagged" not in txt:
            u = side.post(f'<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{iid}" ChangeKey="{ck}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:Flag"/>'
                          f'<t:Message><t:Flag><t:FlagStatus>Flagged</t:FlagStatus></t:Flag></t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
            if not ok(u):
                log(f"{side.name}/flag: {flat_text(u)}")
    return ids


def sweep(side, owa=None):
    """Deletes what this tool seeded: items with the XPT marker in the contact folders, task folders, mail folders (the
    second folders are deleted as a whole). Nothing else is touched."""
    mine = [f'<t:FolderId Id="{i}"/>' for n in (SECOND, SECOND_TASKS) for i in own_folders(side, n)]
    for fx in [f'<t:DistinguishedFolderId Id="{n}"/>' for n in ("contacts", "tasks", "inbox", "sentitems", "deleteditems", "drafts")] + mine:
        for iid, _ck, _txt in find_ids(side, fx):
            d = side.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')
            if not ok(d):
                print(f"WARN {side.name}: delete of a seeded item failed: {flat_text(d)}", file=sys.stderr)
    if owa is not None:
        purge_personas(owa)
        purge_todo(owa)
        for iid, _ck, _txt in find_ids(side, '<t:DistinguishedFolderId Id="deleteditems"/>'):
            side.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:DeleteItem>')
    for fid in own_folders(side, SECOND) + own_folders(side, SECOND_TASKS) + own_folders(side, PREFIX + " Created Folder") + own_folders(side, PREFIX + " Renamed Folder"):
        side.post(f'<m:DeleteFolder DeleteType="HardDelete"><m:FolderIds><t:FolderId Id="{fid}"/></m:FolderIds></m:DeleteFolder>')


def purge_personas(owa):
    """The lab keeps a persona row for every contact deleted by EWS HardDelete (FindPeople lists it for a long time); delete the seeded
    ones with DeletePersona, the way the client's Delete does. Returns how many were removed."""
    n = 0
    for _ in range(40):
        st, js = call(owa, "FindPeople", fp_body(tfid("contacts", True), PAGE(0, 200), order=sort(("PersonaDisplayNameFirstLast", "Ascending"))))
        rows = [r for r in ((js.get("Body") or {}).get("ResultSet") or []) if PREFIX in json.dumps(r, ensure_ascii=False) or PREFIX.lower() in json.dumps(r)]
        if not rows:
            break
        for r in rows:
            call(owa, "DeletePersona", {"personaId": item_id(r["PersonaId"]["Id"]), "folderId": None}, "raw")
            n += 1
    return n


def purge_todo(owa):
    """The lab's To-Do search folder keeps the rows of tasks that EWS deleted; delete the seeded ones through it, the way the client does."""
    n = 0
    td = {"__type": "DistinguishedFolderId:#Exchange", "Id": "todosearch"}
    for _ in range(10):
        st, js = call(owa, "FindItem", find_tasks(td, None, task_sort("TaskDueDate"), n=200))
        try:
            rows = js["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"]
        except (KeyError, IndexError, TypeError):
            break
        rows = [r for r in rows if PREFIX in str(r.get("Subject", "")) and (r.get("ItemId") or {}).get("Id")]
        if not rows:
            break
        for r in rows:
            call(owa, "DeleteItem", {"ItemIds": [item_id(r["ItemId"]["Id"])], "DeleteType": "HardDelete", "AffectedTaskOccurrences": "AllOccurrences"})
            n += 1
    return n


def left_over(side, owa=None):
    n = 0
    for fx in ("contacts", "tasks", "inbox", "sentitems", "deleteditems", "drafts"):
        n += len(find_ids(side, f'<t:DistinguishedFolderId Id="{fx}"/>'))
    for name in (SECOND, SECOND_TASKS, PREFIX + " Created Folder", PREFIX + " Renamed Folder"):
        n += len(own_folders(side, name))
    return n


# ---------------------------------------------------------------- normalisation
ID_KEYS = {"Id", "ChangeKey", "RootItemId", "RootItemChangeKey"}
TODAY_MINUS_3 = (__import__("datetime").datetime.utcnow() - __import__("datetime").timedelta(days=3)).strftime("%Y-%m-%d")
TODAY_PLUS_1 = (__import__("datetime").datetime.utcnow() + __import__("datetime").timedelta(days=1)).strftime("%Y-%m-%d")
DATE_KEYS = {"CreationTimeString", "LastModifiedTimeString", "DateTimeCreated", "LastModifiedTime", "DateTimeReceived", "DateTimeSent", "LastModifiedTimeString"}
OPAQUE_KEYS = {"InstanceKey", "ConversationIndex", "ConversationIndexTracking", "ConversationFamilyId", "ConversationId", "ItemLinkIds"}


def seeded_text(d):
    return PREFIX in json.dumps(d, ensure_ascii=False) or PREFIX.lower() in json.dumps(d, ensure_ascii=False)


def dedupe(rows):
    """The lab's To-Do search folder keeps rows of items that were deleted by an earlier run for a while; one row per subject (the richest)."""
    best = {}
    for r in rows:
        k = r.get("Subject")
        if k is not None and (k not in best or len(r) > len(best[k])):
            best[k] = r
    return [best[r.get("Subject")] for r in rows if r.get("Subject") is not None and best.get(r.get("Subject")) is r] if any("Subject" in r for r in rows) else rows


def only_seeded(o, directory=False):
    """Keeps the persona rows / items of the seeds (the lab holds other contacts / directory entries)."""
    if isinstance(o, dict):
        for k, x in list(o.items()):
            if k == "Reminders" and isinstance(x, list):
                o[k] = [i for i in x if isinstance(i, dict) and PREFIX in str(i.get("Subject", ""))]
            elif k in ("ResultSet", "Items") and isinstance(x, list) and x and all(isinstance(i, dict) for i in x):
                if directory:
                    o[k] = [i for i in x if str(i.get("DisplayName", "")).startswith(("REA Test", PREFIX, PREFIX.lower()))]
                else:
                    o[k] = dedupe([i for i in x if seeded_text(i)])
            else:
                only_seeded(x, directory)
    elif isinstance(o, list):
        for x in o:
            only_seeded(x, directory)
    return o


def norm_str(s, key):
    s = re.sub(r"@(contoso\.com|example\.com)\b", "@<dom>", s, flags=re.I)
    s = s.replace("REA Test reatest2", "<owner>").replace("reatest2", "<owner>")
    s = re.sub(r"[0-9A-Fa-f]{32,}", "<hex>", s)
    s = re.sub(r"/O=[^\"]*", "<legacyDN>", s) if s.upper().startswith("/O=") else s
    return s


def flat(v, path, out):
    if isinstance(v, dict):
        for k, x in sorted(v.items()):
            if k in ID_KEYS and isinstance(x, str):
                out.append((f"{path}/{k}", "<id>"))
            elif k in OPAQUE_KEYS and isinstance(x, str):
                out.append((f"{path}/{k}", "<opaque>" if x else "''"))
            elif k in DATE_KEYS and isinstance(x, str):
                out.append((f"{path}/{k}", "<date>"))
            elif k == "DoItTime" and isinstance(x, str) and TODAY_MINUS_3 <= x[:10] <= TODAY_PLUS_1:
                # a task without dates is "to do" at its creation time (the time the seed ran)
                out.append((f"{path}/{k}", "<date>"))
            elif k in ("UID", "SeriesId", "CleanGlobalObjectId", "SourceMailboxGuids", "ExternalDirectoryObjectId", "MailboxGuid", "ADObjectId") and x:
                out.append((f"{path}/{k}", "<guid>"))
            else:
                flat(x, f"{path}/{k}", out)
    elif isinstance(v, list):
        keyed = bool(v) and all(isinstance(x, dict) and ("PersonaId" in x or "Subject" in x) and (row_name(x) or x.get("Subject")) for x in v)
        if keyed:
            names = [str(row_name(x) if "PersonaId" in x else x.get("Subject")) for x in v]
            out.append((f"{path}/<order>", json.dumps(names, ensure_ascii=False)))
            for i, x in enumerate(v):
                flat(x, f"{path}[{names[i]}]", out)
        else:
            for i, x in enumerate(v):
                flat(x, f"{path}[{i}]", out)
    else:
        if isinstance(v, str):
            v = norm_str(v, path)
        out.append((path, json.dumps(v, ensure_ascii=False)))


# ---------------------------------------------------------------- OWA calls
def open_owa(name, base, user, password):
    """Signs in and, for a mailbox that never opened OWA (the page /owa/ redirects to the language page), makes the one-time first-run
    choice a user makes there (en-US, UTC) - the lab's service.svc answers 204 until it is made."""
    o = ol.Owa(name, base, user, password)
    r = o.s.get(base + "/owa/", allow_redirects=False)
    if r.status_code in (301, 302) and "languageselection" in (r.headers.get("Location") or ""):
        o.s.post(base + "/owa/lang.owa", data={"destination": "", "localeName": "en-US", "tzid": "UTC", "saveLanguageAndTimezone": "1", "X-OWA-CANARY": o.canary})
        o.s.get(base + "/owa/")
        o.canary = o.s.cookies.get("X-OWA-CANARY") or o.canary
    return o


def hdr(zone="UTC"):
    return {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "V2016_06_15",
            "TimeZoneContext": {"__type": "TimeZoneContext:#Exchange", "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": zone}}}


def call(owa, action, body, mode="json", zone="UTC"):
    """mode json: bare {action}JsonRequest with Header/Body; wrap: {"request": JsonRequest}; raw: the body is the request as is."""
    if mode == "raw":
        req = body
    else:
        req = {"__type": f"{action}JsonRequest:#Exchange", "Header": hdr(zone), "Body": dict({"__type": f"{action}Request:#Exchange"}, **body)}
        if mode == "wrap":
            req = {"request": req}
    try:
        r = owa.s.post(f"{owa.base}/owa/service.svc?action={action}&EP=1", data=json.dumps(req).encode(),
                       headers={"X-OWA-CANARY": owa.canary, "Action": action, "Content-Type": "application/json; charset=utf-8",
                                "X-OWA-ActionName": action + "Rec", "X-OWA-ActionId": "1", "X-Requested-With": "XMLHttpRequest"}, timeout=120)
    except Exception as e:  # noqa: BLE001
        return -1, {"_error": type(e).__name__}
    try:
        return r.status_code, r.json()
    except ValueError:
        return r.status_code, {"_text": r.text[:200]}


def get_photo(owa, email, size="HR64x64"):
    try:
        r = owa.s.get(f"{owa.base}/owa/service.svc/s/GetPersonaPhoto?email={email}&UA=0&size={size}&ps=1", headers={"X-OWA-CANARY": owa.canary}, timeout=60)
    except Exception as e:  # noqa: BLE001
        return -1, {"_error": type(e).__name__}
    ct = r.headers.get("Content-Type", "")
    return r.status_code, {"content_type": ct, "length_class": "empty" if not r.content else ("small" if len(r.content) < 200 else "big"), "magic": r.content[:4].hex()}


def tfid(fid, distinguished=False):
    base = {"__type": "DistinguishedFolderId:#Exchange", "Id": fid} if distinguished else {"__type": "FolderId:#Exchange", "Id": fid}
    return {"__type": "TargetFolderId:#Exchange", "BaseFolderId": base}


PERSONA_ADDL = [{"__type": "PropertyUri:#Exchange", "FieldURI": f} for f in
                ("PersonaAttributions", "PersonaDisplayNameFirstLastHeader", "PersonaGeneration", "PersonaDisplayNamePrefix", "PersonaAlias", "PersonaRelevanceScore")]
ADDL_SEARCH = [{"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaAttributions"}]
PAGE = lambda off, n: {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": off, "MaxEntriesReturned": n}  # noqa: E731


def seek(value, off=-40, n=100, path="PersonaDisplayNameFirstLast"):
    return {"__type": "SeekToConditionWithOffsetPageView:#Exchange", "BasePoint": "Beginning", "Offset": off, "MaxEntriesReturned": n,
            "Condition": {"__type": "RestrictionType:#Exchange", "Item": {"__type": "IsGreaterThanOrEqualTo:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": path},
                                                                         "FieldURIOrConstant": {"__type": "FieldURIOrConstantType:#Exchange", "Item": {"__type": "Constant:#Exchange", "Value": value}}}}}


def sort(*specs):
    return [{"__type": "SortResults:#Exchange", "Order": o, "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": f}} for f, o in specs]


def fp_body(folder, view, query=None, order=None, shape=None, addl=True, restriction=None, agg=None):
    if addl is True and query:
        addl = ADDL_SEARCH
    b = {"IndexedPageItemView": view, "QueryString": query, "ParentFolderId": folder,
         "PersonaShape": shape or {"__type": "PersonaResponseShape:#Exchange", "BaseShape": "Default", "AdditionalProperties": (PERSONA_ADDL if addl is True else (addl or []))},
         "ShouldResolveOneOffEmailAddress": False, "SearchPeopleSuggestionIndex": False}
    if order:
        b["SortOrder"] = order
    if restriction:
        b["Restriction"] = restriction
    if agg:
        b["AggregationRestriction"] = agg
    return b


def is_equal(path, value):
    return {"__type": "RestrictionType:#Exchange", "Item": {"__type": "IsEqualTo:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": path},
                                                           "FieldURIOrConstant": {"__type": "FieldURIOrConstantType:#Exchange", "Item": {"__type": "Constant:#Exchange", "Value": value}}}}


def item_id(i):
    return {"__type": "ItemId:#Exchange", "Id": i}


TASK_ROW_SHAPE = {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}
TASK_READ_PROPS = ["UID", "ItemParentId", "InstanceKey", "Subject", "TaskDueDate", "Body", "NormalizedBody", "HasAttachments", "Attachments", "TaskStartDate", "Importance",
                   "TaskStatus", "TaskCompleteDate", "TaskPercentComplete", "Sensitivity", "TaskOwner", "Categories", "TaskTotalWork", "TaskActualWork", "TaskMileage",
                   "TaskBillingInformation", "TaskCompanies", "TaskRecurrence", "ReminderDueBy", "ReminderIsSet", "ReminderNextTime", "ReminderMinutesBeforeStart",
                   "ItemLastModifiedTime", "TaskIsComplete", "TaskIsTaskRecurring", "ItemClass", "TaskDelegationState", "TaskDoItTime", "TaskCharm"]


def task_read_shape():
    return {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly", "AddBlankTargetToLinks": True, "ClientSupportsIrm": True, "FilterHtmlContent": True,
            "InlineImageUrlTemplate": "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAEALAAAAAABAAEAAAIBTAA7", "MaximumBodySize": 0,
            "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": f} for f in TASK_READ_PROPS]}


def find_tasks(folder, vf=None, order=None, shape_name="TaskListItem", off=0, n=25):
    b = {"ItemShape": dict(TASK_ROW_SHAPE), "ParentFolderIds": [folder], "Traversal": "Shallow",
         "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": off, "MaxEntriesReturned": n}}
    b["Paging"] = PAGE(off, n)
    if vf:
        b["ViewFilter"] = vf
    if shape_name:
        b["ShapeName"] = shape_name
    if order:
        b["SortOrder"] = order
    return b


def task_sort(field, order="Ascending"):
    return [{"__type": "SortResults:#Exchange", "Order": order, "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": field}}]


def set_field(field, kind, **fields):
    return {"__type": "SetItemField:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": field}, "Item": dict({"__type": f"{kind}:#Exchange"}, **fields)}


def update_item(iid, ck, updates):
    return {"ItemChanges": [{"__type": "ItemChange:#Exchange", "Updates": updates, "ItemId": {"__type": "ItemId:#Exchange", "Id": iid, "ChangeKey": ck}}],
            "ConflictResolution": "AlwaysOverwrite", "MessageDisposition": "SaveOnly", "SendMeetingInvitationsOrCancellations": "SendToNone"}


# ---------------------------------------------------------------- case list
class Ctx:
    """Everything a case needs from one side: its OWA session and the ids it read from its own answers."""

    def __init__(self, name, owa, side):
        self.name, self.owa, self.side = name, owa, side
        self.ids = {}       # seed key -> item id (EWS)
        self.personas = {}  # DisplayName -> persona id (from FindPeople)
        self.items = {}     # seed key -> {"Id","ChangeKey"} of tasks
        self.folders = {}
        self.vars = {}

    def persona(self, name):
        return self.personas.get(name)


def persona_name(key):
    return {"nameonly": f"{PREFIX} Nameonly", "companyonly": f"{PREFIX} Company Only", "multi": f"{PREFIX} Mid Multi", "birthday": f"{PREFIX} Birthday",
            "photo": f"{PREFIX} Photo", "cats": f"{PREFIX} Cats", "internal": f"{PREFIX} Internal", "dup1": f"{PREFIX} Dup", "unicode": f"{PREFIX} Zoë Müller-Łukasz",
            "cjk": f"太郎{PREFIX} 山田", "fileas": f"{PREFIX} Fileas", "emailonly": f"{PREFIX.lower()}.emailonly@example.test", "list": f"{PREFIX} List",
            "bravo": f"{PREFIX} Bravo Zulu", "charlie": f"{PREFIX} Charlie Alfa", "second1": f"{PREFIX} SecondFolder", "private": f"{PREFIX} Private"}[key]


def people_cases(c):
    """[(name, action, body, mode)] built with the side's folder / persona ids; evaluated lazily (after the first reads)."""
    f = c.folders
    cs = []
    cs.append(("GetPeopleFilters", "GetPeopleFilters", {}, "raw"))
    cs.append(("GetFavorites", "GetFavorites", {}, "raw"))
    for n in ("contacts", "mycontacts", "allcontacts", "relevantcontacts", "directory", "quickcontacts", "recipientcache", "companycontacts", "externalcontacts", "imcontactlist", "peoplecentricconversationbuddies"):
        cs.append((f"GetFolder {n}", "GetFolder", {"FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly"}, "FolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": n}]}, "json"))
    cs.append(("GetFolder contacts Default", "GetFolder", {"FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "Default"}, "FolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "contacts"}]}, "json"))
    cs.append(("FindFolder contact folders deep", "FindFolder", {"FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "Default"},
              "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}], "Traversal": "Deep",
              "Restriction": {"__type": "RestrictionType:#Exchange", "Item": {"__type": "IsEqualTo:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": "FolderClass"},
                              "FieldURIOrConstant": {"__type": "FieldURIOrConstantType:#Exchange", "Item": {"__type": "Constant:#Exchange", "Value": "IPF.Contact"}}}}}, "json"))
    ct, mc, di = tfid("{F:contacts}", False), tfid("{F:mycontacts}", False), tfid("directory", True)
    asc_first = sort(("PersonaDisplayNameFirstLast", "Ascending"), ("PersonaIsFavorite", "Ascending"))
    # the browse the module sends when it opens (My Contacts / the Contacts folder) and the sorts of its view menu
    cs.append(("FindPeople contacts browse first-last", "FindPeople", fp_body(ct, PAGE(0, 50), order=asc_first), "json"))
    cs.append(("FindPeople contacts browse first-last desc", "FindPeople", fp_body(ct, PAGE(0, 50), order=sort(("PersonaDisplayNameFirstLast", "Descending"))), "json"))
    cs.append(("FindPeople contacts browse last-first", "FindPeople", fp_body(ct, PAGE(0, 50), order=sort(("PersonaDisplayNameLastFirst", "Ascending"))), "json"))
    cs.append(("FindPeople contacts browse company", "FindPeople", fp_body(ct, PAGE(0, 50), order=sort(("PersonaCompanyName", "Ascending"), ("PersonaDisplayNameFirstLast", "Ascending"))), "json"))
    cs.append(("FindPeople contacts browse file as", "FindPeople", fp_body(ct, PAGE(0, 50), order=sort(("PersonaFileAs", "Ascending"))), "json"))
    cs.append(("FindPeople contacts browse relevance", "FindPeople", fp_body(ct, PAGE(0, 50), order=sort(("PersonaRelevanceScore", "Ascending"), ("PersonaDisplayNameFirstLast", "Ascending"))), "json"))
    cs.append(("FindPeople contacts page 5 offset 0", "FindPeople", fp_body(ct, PAGE(0, 5), order=asc_first), "json"))
    cs.append(("FindPeople contacts page 5 offset 5", "FindPeople", fp_body(ct, PAGE(5, 5), order=asc_first), "json"))
    cs.append(("FindPeople contacts page 5 offset 15", "FindPeople", fp_body(ct, PAGE(15, 5), order=asc_first), "json"))
    cs.append(("FindPeople contacts page past the end", "FindPeople", fp_body(ct, PAGE(500, 5), order=asc_first), "json"))
    cs.append(("FindPeople contacts max 0", "FindPeople", fp_body(ct, PAGE(0, 0), order=asc_first), "json"))
    cs.append(("FindPeople contacts seek XPT Mid", "FindPeople", fp_body(ct, seek(f"{PREFIX} M"), order=asc_first), "json"))
    cs.append(("FindPeople contacts seek zzz", "FindPeople", fp_body(ct, seek("zzzz"), order=asc_first), "json"))
    cs.append(("FindPeople contacts seek last-first", "FindPeople", fp_body(ct, seek("Dup", -3, 10, "PersonaDisplayNameLastFirst"), order=sort(("PersonaDisplayNameLastFirst", "Ascending"))), "json"))
    cs.append(("FindPeople mycontacts browse", "FindPeople", fp_body(mc, PAGE(0, 50), order=asc_first), "json"))
    cs.append(("FindPeople mycontacts browse (DistinguishedFolderId)", "FindPeople", fp_body(tfid("mycontacts", True), PAGE(0, 50), order=asc_first), "json"))
    cs.append(("FindPeople contacts (DistinguishedFolderId) browse", "FindPeople", fp_body(tfid("contacts", True), PAGE(0, 50), order=asc_first), "json"))
    cs.append(("FindPeople second folder browse", "FindPeople", fp_body(tfid("{F:second_contacts}", False), PAGE(0, 50), order=asc_first), "json"))
    cs.append(("FindPeople favorites restriction", "FindPeople", fp_body(mc, PAGE(0, 50), order=sort(("PersonaDisplayNameFirstLast", "Ascending")), agg=is_equal("PersonaIsFavorite", "true")), "json"))
    cs.append(("FindPeople contacts email-or-DL restriction", "FindPeople", fp_body(ct, PAGE(0, 50), order=asc_first,
              agg={"__type": "RestrictionType:#Exchange", "Item": {"__type": "Or:#Exchange", "Items": [
                  {"__type": "Exists:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaEmailAddress"}},
                  {"__type": "IsEqualTo:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaType"}, "FieldURIOrConstant": {"__type": "FieldURIOrConstantType:#Exchange", "Item": {"__type": "Constant:#Exchange", "Value": "DistributionList"}}}]}}), "json"))
    cs.append(("FindPeople contacts DL-only restriction", "FindPeople", fp_body(ct, PAGE(0, 50), order=asc_first, agg=is_equal("PersonaType", "DistributionList")), "json"))
    for sh in ("IdOnly", "AllProperties"):
        cs.append((f"FindPeople contacts shape {sh}", "FindPeople", fp_body(ct, PAGE(0, 50), order=asc_first, shape={"__type": "PersonaResponseShape:#Exchange", "BaseShape": sh}), "json"))
    cs.append(("FindPeople contacts Default no addl", "FindPeople", fp_body(ct, PAGE(0, 50), order=asc_first, addl=False), "json"))
    cs.append(("FindPeople contacts card shape", "FindPeople", fp_body(ct, PAGE(0, 50), order=asc_first, shape={"__type": "PersonaResponseShape:#Exchange", "BaseShape": "Default", "AdditionalProperties": [
        {"__type": "PropertyUri:#Exchange", "FieldURI": x} for x in ("PersonaAttributions", "PersonaTitles", "PersonaDepartments", "PersonaOfficeLocations", "PersonaMobilePhones", "PersonaBusinessPhoneNumbers",
                                                                   "PersonaHomePhones", "PersonaBusinessAddresses", "PersonaHomeAddresses", "PersonaOtherAddresses", "PersonaCompanyNames", "PersonaEmails1", "PersonaBirthdays")]}), "json"))
    # search: the People module's search box (query string, no sort) in My Contacts and the directory
    for label, q in (("two words", f"{PREFIX} Multi"), ("lowercase", "multi"), ("prefix of surname", "Mul"), ("company", f"{PREFIX} Corp"), ("email", "xpt.multi2"), ("email full", "xpt.dup@example.test"),
                     ("phone", "555 0103"), ("unicode accent", "Zoë"), ("unicode no accent", "zoe"), ("surname with hyphen", "Müller"), ("cjk", "山田"), ("no match", "qqqzzz"), ("only prefix", PREFIX),
                     ("title", "Engineer"), ("city", "Springfield"), ("notes word", "Line"), ("one letter", "x"), ("quoted", "\"XPT Multi\""), ("with semicolon", "a;b")):
        cs.append((f"FindPeople search contacts [{label}]", "FindPeople", fp_body(mc, PAGE(0, 50), query=q), "json"))
    cs.append(("FindPeople search contacts folder id", "FindPeople", fp_body(ct, PAGE(0, 50), query=f"{PREFIX} Dup"), "json"))
    cs.append(("FindPeople search no folder", "FindPeople", fp_body(None, PAGE(0, 50), query=f"{PREFIX} Dup"), "json"))
    cs.append(("FindPeople search paged 3", "FindPeople", fp_body(mc, PAGE(0, 3), query=PREFIX), "json"))
    cs.append(("FindPeople search paged 3 offset 3", "FindPeople", fp_body(mc, PAGE(3, 3), query=PREFIX), "json"))
    for label, q in (("reatest", "reatest"), ("full name", "REA Test reatest1"), ("email", "reatest1@"), ("nomatch", "qqqzzz")):
        cs.append((f"FindPeople directory [{label}]", "FindPeople", fp_body(di, PAGE(0, 30), query=q), "json"))
    cs.append(("FindPeople directory with no query (browse)", "FindPeople", fp_body(di, PAGE(0, 30), addl=ADDL_SEARCH), "json"))
    cs.append(("FindPeople directory contact-restriction", "FindPeople", fp_body(di, PAGE(0, 30), query="reatest", restriction=None, agg=is_equal("PersonaType", "Person")), "json"))
    for k, v in c.vars.get("address_lists", {}).items():
        cs.append((f"FindPeople address list {k} [reatest]", "FindPeople", fp_body({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "AddressListId:#Exchange", "Id": v}}, PAGE(0, 30), query="reatest"), "json"))
        cs.append((f"FindPeople address list {k} browse", "FindPeople", fp_body({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "AddressListId:#Exchange", "Id": v}}, PAGE(0, 30)), "json"))
    cs.append(("FindPeople relevantcontacts", "FindPeople", fp_body(tfid("relevantcontacts", True), PAGE(0, 50), order=sort(("PersonaRelevanceScore", "Ascending"), ("PersonaDisplayNameFirstLast", "Ascending"))), "json"))
    cs.append(("FindPeople recipientcache", "FindPeople", fp_body(tfid("recipientcache", True), PAGE(0, 50), order=sort(("PersonaRelevanceScore", "Ascending"), ("PersonaDisplayNameFirstLast", "Ascending"))), "json"))
    cs.append(("FindPeople inbox as folder", "FindPeople", fp_body(tfid("inbox", True), PAGE(0, 5), order=asc_first), "json"))
    cs.append(("FindPeople bad folder id", "FindPeople", fp_body(tfid("AAAA", False), PAGE(0, 5), order=asc_first), "json"))
    cs.append(("FindPeople no paging", "FindPeople", {"ParentFolderId": ct, "PersonaShape": {"__type": "PersonaResponseShape:#Exchange", "BaseShape": "Default"}}, "json"))
    cs.append(("FindPeople suggestion index", "FindPeople", dict(fp_body(None, PAGE(0, 5), query=PREFIX), SearchPeopleSuggestionIndex=True, QuerySources=["Mailbox", "Directory"]), "json"))
    # A search without a folder (the "Add shared folder" dialog, the recipient well): the mailbox's people, then the directory's.
    dialog = {"__type": "RestrictionType:#Exchange", "Item": {"__type": "Or:#Exchange", "Items": [
        {"__type": "Exists:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaEmailAddress"}},
        {"__type": "IsEqualTo:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaType"}, "FieldURIOrConstant": {"__type": "FieldURIOrConstantType:#Exchange", "Item": {"__type": "Constant:#Exchange", "Value": "DistributionList"}}}]}}
    for label, q in (("name", OTHER), ("display name", f"REA Test {OTHER}"), ("address", OTHER + "@{DOMAIN}"), ("contact with a directory address", f"{PREFIX} Internal")):
        cs.append((f"FindPeople directory no folder [{label}]", "FindPeople", dict(fp_body(None, {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0}, query=q, agg=dialog), ShouldResolveOneOffEmailAddress=True), "json"))
    cs.append(("FindPeople directory no folder [unknown address]", "FindPeople", dict(fp_body(None, PAGE(0, 5), query="xpt.nobody@example.test", agg=dialog), ShouldResolveOneOffEmailAddress=True), "json"))
    cs.append(("FindPeople directory no folder [unknown name]", "FindPeople", dict(fp_body(None, PAGE(0, 5), query="qqqzzz", agg=dialog), ShouldResolveOneOffEmailAddress=True), "json"))
    cs.append(("FindPeople one-off address", "FindPeople", dict(fp_body(None, PAGE(0, 5), query="someone.else@example.test"), ShouldResolveOneOffEmailAddress=True), "json"))
    # persona details for each kind of seed
    for key in ("nameonly", "companyonly", "emailonly", "multi", "birthday", "photo", "cats", "internal", "dup1", "unicode", "cjk", "fileas", "private", "list", "bravo", "second1"):
        cs.append((f"GetPersona {key}", "GetPersona", ("persona", key), "persona"))
    for key in ("multi", "birthday"):
        cs.append((f"GetPersona {key} AllProperties shape", "GetPersona", ("persona_shape", key), "persona"))
    cs.append(("GetPersona by email", "GetPersona", {"EmailAddress": {"__type": "EmailAddress:#Exchange", "EmailAddress": f"{PREFIX.lower()}.multi@example.test", "RoutingType": "SMTP"}}, "json"))
    cs.append(("GetPersona by email of internal user", "GetPersona", {"EmailAddress": {"__type": "EmailAddress:#Exchange", "EmailAddress": "reatest1@{DOMAIN}", "RoutingType": "SMTP"}}, "json"))
    cs.append(("GetPersona by unknown email", "GetPersona", {"EmailAddress": {"__type": "EmailAddress:#Exchange", "EmailAddress": "nobody.zzz@example.test", "RoutingType": "SMTP"}}, "json"))
    cs.append(("GetPersona malformed id", "GetPersona", {"PersonaId": item_id("AAAA")}, "json"))
    for key in ("multi", "birthday", "cats", "companyonly"):
        cs.append((f"GetNotesForPersona {key}", "GetNotesForPersona", ("notes", key), "persona"))
        cs.append((f"GetPersonaNotes {key}", "GetPersonaNotes", ("notes2", key), "persona"))
    cs.append(("GetPersonalNotesForPersona multi", "GetPersonalNotesForPersona", ("pnotes", "multi"), "persona"))
    for key in ("multi", "dup1", "nameonly"):
        cs.append((f"GetPersonaSuggestions {key}", "GetPersonaSuggestions", ("suggest", key), "persona"))
    cs.append(("GetPersonaLinkSuggestions", "GetPersonaLinkSuggestions", {}, "raw"))
    cs.append(("GetPersonalListsMapping", "GetPersonalListsMapping", {"request": {"__type": "GetPersonalListsMappingRequest:#Exchange"}}, "raw"))
    cs.append(("GetPersonaModernGroupMembership", "GetPersonaModernGroupMembership", ("pmg", "multi"), "persona"))
    cs.append(("GetModernGroups", "GetModernGroups", {"request": {"__type": "GetModernGroupsRequest:#Exchange"}}, "raw"))
    cs.append(("GetPersonaPhoto multi", "GetPersonaPhoto", ("photo", f"{PREFIX.lower()}.multi@example.test"), "get"))
    cs.append(("GetPersonaPhoto photo", "GetPersonaPhoto", ("photo", f"{PREFIX.lower()}.photo@example.test"), "get"))
    cs.append(("GetPersonaPhoto internal user", "GetPersonaPhoto", ("photo", "reatest1@{DOMAIN}"), "get"))
    cs.append(("GetPersonaPhoto unknown", "GetPersonaPhoto", ("photo", "nobody.zzz@example.test"), "get"))
    # the card of a directory person and a mailbox person
    cs.append(("GetPersona directory user by email", "GetPersona", {"EmailAddress": {"__type": "EmailAddress:#Exchange", "EmailAddress": "reatest1@{DOMAIN}", "RoutingType": "SMTP"}, "ParentFolderId": di}, "json"))
    cs.append(("GetOrganizationHierarchyForPersona", "GetOrganizationHierarchyForPersona", ("orgh", "internal"), "persona"))
    cs.append(("GetPersonaOrganizationHierarchy bad guid", "GetPersonaOrganizationHierarchy", {"galObjectGuid": "00000000-0000-0000-0000-000000000000"}, "raw"))
    cs.append(("GetGroupInfo internal user", "GetGroupInfo", {"getGroupInfoRequest": {"__type": "GetGroupInfoRequest:#Exchange", "EmailAddress": {"__type": "EmailAddress:#Exchange", "EmailAddress": "reatest1@{DOMAIN}", "RoutingType": "SMTP"},
                                                                                 "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 20}, "ResultSet": 3}}, "raw"))
    cs.append(("GetGroup distribution list contact", "GetGroup", ("group", "list"), "persona"))
    cs.append(("ExpandDL contact list", "ExpandDL", ("expand", "list"), "persona"))
    cs.append(("ResolveNames xpt", "ResolveNames", {"UnresolvedEntry": PREFIX + " Multi", "ReturnFullContactData": True, "SearchScope": "ActiveDirectoryContacts", "ContactDataShape": "AllProperties", "ParentFolderIds": []}, "json"))
    cs.append(("ResolveNames reatest", "ResolveNames", {"UnresolvedEntry": "reatest", "ReturnFullContactData": True, "SearchScope": "ActiveDirectoryContacts", "ContactDataShape": "AllProperties", "ParentFolderIds": []}, "json"))
    cs.append(("FindItem contacts list view", "FindItem", {"ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": x} for x in ("DisplayName", "FileAs", "CompanyName", "ItemClass")]},
                                                           "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "contacts"}], "Traversal": "Shallow", "Paging": PAGE(0, 50)}, "json"))
    return cs


def task_cases(c):
    cs = []
    td = {"__type": "DistinguishedFolderId:#Exchange", "Id": "todosearch"}
    tk = {"__type": "DistinguishedFolderId:#Exchange", "Id": "tasks"}
    cs.append(("GetTaskFolders", "GetTaskFolders", {}, "raw"))
    cs.append(("GetFolder tasks Default", "GetFolder", {"FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "Default"}, "FolderIds": [tk]}, "json"))
    cs.append(("GetFolder todosearch Default", "GetFolder", {"FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "Default"}, "FolderIds": [td]}, "json"))
    cs.append(("FindFolder task folders", "FindFolder", {"FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "Default"}, "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}], "Traversal": "Deep",
              "Restriction": {"__type": "RestrictionType:#Exchange", "Item": {"__type": "IsEqualTo:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": "FolderClass"},
                              "FieldURIOrConstant": {"__type": "FieldURIOrConstantType:#Exchange", "Item": {"__type": "Constant:#Exchange", "Value": "IPF.Task"}}}}}, "json"))
    for fname, fol in (("todosearch", td), ("tasks", tk)):
        for vf in ("TaskActive", "TaskOverdue", "TaskCompleted", None):
            for sname, order in (("due asc", task_sort("TaskDueDate")), ("due desc", task_sort("TaskDueDate", "Descending")), ("subject", task_sort("Subject")), ("importance", task_sort("Importance", "Descending")),
                                 ("start", task_sort("TaskStartDate")), ("status", task_sort("TaskStatus")), ("modified", task_sort("DateTimeReceived", "Descending")), ("categories", task_sort("Categories")), ("complete date", task_sort("TaskCompleteDate", "Descending"))):
                if vf not in ("TaskActive",) and sname not in ("due asc", "subject"):
                    continue
                if fname == "tasks" and sname not in ("due asc", "subject", "importance") and vf != "TaskActive":
                    continue
                cs.append((f"FindItem {fname} [{vf}] sorted {sname}", "FindItem", find_tasks(fol, vf, order), "json"))
    cs.append(("FindItem todosearch TaskActive no shape name", "FindItem", find_tasks(td, "TaskActive", task_sort("TaskDueDate"), shape_name=None), "json"))
    cs.append(("FindItem todosearch Flagged", "FindItem", find_tasks(td, "Flagged", task_sort("TaskDueDate")), "json"))
    cs.append(("FindItem todosearch page 3 offset 2", "FindItem", find_tasks(td, "TaskActive", task_sort("TaskDueDate"), off=2, n=3), "json"))
    cs.append(("FindItem second tasks folder", "FindItem", find_tasks(("second_tasks",), None, task_sort("TaskDueDate")), "json"))
    cs.append(("FindItem tasks folder default shape", "FindItem", {"ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "Default"}, "ParentFolderIds": [tk], "Traversal": "Shallow", "Paging": PAGE(0, 50)}, "json"))
    cs.append(("FindItem todosearch search subject", "FindItem", dict(find_tasks(td, "TaskActive", None), QueryString=PREFIX + " not"), "json"))
    for key in ("notstarted", "inprogress", "overdue", "done", "waiting", "deferred", "nodates", "reminder", "daily", "weekly", "regen", "private", "unicode"):
        cs.append((f"GetItem task read {key}", "GetItem", ("task", key), "task"))
    cs.append(("GetItem task default shape", "GetItem", ("taskdefault", "notstarted"), "task"))
    cs.append(("GetReminders tasks", "GetReminders", {"EndTime": "2027-12-31T00:00:00", "MaxItems": 0}, "json"))
    return cs


def task_write_cases(c):
    """Cases that change the seeded tasks, run in this order (after the reads)."""
    cs = []
    tk = {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "tasks"}}
    cs.append(("CreateItem task new", "CreateItem", {"Items": [{"__type": "Task:#Exchange", "Subject": PREFIX + " created task", "Importance": "High", "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "<html><body>created</body></html>"},
                                                                  "Status": "NotStarted", "StartDate": "2027-09-01T00:00:00.000", "DueDate": "2027-09-10T00:00:00.000", "ReminderIsSet": True, "ReminderDueBy": "2027-09-09T09:00:00.000",
                                                                  "Categories": ["Red category"], "PercentComplete": 0}],
                                                       "SavedItemFolderId": tk, "MessageDisposition": "SaveOnly"}, "json"))
    cs.append(("CreateItem task minimal", "CreateItem", {"Items": [{"__type": "Task:#Exchange", "Subject": PREFIX + " minimal task"}], "SavedItemFolderId": tk, "MessageDisposition": "SaveOnly"}, "json"))
    cs.append(("GetItem task read created", "GetItem", ("task_new", PREFIX + " created task"), "task"))
    cs.append(("UpdateItem task change subject, due, importance", "UpdateItem", ("upd", "notstarted", [("set", "Subject", "Task", {"Subject": PREFIX + " not started renamed"}), ("set", "TaskDueDate", "Task", {"DueDate": "2027-04-20T00:00:00.000"}),
                                                                                                           ("set", "Importance", "Task", {"Importance": "High"})]), "task"))
    cs.append(("UpdateItem task percent and status", "UpdateItem", ("upd", "inprogress", [("set", "TaskPercentComplete", "Task", {"PercentComplete": 75}), ("set", "TaskStatus", "Task", {"Status": "InProgress"})]), "task"))
    cs.append(("UpdateItem task categories and reminder", "UpdateItem", ("upd", "nodates", [("set", "Categories", "Task", {"Categories": ["Blue category"]}), ("set", "ReminderIsSet", "Task", {"ReminderIsSet": True}),
                                                                                         ("set", "ReminderDueBy", "Task", {"ReminderDueBy": "2027-10-01T09:00:00.000"})]), "task"))
    cs.append(("UpdateItem task delete due date", "UpdateItem", ("upd", "waiting", [("delete", "TaskDueDate")]), "task"))
    cs.append(("UpdateItem task body", "UpdateItem", ("upd", "deferred", [("set", "Body", "Task", {"Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "<html><body>new body</body></html>"}})]), "task"))
    cs.append(("UpdateItem task complete", "UpdateItem", ("upd", "overdue", [("set", "TaskStatus", "Task", {"Status": "Completed"})]), "task"))
    cs.append(("UpdateItem task complete (percent and date)", "UpdateItem", ("upd", "reminder", [("set", "TaskStatus", "Task", {"Status": "Completed"}), ("set", "TaskPercentComplete", "Task", {"PercentComplete": 100})]), "task"))
    cs.append(("UpdateItem task un-complete", "UpdateItem", ("upd", "done", [("set", "TaskStatus", "Task", {"Status": "NotStarted"})]), "task"))
    cs.append(("GetItem task after updates overdue", "GetItem", ("task", "overdue"), "task"))
    cs.append(("GetItem task after updates reminder", "GetItem", ("task", "reminder"), "task"))
    cs.append(("GetItem task after updates done", "GetItem", ("task", "done"), "task"))
    cs.append(("GetItem task after updates notstarted", "GetItem", ("task", "notstarted"), "task"))
    cs.append(("UpdateItem recurring daily complete", "UpdateItem", ("upd", "daily", [("set", "TaskStatus", "Task", {"Status": "Completed"})]), "task"))
    cs.append(("UpdateItem recurring weekly complete", "UpdateItem", ("upd", "weekly", [("set", "TaskStatus", "Task", {"Status": "Completed"})]), "task"))
    cs.append(("UpdateItem regenerating complete", "UpdateItem", ("upd", "regen", [("set", "TaskStatus", "Task", {"Status": "Completed"})]), "task"))
    cs.append(("FindItem tasks after recurring completion", "FindItem", find_tasks({"__type": "DistinguishedFolderId:#Exchange", "Id": "tasks"}, None, task_sort("Subject")), "json"))
    cs.append(("FindItem todosearch active after updates", "FindItem", find_tasks({"__type": "DistinguishedFolderId:#Exchange", "Id": "todosearch"}, "TaskActive", task_sort("TaskDueDate")), "json"))
    cs.append(("FindItem todosearch completed after updates", "FindItem", find_tasks({"__type": "DistinguishedFolderId:#Exchange", "Id": "todosearch"}, "TaskCompleted", task_sort("TaskDueDate")), "json"))
    cs.append(("GetReminders tasks after updates", "GetReminders", {"EndTime": "2027-12-31T00:00:00", "MaxItems": 0}, "json"))
    cs.append(("DeleteItem task soft", "DeleteItem", ("del", "waiting", "MoveToDeletedItems"), "task"))
    cs.append(("DeleteItem task hard", "DeleteItem", ("del", "deferred", "HardDelete"), "task"))
    cs.append(("FindItem tasks after delete", "FindItem", find_tasks({"__type": "DistinguishedFolderId:#Exchange", "Id": "tasks"}, None, task_sort("Subject")), "json"))
    cs.append(("FindItem deleteditems tasks", "FindItem", {"ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": x} for x in ("Subject", "ItemClass")]},
                                                           "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "deleteditems"}], "Traversal": "Shallow", "Paging": PAGE(0, 50)}, "json"))
    cs.append(("GetTaskFolders after", "GetTaskFolders", {}, "raw"))
    return cs


def persona_write_cases():
    """Create / update / delete / link / favourite / folder flows; each case's body is built by `persona_body` from the side's own ids."""
    cs = []
    P = lambda fld, old, new: {"__type": "PersonaPropertyUpdate:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": fld}, "OldValue": old, "NewValue": new}  # noqa: E731
    cs.append(("CreatePersona form (given, surname, email, phone, notes)", "CreatePersona", ("create", [P("PersonaGivenNames", "", PREFIX + " Created"), P("PersonaSurnames", "", "Person"), P("PersonaEmails1", None, "xpt.created@example.test"),
                                                                                                      P("PersonaEmails1OriginalDisplayNames", None, "xpt.created@example.test"), P("PersonaEmails1DisplayNames", None, None),
                                                                                                      P("PersonaBusinessPhoneNumbers", "", "+1 555 0200"), P("PersonaBodies", "", "created note")]), "persona"))
    cs.append(("CreatePersona company only", "CreatePersona", ("create", [P("PersonaCompanyNames", "", PREFIX + " Created Co")]), "persona"))
    cs.append(("CreatePersona rich", "CreatePersona", ("create", [P("PersonaGivenNames", "", PREFIX + " Rich"), P("PersonaMiddleNames", "", "M"), P("PersonaSurnames", "", "Rich"), P("PersonaNicknames", "", "Rr"), P("PersonaTitles", "", "Boss"),
                                                                    P("PersonaCompanyNames", "", PREFIX + " RichCo"), P("PersonaDepartments", "", "Dept"), P("PersonaOfficeLocations", "", "R1"), P("PersonaEmails1", "", "xpt.rich@example.test"),
                                                                    P("PersonaEmails2", "", "xpt.rich2@example.test"), P("PersonaMobilePhones", "", "+1 555 0201"), P("PersonaHomePhones", "", "+1 555 0202"),
                                                                    P("PersonaBusinessAddresses", "", "1 Main St$#$Springfield$#$IL$#$62701$#$USA"), P("PersonaHomeAddresses", "", "2 Oak Ave$#$Shelbyville$#$IL$#$62565$#$USA"),
                                                                    P("PersonaBirthdays", "", "1975-03-04T00:00:00.000"), P("PersonaBusinessHomePages", "", "http://example.test/rich")]), "persona"))
    cs.append(("GetPersona created rich", "GetPersona", ("persona_name", PREFIX + " Rich Rich"), "persona"))
    cs.append(("FindPeople after creates", "FindPeople", ("find_contacts",), "persona"))
    cs.append(("UpdatePersona title and phone", "UpdatePersona", ("update", PREFIX + " Rich Rich", [P("PersonaTitles", "Boss", "Chief"), P("PersonaMobilePhones", "+1 555 0201", "+1 555 0299"), P("PersonaDepartments", "Dept", "")]), "persona"))
    cs.append(("UpdatePersona rename", "UpdatePersona", ("update", PREFIX + " Rich Rich", [P("PersonaGivenNames", PREFIX + " Rich", PREFIX + " Richer"), P("PersonaEmails3", "", "xpt.rich3@example.test")]), "persona"))
    cs.append(("UpdatePersona wrong old value", "UpdatePersona", ("update", PREFIX + " Richer Rich", [P("PersonaTitles", "Wrong", "Boss")]), "persona"))
    cs.append(("UpdatePersona favorite on", "UpdatePersona", ("update", PREFIX + " Richer Rich", [P("PersonaIsFavorite", "false", "true")]), "persona"))
    cs.append(("GetFavorites after favorite", "GetFavorites", {}, "raw"))
    cs.append(("FindPeople favorites after", "FindPeople", fp_body(tfid("mycontacts", True), PAGE(0, 50), order=sort(("PersonaDisplayNameFirstLast", "Ascending")), agg=is_equal("PersonaIsFavorite", "true")), "json"))
    cs.append(("RemoveFavorite", "RemoveFavorite", ("removefav", PREFIX + " Richer Rich"), "persona"))
    cs.append(("UpdatePersonas two", "UpdatePersonas", ("updatemany", [(PREFIX + " Richer Rich", [P("PersonaOfficeLocations", "R1", "R2")]), (PREFIX + " Created Person", [P("PersonaTitles", "", "T")])]), "persona"))
    cs.append(("LinkPersonas two contacts", "LinkPersonas", ("link", PREFIX + " Dup", PREFIX + " Created Co"), "persona"))
    cs.append(("GetPersona linked", "GetPersona", ("persona_name", PREFIX + " Dup"), "persona"))
    cs.append(("UnlinkPersona", "UnlinkPersona", ("unlink", PREFIX + " Dup"), "persona"))
    cs.append(("FindPeople after link and unlink", "FindPeople", ("find_contacts",), "persona"))
    cs.append(("CreateContactFolder", "CreateContactFolder", ("mkfolder", PREFIX + " Created Folder"), "persona"))
    cs.append(("CreatePersona into new folder", "CreatePersona", ("create_in_new", [P("PersonaGivenNames", "", PREFIX + " InNew"), P("PersonaSurnames", "", "Folder")]), "persona"))
    cs.append(("FindFolder contact folders after create", "FindFolder", {"FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "Default"}, "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "msgfolderroot"}], "Traversal": "Deep",
              "Restriction": {"__type": "RestrictionType:#Exchange", "Item": {"__type": "IsEqualTo:#Exchange", "Item": {"__type": "PropertyUri:#Exchange", "FieldURI": "FolderClass"},
                              "FieldURIOrConstant": {"__type": "FieldURIOrConstantType:#Exchange", "Item": {"__type": "Constant:#Exchange", "Value": "IPF.Contact"}}}}}, "json"))
    cs.append(("MoveContactFolder", "MoveContactFolder", ("mvfolder",), "persona"))
    cs.append(("RenameContactFolder (UpdateFolder)", "UpdateFolder", ("renamefolder", PREFIX + " Renamed Folder"), "persona"))
    cs.append(("DeleteContactFolder", "DeleteContactFolder", ("rmfolder",), "persona"))
    cs.append(("DeletePersona", "DeletePersona", ("delete", PREFIX + " Created Person"), "persona"))
    cs.append(("GetPersona deleted", "GetPersona", ("persona_name", PREFIX + " Created Person"), "persona"))
    cs.append(("DeletePersonas", "DeletePersonas", ("deletemany", [PREFIX + " Created Co", PREFIX + " Rich"]), "persona"))
    cs.append(("DeletePersonas unknown id", "DeletePersonas", {"request": {"__type": "DeletePersonasRequest:#Exchange", "ItemIds": [item_id("AAAA")]}}, "raw"))
    cs.append(("FindPeople after deletes", "FindPeople", ("find_contacts",), "persona"))
    cs.append(("FindItem deleteditems after persona delete", "FindItem", {"ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": x} for x in ("DisplayName", "ItemClass")]},
                                                                         "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "deleteditems"}], "Traversal": "Shallow", "Paging": PAGE(0, 50)}, "json"))
    return cs


# ---------------------------------------------------------------- building the requests of the lazy cases
def row_name(r):
    """The name a persona row is known by: its display name, else the composed name / company / first e-mail (the seeds have one)."""
    n = r.get("DisplayName") or " ".join(x for x in (r.get("GivenName"), r.get("MiddleName"), r.get("Surname")) if x) or r.get("CompanyName") or ""
    if not n:
        e = r.get("EmailAddress")
        n = e.get("EmailAddress", "") if isinstance(e, dict) else ""
    return n if isinstance(n, str) else ""


def refresh_personas(c):
    """Reads the persona ids of the seeds the way the client does (FindPeople browse of the Contacts folder)."""
    st, js = call(c.owa, "FindPeople", fp_body(tfid(c.folders.get("contacts", ""), False), PAGE(0, 500), order=sort(("PersonaDisplayNameFirstLast", "Ascending"))))
    rows = (js.get("Body") or {}).get("ResultSet") or []
    c.personas = {}
    for r in rows:
        pid = (r.get("PersonaId") or {}).get("Id")
        if pid and row_name(r):
            c.personas.setdefault(row_name(r), pid)
    return len(rows)


def task_id(c, key_or_subject):
    if ("t_" + key_or_subject) in c.ids:
        return c.ids["t_" + key_or_subject]
    for iid, _ck, txt in find_ids(c.side, '<t:DistinguishedFolderId Id="tasks"/>'):
        if key_or_subject in txt:
            return iid
    return None


def change_key(c, iid):
    st, js = call(c.owa, "GetItem", {"ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}, "ItemIds": [item_id(iid)]})
    try:
        return js["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ItemId"]["ChangeKey"]
    except (KeyError, IndexError, TypeError):
        return ""


def prop(fld):
    return {"__type": "PropertyUri:#Exchange", "FieldURI": fld}


def with_domain(b, domain, c=None):
    t = json.dumps(b).replace("{DOMAIN}", domain)
    if c is not None:
        for k, v in c.folders.items():
            t = t.replace("{F:%s}" % k, v)
    return json.loads(t)


def resolve(c, action, body, mode, domain):
    """Turns a case into (action, body, mode) for this side; None when an id it needs is missing."""
    if not isinstance(body, tuple):
        if isinstance(body, dict) and "second_tasks" in json.dumps(body):
            m = re.search(r'Id="([^"]+)"', c.side.vars.get("second_tasks", ""))
            fid = {"__type": "FolderId:#Exchange", "Id": m.group(1) if m else ""}
            body = json.loads(json.dumps(body).replace('"second_tasks"', json.dumps(fid)))
            body["ParentFolderIds"] = [x[0] if isinstance(x, list) else x for x in body["ParentFolderIds"]]
        return action, with_domain(body, domain, c), ("raw" if mode == "persona" else mode)
    kind = body[0]
    pid = c.persona
    ct = tfid(c.folders.get("contacts", ""), False)
    if kind in ("persona", "persona_shape", "notes", "notes2", "pnotes", "suggest", "pmg", "orgh"):
        i = pid(persona_name(body[1]))
        if not i:
            return None
        if kind in ("persona", "persona_shape"):
            b = {"PersonaId": item_id(i)}
            if kind == "persona_shape":
                b["PersonaShape"] = {"__type": "PersonaResponseShape:#Exchange", "BaseShape": "AllProperties"}
            return action, b, "json"
        if kind == "notes":
            return action, {"getNotesForPersonaRequest": {"__type": "GetNotesForPersonaRequest:#Exchange", "PersonaId": i, "MaxBytesToFetch": 100000}}, "raw"
        if kind == "notes2":
            return action, {"personaId": i, "maxBytesToFetch": 100000}, "raw"
        if kind == "pnotes":
            return action, {"PersonaId": i, "MaxBytesToFetch": 100000}, "json"
        if kind == "suggest":
            return action, {"personaId": item_id(i)}, "raw"
        if kind == "pmg":
            return action, {"request": {"__type": "GetPersonaModernGroupMembershipJsonRequest:#Exchange", "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"},
                            "Body": {"__type": "GetPersonaModernGroupMembershipRequest:#Exchange", "PagingOptions": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 10},
                                     "SmtpAddress": f"{OTHER}@{domain}"}}}, "raw"
        return action, {"getOrganizationHierarchyForPersonaRequest": {"__type": "GetOrganizationHierarchyForPersonaRequest:#Exchange",
                                                                      "EmailAddress": {"__type": "EmailAddress:#Exchange", "EmailAddress": f"{OTHER}@{domain}", "RoutingType": "SMTP"}}}, "raw"
    if kind == "persona_name":
        return action, {"PersonaId": item_id(pid(body[1]) or "AAAA")}, "json"
    if kind == "photo":
        return action, body[1].replace("{DOMAIN}", domain), "get"
    if kind == "group":
        i = c.ids.get(body[1])
        return (action, {"itemId": item_id(i), "adObjectId": None, "emailAddress": None, "paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 20}, "resultSet": None}, "raw") if i else None
    if kind == "expand":
        i = c.ids.get(body[1])
        return (action, {"Mailbox": {"__type": "EmailAddress:#Exchange", "ItemId": item_id(i), "MailboxType": "PrivateDL"}}, "json") if i else None
    if kind in ("create", "create_in_new"):
        parent = ct if kind == "create" else tfid(c.vars.get("newfolder", ""), False)
        return action, {"PersonTypeString": "Person", "PropertyUpdates": body[1], "ParentFolderId": parent}, "wrap"
    if kind == "update":
        i = pid(body[1])
        return (action, {"PersonaId": item_id(i), "PersonTypeString": "Person", "PropertyUpdates": body[2]}, "wrap") if i else None
    if kind == "updatemany":
        pairs = [(pid(n), u) for n, u in body[1] if pid(n)]
        if not pairs:
            return None
        return action, {"request": {"__type": "UpdatePersonasRequest:#Exchange", "PersonaIds": [item_id(i) for i, _ in pairs], "PropertyUpdatesArray": [u for _, u in pairs],
                                    "PersonTypeStringArray": ["Person"] * len(pairs), "ParentFolderId": ct}}, "raw"
    if kind == "link":
        a, b = pid(body[1]), pid(body[2])
        return (action, {"request": {"__type": "LinkPersonasRequest:#Exchange", "PersonaIds": [item_id(a), item_id(b)]}}, "raw") if a and b else None
    if kind == "unlink":
        i, cid = pid(body[1]), c.ids.get("dup2")
        return (action, {"personaId": item_id(i), "contactId": item_id(cid)}, "raw") if i and cid else None
    if kind == "mkfolder":
        return action, {"parentFolderId": {"__type": "FolderId:#Exchange", "Id": c.folders.get("contacts", "")}, "displayName": body[1], "priority": 0}, "raw"
    if kind == "renamefolder":
        nid = c.vars.get("newfolder")
        return (action, {"FolderChanges": [{"__type": "FolderChange:#Exchange", "FolderId": {"__type": "FolderId:#Exchange", "Id": nid}, "Updates": [
            {"__type": "SetFolderField:#Exchange", "Path": prop("FolderDisplayName"), "Folder": {"__type": "Folder:#Exchange", "DisplayName": body[1]}}]}]}, "json") if nid else None
    if kind == "mvfolder":
        nid = c.vars.get("newfolder")
        return (action, {"folderId": {"__type": "FolderId:#Exchange", "Id": nid}, "priority": 10}, "raw") if nid else None
    if kind == "rmfolder":
        nid = c.vars.get("newfolder")
        return (action, {"folderId": {"__type": "FolderId:#Exchange", "Id": nid}}, "raw") if nid else None
    if kind == "delete":
        i = pid(body[1])
        return (action, {"personaId": item_id(i), "folderId": None}, "raw") if i else None
    if kind == "deletemany":
        ids = [pid(n) for n in body[1] if pid(n)]
        return (action, {"request": {"__type": "DeletePersonasRequest:#Exchange", "ItemIds": [item_id(i) for i in ids]}}, "raw") if ids else None
    if kind == "removefav":
        i = pid(body[1])
        return (action, {"personaId": item_id(i)}, "raw") if i else None
    if kind == "find_contacts":
        return "FindPeople", fp_body(ct, PAGE(0, 500), order=sort(("PersonaDisplayNameFirstLast", "Ascending"))), "json"
    if kind in ("task", "taskdefault", "task_new"):
        iid = task_id(c, body[1])
        if not iid:
            return None
        shape = task_read_shape() if kind != "taskdefault" else {"__type": "ItemResponseShape:#Exchange", "BaseShape": "Default"}
        return "GetItem", {"ItemShape": shape, "ItemIds": [item_id(iid)]}, "json"
    if kind == "upd":
        iid = task_id(c, body[1])
        if not iid:
            return None
        ups = [set_field(op[1], op[2], **op[3]) if op[0] == "set" else {"__type": "DeleteItemField:#Exchange", "Path": prop(op[1])} for op in body[2]]
        return "UpdateItem", update_item(iid, change_key(c, iid), ups), "json"
    if kind == "del":
        iid = task_id(c, body[1])
        return ("DeleteItem", {"ItemIds": [item_id(iid)], "DeleteType": body[2], "AffectedTaskOccurrences": "AllOccurrences"}, "json") if iid else None
    raise SystemExit(f"unknown lazy case {body}")


def is_directory(name):
    n = name.lower()
    return ("xpt" not in n) and any(k in n for k in ("directory", "address list", "reatest", "internal user", "organization", "group"))


def run_case(c, action, body, mode, domain):
    r = resolve(c, action, body, mode, domain)
    if r is None:
        return None
    act, b, md = r
    if md == "get":
        return get_photo(c.owa, b)
    return call(c.owa, act, b, md)


def lines_of(js, name):
    js = only_seeded(json.loads(json.dumps(js)), directory=is_directory(name))
    out = []
    flat(js, "", out)
    return [(p, v) for p, v in out if "/Header/ServerVersionInfo" not in p]


# ---------------------------------------------------------------- scale check (local only)
def scale_check(owa, side, n, ct_id, log):
    """Seeds n contacts into the local mailbox (EWS, batches of 50) and times FindPeople: first page, search, seek, GetPersona."""
    import statistics
    t0 = time.time()
    for b in range(0, n, 50):
        items = "".join(contact(given=f"Sc{i:04d}", sur=f"Person{i % 37}", company=f"Company {i % 11}", emails=(f"sc{i}@example.test",), phones=(("MobilePhone", f"+1 555 {i:04d}"),)) for i in range(b, min(n, b + 50)))
        r = side.post(f'<m:CreateItem><m:SavedItemFolderId><t:DistinguishedFolderId Id="contacts"/></m:SavedItemFolderId><m:Items>{items}</m:Items></m:CreateItem>')
        if not ok(r):
            log(f"scale seed failed: {flat_text(r)}")
            return {}
    log(f"scale: {n} contacts seeded in {time.time() - t0:.1f}s")
    res = {}
    for label, body in (("first page 50 first-last", fp_body(tfid(ct_id), PAGE(0, 50), order=sort(("PersonaDisplayNameFirstLast", "Ascending"), ("PersonaIsFavorite", "Ascending")))),
                        ("first page 50 company", fp_body(tfid(ct_id), PAGE(0, 50), order=sort(("PersonaCompanyName", "Ascending")))),
                        ("page 400-450", fp_body(tfid(ct_id), PAGE(400, 50), order=sort(("PersonaDisplayNameFirstLast", "Ascending")))),
                        ("search 'Sc01'", fp_body(tfid("mycontacts", True), PAGE(0, 50), query="Sc01")),
                        ("search 'Company 3'", fp_body(tfid("mycontacts", True), PAGE(0, 50), query="Company 3")),
                        ("seek", fp_body(tfid(ct_id), seek("Sc0200"), order=sort(("PersonaDisplayNameFirstLast", "Ascending")))),
                        ("GetPersona by id", None)):
        ts = []
        st = 0
        for _ in range(5):
            if body is None:
                st, js = call(owa, "FindPeople", fp_body(tfid(ct_id), PAGE(0, 1), order=sort(("PersonaDisplayNameFirstLast", "Ascending"))))
                pid = js["Body"]["ResultSet"][0]["PersonaId"]["Id"]
                t = time.time()
                st, js = call(owa, "GetPersona", {"PersonaId": item_id(pid)})
            else:
                t = time.time()
                st, js = call(owa, "FindPeople", body)
            ts.append((time.time() - t) * 1000)
        res[label] = (statistics.median(ts), max(ts), st)
    return res


# ---------------------------------------------------------------- main
def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(ROOT, "target", "debug", "exmail"))
    ap.add_argument("--only", default=None)
    ap.add_argument("--save", default=None)
    ap.add_argument("--show", action="store_true", help="print both normalised answers of the selected cases")
    ap.add_argument("--raw", default=None, help="write the raw JSON answers of the selected cases to this file")
    ap.add_argument("--check-lab", action="store_true", help="delete anything this tool seeded in the lab, list what is left, and exit")
    ap.add_argument("--local-only", action="store_true", help="do not touch the lab (no diff; prints the local answers with --show)")
    ap.add_argument("--scale", type=int, default=0, help="seed N extra contacts in the local server and time FindPeople there")
    ap.add_argument("--save-lab", default=None, help="store the normalised lab answers of this run in a file (for --lab-cache)")
    ap.add_argument("--lab-cache", default=None, help="compare against the lab answers stored by --save-lab instead of asking the lab (no lab access at all)")
    ap.add_argument("--no-writes", action="store_true", help="skip the cases that change data (create/update/delete)")
    a = ap.parse_args()
    import warnings
    warnings.filterwarnings("ignore")
    from requests_ntlm import HttpNtlmAuth
    lab = None
    upn = pw = None
    FOLDER["contacts"] = '<t:DistinguishedFolderId Id="contacts"/>'
    FOLDER["tasks"] = '<t:DistinguishedFolderId Id="tasks"/>'
    cache = json.load(open(a.lab_cache, encoding="utf-8")) if a.lab_cache else None
    lab_saved = {}
    if a.check_lab or not (a.local_only or cache):
        upn, pw = ol.lab_credentials(ME)
        lab = ec.Side("lab", ec.LAB_EWS, HttpNtlmAuth(upn, pw), upn)
    if a.check_lab:
        lab_owa = open_owa("lab", ol.LAB_BASE, upn, pw)
        sweep(lab, lab_owa)
        print(f"{lab.name}: seeded items left after the sweep: {left_over(lab)}, personas of seeds: {purge_personas(lab_owa)}, to-do rows: {purge_todo(lab_owa)}")
        return
    srv = None
    lab_owa = None
    problems, out, raw_out = [], [], {}
    total = 0
    counts = {}
    left = {}
    try:
        srv, ports = ol.start_local(a.bin)
        loc = ec.Side("local", f"https://127.0.0.1:{ports['https']}/EWS/Exchange.asmx", (f"{ME}@example.com", "Secret-1"), f"{ME}@example.com")
        ctxs = {}
        if lab:
            lab_owa = open_owa("lab", ol.LAB_BASE, upn, pw)
            sweep(lab, lab_owa)
            ids = seed(lab, None, lab.smtp, f"{OTHER}@{lab.smtp.split('@', 1)[1]}", problems.append)
            c = Ctx("lab", lab_owa, lab)
            c.ids = ids
            ctxs["lab"] = c
        ids = seed(loc, None, loc.smtp, f"{OTHER}@example.com", problems.append)
        cl = Ctx("local", open_owa("local", f"https://127.0.0.1:{ports['https']}", loc.smtp, "Secret-1"), loc)
        cl.ids = ids
        ctxs["local"] = cl
        for name, c in ctxs.items():
            for n in ("contacts", "mycontacts"):
                st, js = call(c.owa, "GetFolder", {"FolderShape": {"__type": "FolderResponseShape:#Exchange", "BaseShape": "IdOnly"}, "FolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": n}]})
                try:
                    c.folders[n] = js["Body"]["ResponseMessages"]["Items"][0]["Folders"][0]["FolderId"]["Id"]
                except (KeyError, IndexError, TypeError):
                    problems.append(f"{name}: GetFolder {n}: {str(js)[:150]}")
            m = re.search(r'Id="([^"]+)"', c.side.vars.get("second", ""))
            c.folders["second_contacts"] = m.group(1) if m else ""
            st, js = call(c.owa, "GetPeopleFilters", {}, "raw")
            c.vars["address_lists"] = {}
            if isinstance(js, list):
                for f in js:
                    if isinstance(f, dict) and f.get("IsAddressList"):
                        c.vars["address_lists"][str(f.get("DisplayName", ""))] = (f.get("FolderId") or f.get("BaseFolderId") or {}).get("Id", "") if isinstance(f.get("FolderId") or f.get("BaseFolderId"), dict) else ""
            n = refresh_personas(c)
            if n < 10:
                problems.append(f"{name}: FindPeople on the Contacts folder returned {n} rows after seeding")
        names = list(ctxs)
        cases = [(n, ac, b, m, "read") for n, ac, b, m in people_cases(cl) + task_cases(cl)]
        if not a.no_writes:
            cases += [(n, ac, b, m, "write") for n, ac, b, m in persona_write_cases() + task_write_cases(cl)]
        for name, action, body, mode, kind in cases:
            if a.only and a.only.lower() not in name.lower():
                continue
            res = []
            for sd in names:
                c = ctxs[sd]
                domain = "contoso.com" if sd == "lab" else "example.com"
                if "newfolder" not in c.vars:
                    fs = own_folders(c.side, PREFIX + " Created Folder")
                    if fs:
                        c.vars["newfolder"] = fs[0]
                r = run_case(c, action, body, mode, domain)
                if r is None:
                    problems.append(f"{sd}: case '{name}' skipped (an id it needs is missing)")
                    break
                st, js = r
                if a.raw:
                    raw_out.setdefault(name, {})[sd] = {"status": st, "body": json.loads(json.dumps(js))}
                res.append((st, lines_of(js, name)))
                if kind == "write":
                    refresh_personas(c)
                    if "mkfolder" in json.dumps(body) or action == "CreateContactFolder":
                        fs = own_folders(c.side, PREFIX + " Created Folder")
                        if fs:
                            c.vars["newfolder"] = fs[0]
            if len(res) < len(names):
                continue
            if cache is not None and name in cache:
                res.insert(0, (cache[name][0], [tuple(x) for x in cache[name][1]]))
            elif cache is not None:
                continue
            if a.save_lab and len(res) == len(names) and not a.local_only:
                lab_saved[name] = [res[0][0], res[0][1]]
            if a.local_only:
                res.insert(0, (0, []))
            if len(res) < 2:
                if a.show and res:
                    print(f"=== {name} (local {res[0][0]})")
                    for p, v in res[0][1]:
                        print(f"  {p} = {v}"[:240])
                continue
            la = [f"{p} = {v}" for p, v in res[0][1]]
            lb = [f"{p} = {v}" for p, v in res[1][1]]
            if a.show:
                print(f"=== {name} (lab {res[0][0]} / local {res[1][0]})")
                for tag, ls in (("LAB", la), ("LOCAL", lb)):
                    print("--- " + tag)
                    for ln in ls:
                        print("  " + ln[:240])
            d = [ln for ln in difflib.unified_diff(la, lb, "lab", "local", lineterm="", n=0) if not ln.startswith(("---", "+++", "@@"))]
            if res[0][0] != res[1][0]:
                d.insert(0, f"HTTP status lab={res[0][0]} local={res[1][0]}")
            counts[name] = len(d)
            if d:
                total += len(d)
                out.append(f"### {name}  ({len(d)} differing lines)\n" + "\n".join("  " + x[:300] for x in d[:60]))
            else:
                out.append(f"### {name}  identical ({len(la)} lines)")
        log_path = os.path.join(os.path.dirname(srv.args[srv.args.index("-c") + 1]), "exmail.log")
        missing = sorted(set(re.findall(r"OWA service action not implemented[^\n]*?action=(\w+)", open(log_path, errors="replace").read())))
        out.append("\nActions answered 404 \"OWA service action not implemented\" by exmail during this run: " + (", ".join(missing) or "none"))
        if a.scale:
            for k, v in scale_check(cl.owa, loc, a.scale, cl.folders.get("contacts", ""), problems.append).items():
                out.append(f"scale {a.scale}: {k}: median {v[0]:.0f} ms, max {v[1]:.0f} ms (HTTP {v[2]})")
    finally:
        if lab is not None:
            try:
                sweep(lab, lab_owa)
                left[lab.name] = left_over(lab) + purge_personas(lab_owa) + purge_todo(lab_owa)
            except Exception as e:  # noqa: BLE001
                print(f"WARN cleanup {lab.name}: {e}", file=sys.stderr)
        if left:
            out.append(f"\nSeeded items left in the lab after the cleanup: {left}")
        if srv:
            srv.terminate()
            srv.wait()
    if a.save_lab:
        with open(a.save_lab, "w", encoding="utf-8") as fh:
            json.dump(lab_saved, fh, ensure_ascii=False)
    if a.raw:
        with open(a.raw, "w", encoding="utf-8") as fh:
            json.dump(raw_out, fh, indent=1, sort_keys=True, ensure_ascii=False)
    text = "\n".join(out) + f"\n\nTotal differing lines: {total}\nRequests with differences: {sum(1 for v in counts.values() if v)} of {len(counts)}\n" + ("\nSeed problems:\n" + "\n".join(problems) + "\n" if problems else "")
    if a.save:
        open(a.save, "w", encoding="utf-8").write(text)
    print(text)


if __name__ == "__main__":
    main()
